//! The user's build toolchains, shared **read-only** with agent processes so that an agent can
//! build and test the code of its worktree (`cargo test`), never change the toolchain itself.
//!
//! Only what running a toolchain needs is shared: its programs and the caches of packages already
//! downloaded. Never a whole configuration directory: `~/.cargo` may hold registry tokens and its
//! `config.toml` is not shared (the sandbox also denies `~/.cargo/credentials*` explicitly).
//! Nothing here is writable; build output goes to a directory the Host scopes for the agent.
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// `CARGO_TARGET_DIR`: set by the Host to a private, per-worktree directory, since the worktree
/// itself is read-only for agents.
pub const CARGO_TARGET_DIR: &str = "CARGO_TARGET_DIR";

/// What the agent's environment gains from the user's toolchains.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HostToolchains {
    /// Put in `PATH` before the system directories, in this order.
    pub path_dirs: Vec<PathBuf>,
    /// Existing directories the sandbox lets the agent read, never write.
    pub read_only_paths: Vec<PathBuf>,
    pub environment: BTreeMap<OsString, OsString>,
}

impl HostToolchains {
    fn add(&mut self, other: HostToolchains) {
        self.path_dirs.extend(other.path_dirs);
        self.read_only_paths.extend(other.read_only_paths);
        self.environment.extend(other.environment);
    }

    /// Whether the Rust toolchain is part of it (and so a target directory is needed).
    pub fn has_rust(&self) -> bool {
        self.environment.contains_key(&OsString::from("CARGO_HOME"))
    }
}

