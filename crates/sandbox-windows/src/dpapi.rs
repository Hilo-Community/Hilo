//! User-scoped Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) for at-rest protection
//! under a standard non-elevated account (Zero-UAC).
//!
//! `CRYPTPROTECT_LOCAL_MACHINE` is statically forbidden so no other local account on the machine
//! can unwrap the persisted payload, and no administrator privilege is ever requested.

use std::ffi::c_void;
use std::io;
use std::ptr;
use std::slice;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
    CRYPT_INTEGER_BLOB,
};

use crate::win::{check_bool, wide_nul};

/// Strictly current-user, non-interactive DPAPI flags.
const DPAPI_USER_FLAGS: u32 = CRYPTPROTECT_UI_FORBIDDEN;
const _: () = assert!((DPAPI_USER_FLAGS & CRYPTPROTECT_LOCAL_MACHINE) == 0);

static EMPTY_BYTE: u8 = 0;

struct DpapiOutBlob {
    blob: CRYPT_INTEGER_BLOB,
    scrub_on_drop: bool,
}

impl DpapiOutBlob {
    fn new(scrub_on_drop: bool) -> Self {
        Self {
            blob: CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: ptr::null_mut(),
            },
            scrub_on_drop,
        }
    }

    fn to_vec(&self) -> Vec<u8> {
        let len = self.blob.cbData as usize;
        if len == 0 || self.blob.pbData.is_null() {
            return Vec::new();
        }
        // SAFETY: `CryptProtectData` / `CryptUnprotectData` succeeded and populated `pbData` with
        // `cbData` initialized, readable bytes valid until `LocalFree` in `Drop`.
        let bytes = unsafe { slice::from_raw_parts(self.blob.pbData, len) };
        bytes.to_vec()
    }
}

impl Drop for DpapiOutBlob {
    fn drop(&mut self) {
        if self.blob.pbData.is_null() {
            return;
        }
        if self.scrub_on_drop {
            let len = self.blob.cbData as usize;
            for offset in 0..len {
                // SAFETY: `offset < cbData`, so `pbData.add(offset)` stays within the single
                // heap allocation returned by Win32 `CryptUnprotectData`.
                let slot = unsafe { self.blob.pbData.add(offset) };
                // SAFETY: `slot` is a valid, writable `u8` pointer owned exclusively here.
                unsafe { ptr::write_volatile(slot, 0) };
            }
        }
        let raw: *mut c_void = self.blob.pbData.cast();
        self.blob.pbData = ptr::null_mut();
        self.blob.cbData = 0;
        // SAFETY: `raw` was allocated by `CryptProtectData` or `CryptUnprotectData`, whose
        // contract requires freeing via `LocalFree` exactly once.
        unsafe { LocalFree(raw) };
    }
}

fn input_blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    let len = u32::try_from(bytes.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "DPAPI buffer exceeds u32::MAX bytes",
        )
    })?;
    let ptr = if bytes.is_empty() {
        ptr::addr_of!(EMPTY_BYTE).cast_mut()
    } else {
        bytes.as_ptr().cast_mut()
    };
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: ptr,
    })
}

/// Encrypts `plaintext` with the current Windows user's DPAPI master key and `entropy` binding.
pub fn dpapi_protect_user(plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    let data_in = input_blob(plaintext)?;
    let entropy_blob = input_blob(entropy)?;
    let entropy_ptr = if entropy.is_empty() {
        ptr::null()
    } else {
        ptr::addr_of!(entropy_blob)
    };
    let descr = wide_nul(std::ffi::OsStr::new("Hilo Dormant Proposals v1"))?;
    let mut out = DpapiOutBlob::new(false);
    // SAFETY: `data_in`, `descr` (NUL-terminated UTF-16), optional `entropy_ptr`, and `&mut out.blob`
    // are valid for the duration of the call; `CryptProtectData` does not mutate `data_in` or
    // `entropy_blob`, and `DPAPI_USER_FLAGS` forbids UI prompts and machine-wide scope.
    let ok = unsafe {
        CryptProtectData(
            ptr::addr_of!(data_in),
            descr.as_ptr(),
            entropy_ptr,
            ptr::null(),
            ptr::null(),
            DPAPI_USER_FLAGS,
            ptr::addr_of_mut!(out.blob),
        )
    };
    check_bool(ok)?;
    Ok(out.to_vec())
}

/// Decrypts a user-scoped DPAPI `ciphertext` bound to `entropy`.
pub fn dpapi_unprotect_user(ciphertext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    if ciphertext.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty DPAPI ciphertext",
        ));
    }
    let data_in = input_blob(ciphertext)?;
    let entropy_blob = input_blob(entropy)?;
    let entropy_ptr = if entropy.is_empty() {
        ptr::null()
    } else {
        ptr::addr_of!(entropy_blob)
    };
    let mut out = DpapiOutBlob::new(true);
    // SAFETY: `data_in`, optional `entropy_ptr`, and `&mut out.blob` are valid for the duration
    // of the call; `ppszDataDescr` is null because no description string allocation is requested.
    let ok = unsafe {
        CryptUnprotectData(
            ptr::addr_of!(data_in),
            ptr::null_mut(),
            entropy_ptr,
            ptr::null(),
            ptr::null(),
            DPAPI_USER_FLAGS,
            ptr::addr_of_mut!(out.blob),
        )
    };
    check_bool(ok)?;
    Ok(out.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dpapi_roundtrips_and_binds_workspace_entropy() {
        let secret = b"proposed edit secret payload \xF0\x9F\xA6\x80";
        let entropy_a = b"hilo.lot14d.v1\0D:\\workspace-a";
        let entropy_b = b"hilo.lot14d.v1\0D:\\workspace-b";

        let sealed = dpapi_protect_user(secret, entropy_a).expect("DPAPI protect must succeed");
        assert_ne!(sealed.as_slice(), secret);
        assert!(
            !sealed
                .windows(secret.len())
                .any(|window| window == secret),
            "ciphertext must not contain raw plaintext"
        );

        let opened =
            dpapi_unprotect_user(&sealed, entropy_a).expect("DPAPI unprotect must succeed");
        assert_eq!(opened, secret);

        // Wrong workspace entropy must fail closed.
        assert!(dpapi_unprotect_user(&sealed, entropy_b).is_err());

        // Corrupted ciphertext must fail closed.
        let mut corrupted = sealed.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x5A;
        assert!(dpapi_unprotect_user(&corrupted, entropy_a).is_err());
    }

    #[test]
    fn user_dpapi_handles_empty_plaintext_and_rejects_empty_ciphertext() {
        let sealed = dpapi_protect_user(b"", b"entropy").expect("empty plaintext protect");
        let opened = dpapi_unprotect_user(&sealed, b"entropy").expect("empty plaintext unprotect");
        assert!(opened.is_empty());
        assert!(dpapi_unprotect_user(b"", b"entropy").is_err());
    }
}
