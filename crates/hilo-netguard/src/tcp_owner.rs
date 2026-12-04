//! Verifies via `GetExtendedTcpTable` that a `127.0.0.1:<port>` TCP listener is actively bound
//! and owned by the exact calling `hilo.exe` PID.

use std::mem;
use std::os::windows::io::OwnedHandle;
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, NO_ERROR, WIN32_ERROR,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, MIB_TCP_STATE_LISTEN,
    TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;

use crate::verify_peer::is_process_alive;

/// `127.0.0.1` in network byte order as stored in `MIB_TCPROW_OWNER_PID::dwLocalAddr`
/// (`0.0.0.0` `INADDR_ANY` is intentionally rejected).
const IPV4_LOOPBACK_NET_ORDER: u32 = u32::from_ne_bytes([127, 0, 0, 1]);

/// Confirms that `127.0.0.1:<port>` is in `MIB_TCP_STATE_LISTEN` and owned by `expected_pid`,
/// checking `client_process` liveness both before and after reading the kernel TCP table so PID
/// recycling cannot alias another process.
pub fn verify_loopback_listener_owned_by_pid(
    port: u16,
    expected_pid: u32,
    client_process: &OwnedHandle,
) -> Result<(), WIN32_ERROR> {
    if port == 0 || expected_pid == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if !is_process_alive(client_process) {
        return Err(ERROR_ACCESS_DENIED);
    }

    let rows = snapshot_ipv4_tcp_listeners()?;
    let matched = rows.iter().any(|row| {
        let row_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
        row.dwState == MIB_TCP_STATE_LISTEN as u32
            && row.dwLocalAddr == IPV4_LOOPBACK_NET_ORDER
            && row_port == port
            && row.dwOwningPid == expected_pid
    });
    if !matched {
        return Err(ERROR_ACCESS_DENIED);
    }

    // Re-check process liveness after reading the TCP table: because `client_process` was opened
    // before this check and is still alive after it, `expected_pid` could not have been recycled.
    if !is_process_alive(client_process) {
        return Err(ERROR_ACCESS_DENIED);
    }
    Ok(())
}

fn snapshot_ipv4_tcp_listeners() -> Result<Vec<MIB_TCPROW_OWNER_PID>, WIN32_ERROR> {
    let mut size: u32 = 4096;
    for _ in 0..6 {
        // Align buffer as `u64` so casting to `MIB_TCPTABLE_OWNER_PID` (`align(4)`) is always sound.
        let words = (size as usize).div_ceil(mem::size_of::<u64>()).max(1);
        let mut buffer = vec![0u64; words];
        size = (buffer.len() * mem::size_of::<u64>()) as u32;
        // SAFETY: `buffer` has `size` writable, 8-byte-aligned bytes.
        let status = unsafe {
            GetExtendedTcpTable(
                buffer.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            size = size.saturating_add(1024);
            continue;
        }
        if status != NO_ERROR {
            return Err(status);
        }
        if (size as usize) < mem::size_of::<u32>() {
            return Ok(Vec::new());
        }
        let table_ptr: *const MIB_TCPTABLE_OWNER_PID = buffer.as_ptr().cast();
        // SAFETY: `GetExtendedTcpTable` returned `NO_ERROR` and wrote at least `dwNumEntries` (u32 at offset 0).
        let count_ptr: *const u32 = table_ptr.cast();
        // SAFETY: `count_ptr` is 8-byte-aligned inside `buffer` and initialized.
        let count = unsafe { count_ptr.read() } as usize;
        let header_bytes = mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let required = count
            .checked_mul(mem::size_of::<MIB_TCPROW_OWNER_PID>())
            .and_then(|rows_bytes| header_bytes.checked_add(rows_bytes))
            .ok_or(ERROR_INVALID_PARAMETER)?;
        if required > buffer.len() * mem::size_of::<u64>() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        // SAFETY: `table` starts at `header_bytes` and `count` rows fit inside `buffer`.
        let first_row = unsafe { ptr::addr_of!((*table_ptr).table).cast::<MIB_TCPROW_OWNER_PID>() };
        // SAFETY: `first_row` is 4-aligned and `count` initialized entries lie within `buffer`.
        let slice = unsafe { std::slice::from_raw_parts(first_row, count) };
        return Ok(slice.to_vec());
    }
    Err(ERROR_INSUFFICIENT_BUFFER)
}