/// The toolchains of the user running Hilo: rustup/cargo from `$CARGO_HOME`/`$RUSTUP_HOME`
/// (default `~/.cargo`, `~/.rustup`) and, on macOS, the active developer directory's SDK.
pub fn host_toolchains() -> HostToolchains {
    let mut toolchains = HostToolchains::default();
    let absolute = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    if let Some(home) = absolute("HOME").or_else(|| absolute("USERPROFILE")) {
        let cargo_home = absolute("CARGO_HOME").unwrap_or_else(|| home.join(".cargo"));
        let rustup_home = absolute("RUSTUP_HOME").unwrap_or_else(|| home.join(".rustup"));
        if let Some(rust) = rust_toolchain(&cargo_home, &rustup_home) {
            toolchains.add(rust);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(sdk) = active_macos_sdk() {
        toolchains.add(sdk);
    }
    toolchains
}

/// Rust, when `cargo_home/bin` holds `cargo` (a rustup proxy or a standalone install).
///
/// * read-only: `cargo_home/bin`, the rustup home (its toolchains and `settings.toml`; it holds
///   no secret), the downloaded crates `cargo_home/registry` and `cargo_home/git`;
/// * `CARGO_HOME`/`RUSTUP_HOME` point at them, since the agent's `HOME` is its private home;
/// * `CARGO_NET_OFFLINE`: the shared cache is read-only, so nothing downloaded could be kept;
///   cargo then builds from the crates already there instead of retrying the network.
pub fn rust_toolchain(cargo_home: &Path, rustup_home: &Path) -> Option<HostToolchains> {
    let bin = cargo_home.join("bin");
    if !bin
        .join(format!("cargo{}", env::consts::EXE_SUFFIX))
        .is_file()
    {
        return None;
    }
    let mut toolchains = HostToolchains {
        path_dirs: vec![bin.clone()],
        read_only_paths: vec![bin],
        environment: BTreeMap::from([
            ("CARGO_HOME".into(), cargo_home.as_os_str().to_owned()),
            ("CARGO_NET_OFFLINE".into(), "true".into()),
        ]),
    };
    if rustup_home.is_dir() {
        toolchains.read_only_paths.push(rustup_home.to_path_buf());
        toolchains
            .environment
            .insert("RUSTUP_HOME".into(), rustup_home.as_os_str().to_owned());
    }
    for cache in ["registry", "git"] {
        let cache = cargo_home.join(cache);
        if cache.is_dir() {
            toolchains.read_only_paths.push(cache);
        }
    }
    Some(toolchains)
}

#[cfg(target_os = "macos")]
fn active_macos_sdk() -> Option<HostToolchains> {
    // Ask the host for the effective selection, including DEVELOPER_DIR and the default
    // installation when xcode-select has no developer_dir symlink.
    let output = std::process::Command::new("/usr/bin/xcode-select")
        .arg("--print-path")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = std::str::from_utf8(&output.stdout).ok()?.trim_end();
    macos_sdk(Path::new(path))
}

/// Resolve the selected developer directory and share the files xcrun needs read-only.
/// The SDK is resolved on the host so the linker can use it inside the sandbox.
pub fn macos_sdk(developer_dir: &Path) -> Option<HostToolchains> {
    if !developer_dir.is_absolute() {
        return None;
    }
    let developer = developer_dir.canonicalize().ok()?;
    let sdk = [
        "Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk",
        "SDKs/MacOSX.sdk",
    ]
    .iter()
    .map(|relative| developer.join(relative))
    .find(|sdk| sdk.is_dir())?;
    // With full Xcode, xcrun also reads files in Contents alongside Developer. Share
    // that bundle's Contents even when the runner installs Xcode under a versioned name.
    let read_root = developer
        .parent()
        .filter(|contents| {
            developer.ends_with("Contents/Developer")
                && contents.parent().and_then(Path::extension) == Some("app".as_ref())
        })
        .unwrap_or(&developer)
        .to_path_buf();
    Some(HostToolchains {
        read_only_paths: vec![read_root],
        environment: BTreeMap::from([
            ("DEVELOPER_DIR".into(), developer.into_os_string()),
            ("SDKROOT".into(), sdk.into_os_string()),
        ]),
        ..HostToolchains::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn cargo_home(root: &Path) -> PathBuf {
        let cargo = root.join(".cargo");
        fs::create_dir_all(cargo.join("bin")).unwrap();
        fs::write(
            cargo.join(format!("bin/cargo{}", env::consts::EXE_SUFFIX)),
            "",
        )
        .unwrap();
        cargo
    }

    #[test]
    fn rust_shares_programs_and_crate_caches_read_only_but_never_the_cargo_home_itself() {
        let root = tempfile::tempdir().unwrap();
        let cargo = cargo_home(root.path());
        let rustup = root.path().join(".rustup");
        for dir in [
            rustup.join("toolchains"),
            cargo.join("registry"),
            cargo.join("git"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(cargo.join("credentials.toml"), "token = \"synthetic\"").unwrap();
        fs::write(cargo.join("config.toml"), "").unwrap();

        let rust = rust_toolchain(&cargo, &rustup).unwrap();
        assert_eq!(rust.path_dirs, [cargo.join("bin")]);
        assert_eq!(
            rust.read_only_paths,
            [
                cargo.join("bin"),
                rustup.clone(),
                cargo.join("registry"),
                cargo.join("git")
            ]
        );
        // Not the directory that holds the credentials and the configuration.
        assert!(!rust.read_only_paths.contains(&cargo));
        let variable = |name: &str| rust.environment.get(&OsString::from(name)).cloned();
        assert_eq!(variable("CARGO_HOME"), Some(cargo.into_os_string()));
        assert_eq!(variable("RUSTUP_HOME"), Some(rustup.into_os_string()));
        assert_eq!(variable("CARGO_NET_OFFLINE"), Some("true".into()));
        // The target directory is the Host's to scope, per worktree.
        assert_eq!(variable(CARGO_TARGET_DIR), None);
        assert!(rust.has_rust());
    }

    #[test]
    fn rust_is_absent_without_cargo_and_optional_caches_are_skipped() {
        let root = tempfile::tempdir().unwrap();
        let empty = root.path().join("none");
        assert_eq!(rust_toolchain(&empty, &empty), None);

        let cargo = cargo_home(root.path());
        let rust = rust_toolchain(&cargo, &root.path().join("missing-rustup")).unwrap();
        assert_eq!(rust.read_only_paths, [cargo.join("bin")]);
        assert!(!rust
            .environment
            .contains_key(&OsString::from("RUSTUP_HOME")));
    }

    #[cfg(unix)]
    #[test]
    fn a_versioned_xcode_bundle_shares_its_contents_read_only_when_its_sdk_exists() {
        let root = tempfile::tempdir().unwrap();
        let contents = root
            .path()
            .canonicalize()
            .unwrap()
            .join("Xcode_16.4.app/Contents");
        let developer = contents.join("Developer");
        let link = root.path().join("developer_dir");
        std::os::unix::fs::symlink(&developer, &link).unwrap();
        assert_eq!(macos_sdk(&link), None);
        let sdk = developer.join("Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk");
        fs::create_dir_all(&sdk).unwrap();
        let found = macos_sdk(&link).unwrap();
        assert_eq!(
            found.environment.get(&OsString::from("SDKROOT")),
            Some(&sdk.into_os_string())
        );
        assert_eq!(
            found.environment.get(&OsString::from("DEVELOPER_DIR")),
            Some(&developer.into_os_string())
        );
        assert_eq!(found.read_only_paths, [contents]);
        assert_eq!(macos_sdk(&root.path().join("no-link")), None);
    }
}
