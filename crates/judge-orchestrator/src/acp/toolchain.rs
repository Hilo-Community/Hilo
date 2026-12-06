//! Hermetic Host toolchain resolution for ACP `terminal/create` (`LOT 14-A`).
//!
//! Short commands (`npm`, `git`, `cargo`, ...) are resolved deterministically against an
//! explicit Host registry of approved tools and immutable system locations. The Host's
//! inherited `PATH` environment variable is never consulted, relative paths and traversal are
//! rejected, symlinks escaping approved roots are refused, and a BLAKE3 binary digest is bound
//! into `ResolvedCommand` and `HostAuthority` approvals to eliminate TOCTOU races.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

const MAX_COMMAND_BYTES: usize = 4096;
const MAX_SHORT_NAME_BYTES: usize = 128;
const MAX_ARGS_COUNT: usize = 256;
const MAX_ARGS_BYTES: usize = 64 * 1024;
const RESOLVED_COMMAND_DOMAIN: &[u8] = b"hilo.resolved_command.v1\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainEntry {
    /// Approved short name (single component without `/` or `\`, e.g. `"npm"`, `"git"`).
    pub short_name: String,
    /// Absolute path to the executable or shebang script (canonicalized on registration).
    pub program: PathBuf,
    /// Canonical read-only runtime dependency directories needed by `run_sandbox_command` only.
    pub ro_runtime_dirs: Vec<PathBuf>,
    /// Ordered immutable directories forming the synthetic `PATH` inside `run_sandbox_command`.
    pub synthetic_path_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCommand {
    /// Original command token supplied by the agent.
    pub requested_command: String,
    /// Canonical absolute path to the executable or shebang script inside an approved root.
    pub canonical_program: PathBuf,
    /// BLAKE3 hex digest of `canonical_program` captured at resolution time (anti-TOCTOU).
    pub program_blake3: String,
    /// Validated arguments (no NUL bytes).
    pub args: Vec<String>,
    /// Read-only runtime directories mounted exclusively for this `run_sandbox_command` call.
    pub ro_runtime_dirs: Vec<PathBuf>,
    /// Immutable directories forming the synthetic `PATH` confined to `run_sandbox_command`.
    pub synthetic_path_dirs: Vec<PathBuf>,
}

impl ResolvedCommand {
    /// Canonical domain-separated BLAKE3 digest binding program path, binary hash, args,
    /// read-only runtime mounts, and synthetic `PATH`.
    pub fn binding_digest(&self) -> Result<String, bincode::Error> {
        let mut bytes = RESOLVED_COMMAND_DOMAIN.to_vec();
        bytes.extend(bincode::serialize(self)?);
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }
}

#[derive(Debug, Error)]
pub enum ToolchainError {
    #[error("empty or malformed command")]
    InvalidCommand,
    #[error("relative paths and path traversal are forbidden: {0}")]
    UnsafePath(String),
    #[error("command is not in the approved Host toolchain registry: {0}")]
    Unregistered(String),
    #[error("program or runtime directory is in an untrusted or mutable location: {0}")]
    UntrustedLocation(PathBuf),
    #[error("symbolic link escapes approved toolchain roots: {0}")]
    EscapingSymlink(PathBuf),
    #[error("binary integrity changed since resolution (TOCTOU): {0}")]
    IntegrityMismatch(PathBuf),
    #[error("I/O error resolving toolchain {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct ToolchainResolver {
    worktree_root: PathBuf,
    trusted_system_roots: Vec<PathBuf>,
    entries: BTreeMap<String, ToolchainEntry>,
}

impl ToolchainResolver {
    /// Empty registry: rejects all short commands and all paths unless explicitly registered.
    pub fn empty(worktree_root: &Path) -> Result<Self, ToolchainError> {
        let worktree_root = canonicalize_dir(worktree_root)?;
        Ok(Self {
            worktree_root,
            trusted_system_roots: Vec::new(),
            entries: BTreeMap::new(),
        })
    }

    /// Deterministic Host default registry: discovers tools only from fixed, immutable OS
    /// system roots. Never reads `std::env::var_os("PATH")`, never accepts worktree or
    /// user-writable locations.
    pub fn host_default(worktree_root: &Path) -> Result<Self, ToolchainError> {
        let mut resolver = Self::empty(worktree_root)?;
        let candidate_roots = default_immutable_system_roots();
        for root in candidate_roots {
            if let Ok(real) = resolver.validate_immutable_dir(&root) {
                if !resolver.trusted_system_roots.contains(&real) {
                    resolver.trusted_system_roots.push(real);
                }
            }
        }
        // Populate standard developer tools found in those immutable roots only.
        let tool_names: &[&str] = if cfg!(windows) {
            &[
                "git.exe",
                "git",
                "node.exe",
                "node",
                "cargo.exe",
                "cargo",
                "rustc.exe",
                "rustc",
                "where.exe",
                "findstr.exe",
                "cmd.exe",
            ]
        } else {
            &[
                "sh", "bash", "env", "git", "node", "npm", "npx", "cargo", "rustc",
            ]
        };
        let roots = resolver.trusted_system_roots.clone();
        for &name in tool_names {
            let short = name.strip_suffix(".exe").unwrap_or(name);
            if resolver.entries.contains_key(short) {
                continue;
            }
            for root in &roots {
                let candidate = root.join(name);
                if candidate.is_file() {
                    let mut ro_runtime_dirs = Vec::new();
                    let mut synthetic_path_dirs = roots.clone();
                    // If the tool lives in a non-root prefix (e.g. `/opt/homebrew/bin/npm` or
                    // `C:\Program Files\nodejs\node.exe`), include its prefix/bin read-only so
                    // bundled modules/scripts (like `npm-cli.js`) stay readable in sandbox.
                    if let Some(prefix) = non_system_prefix_dir(root) {
                        if resolver.validate_immutable_dir(&prefix).is_ok() {
                            ro_runtime_dirs.push(prefix);
                        }
                    } else if cfg!(windows) {
                        ro_runtime_dirs.push(root.clone());
                    }
                    if !synthetic_path_dirs.contains(root) {
                        synthetic_path_dirs.insert(0, root.clone());
                    }
                    let _ = resolver.register(ToolchainEntry {
                        short_name: short.to_string(),
                        program: candidate,
                        ro_runtime_dirs,
                        synthetic_path_dirs,
                    });
                    break;
                }
            }
        }
        Ok(resolver)
    }

    /// Registers an approved tool entry after canonicalization and immutability checks.
    pub fn register(&mut self, entry: ToolchainEntry) -> Result<(), ToolchainError> {
        validate_short_name(&entry.short_name)?;
        if !entry.program.is_absolute() || has_parent_dir(&entry.program) {
            return Err(ToolchainError::UnsafePath(
                entry.program.to_string_lossy().into_owned(),
            ));
        }

        let mut ro_runtime_dirs = Vec::new();
        for dir in &entry.ro_runtime_dirs {
            let real = self.validate_immutable_dir(dir)?;
            if !ro_runtime_dirs.contains(&real) {
                ro_runtime_dirs.push(real);
            }
        }

        let mut synthetic_path_dirs = Vec::new();
        for dir in &entry.synthetic_path_dirs {
            let real = self.validate_immutable_dir(dir)?;
            if !synthetic_path_dirs.contains(&real) {
                synthetic_path_dirs.push(real);
            }
        }

        let parent_dir = entry
            .program
            .parent()
            .ok_or_else(|| ToolchainError::UntrustedLocation(entry.program.clone()))?;
        let parent_real = self.validate_immutable_dir(parent_dir)?;
        let canonical_program =
            fs::canonicalize(&entry.program).map_err(|source| ToolchainError::Io {
                path: entry.program.clone(),
                source,
            })?;
        self.validate_program_file(&canonical_program)?;

        // Symlink escape guard: the resolved binary must stay within approved runtime/system roots
        // (or the exact registered non-symlink parent directory).
        let allowed_roots: Vec<&PathBuf> = ro_runtime_dirs
            .iter()
            .chain(self.trusted_system_roots.iter())
            .chain(std::iter::once(&parent_real))
            .collect();
        if !allowed_roots
            .iter()
            .any(|root| canonical_program.starts_with(root))
        {
            return Err(ToolchainError::EscapingSymlink(canonical_program));
        }

        self.entries.insert(
            entry.short_name.clone(),
            ToolchainEntry {
                short_name: entry.short_name,
                program: canonical_program,
                ro_runtime_dirs,
                synthetic_path_dirs,
            },
        );
        Ok(())
    }

    /// Deterministically resolves `command` and `args` without ever reading `PATH`.
    pub fn resolve(
        &self,
        command: &str,
        args: Vec<String>,
    ) -> Result<ResolvedCommand, ToolchainError> {
        validate_command_text(command)?;
        validate_args(&args)?;

        let path = Path::new(command);
        if path.is_absolute() {
            return self.resolve_absolute(command, path, args);
        }

        if command == "." || command == ".." || command.contains(['/', '\\']) {
            return Err(ToolchainError::UnsafePath(command.to_string()));
        }

        let entry = self
            .entries
            .get(command)
            .ok_or_else(|| ToolchainError::Unregistered(command.to_string()))?;

        let canonical_program =
            fs::canonicalize(&entry.program).map_err(|source| ToolchainError::Io {
                path: entry.program.clone(),
                source,
            })?;
        if canonical_program != entry.program {
            return Err(ToolchainError::EscapingSymlink(canonical_program));
        }
        self.validate_program_file(&canonical_program)?;
        let program_blake3 = hash_file(&canonical_program)?;

        Ok(ResolvedCommand {
            requested_command: command.to_string(),
            canonical_program,
            program_blake3,
            args,
            ro_runtime_dirs: entry.ro_runtime_dirs.clone(),
            synthetic_path_dirs: entry.synthetic_path_dirs.clone(),
        })
    }

    fn resolve_absolute(
        &self,
        raw: &str,
        path: &Path,
        args: Vec<String>,
    ) -> Result<ResolvedCommand, ToolchainError> {
        if has_parent_dir(path) || raw.split(['/', '\\']).any(|part| part == "..") {
            return Err(ToolchainError::UnsafePath(raw.to_string()));
        }
        let parent = path
            .parent()
            .ok_or_else(|| ToolchainError::UntrustedLocation(path.to_path_buf()))?;
        let parent_real = self.validate_immutable_dir(parent)?;
        let canonical_program = fs::canonicalize(path).map_err(|source| ToolchainError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        self.validate_program_file(&canonical_program)?;

        if let Some(entry) = self
            .entries
            .values()
            .find(|entry| entry.program == canonical_program)
        {
            let allowed = entry
                .ro_runtime_dirs
                .iter()
                .chain(self.trusted_system_roots.iter())
                .any(|root| canonical_program.starts_with(root))
                || entry.program.parent() == Some(parent_real.as_path());
            if !allowed {
                return Err(ToolchainError::EscapingSymlink(canonical_program));
            }
            let program_blake3 = hash_file(&canonical_program)?;
            return Ok(ResolvedCommand {
                requested_command: raw.to_string(),
                canonical_program,
                program_blake3,
                args,
                ro_runtime_dirs: entry.ro_runtime_dirs.clone(),
                synthetic_path_dirs: entry.synthetic_path_dirs.clone(),
            });
        }

        let parent_trusted = self
            .trusted_system_roots
            .iter()
            .any(|root| parent_real.starts_with(root));
        if !parent_trusted {
            return Err(ToolchainError::UntrustedLocation(canonical_program));
        }
        let target_trusted = self
            .trusted_system_roots
            .iter()
            .any(|root| canonical_program.starts_with(root));
        if !target_trusted {
            return Err(ToolchainError::EscapingSymlink(canonical_program));
        }

        let program_blake3 = hash_file(&canonical_program)?;
        let ro_runtime_dirs = if cfg!(windows) {
            vec![parent_real]
        } else {
            Vec::new()
        };
        Ok(ResolvedCommand {
            requested_command: raw.to_string(),
            canonical_program,
            program_blake3,
            args,
            ro_runtime_dirs,
            synthetic_path_dirs: self.trusted_system_roots.clone(),
        })
    }

    /// Re-verifies integrity and approved location right before `spawn` (eliminates TOCTOU).
    pub fn verify_resolved(&self, resolved: &ResolvedCommand) -> Result<(), ToolchainError> {
        if !resolved.canonical_program.is_absolute() || has_parent_dir(&resolved.canonical_program)
        {
            return Err(ToolchainError::UnsafePath(
                resolved.canonical_program.to_string_lossy().into_owned(),
            ));
        }
        let canonical =
            fs::canonicalize(&resolved.canonical_program).map_err(|source| ToolchainError::Io {
                path: resolved.canonical_program.clone(),
                source,
            })?;
        if canonical != resolved.canonical_program {
            return Err(ToolchainError::EscapingSymlink(canonical));
        }
        self.validate_program_file(&canonical)?;

        let in_trusted_root = self
            .trusted_system_roots
            .iter()
            .any(|root| canonical.starts_with(root));
        let in_registered_entry = self.entries.values().any(|entry| {
            entry.program == canonical
                && (entry
                    .ro_runtime_dirs
                    .iter()
                    .all(|dir| resolved.ro_runtime_dirs.contains(dir))
                    || in_trusted_root)
        });
        if !in_trusted_root && !in_registered_entry {
            return Err(ToolchainError::UntrustedLocation(canonical));
        }

        let current_blake3 = hash_file(&canonical)?;
        if !constant_time_str_eq(&current_blake3, &resolved.program_blake3) {
            return Err(ToolchainError::IntegrityMismatch(canonical));
        }
        Ok(())
    }

    fn validate_immutable_dir(&self, dir: &Path) -> Result<PathBuf, ToolchainError> {
        if has_parent_dir(dir) {
            return Err(ToolchainError::UnsafePath(
                dir.to_string_lossy().into_owned(),
            ));
        }
        let real = canonicalize_dir(dir)?;
        if real.parent().is_none() {
            return Err(ToolchainError::UntrustedLocation(real));
        }
        if real.starts_with(&self.worktree_root) || self.worktree_root.starts_with(&real) {
            return Err(ToolchainError::UntrustedLocation(real));
        }
        if is_public_temp_root(&real) || is_world_writable(&real)? {
            return Err(ToolchainError::UntrustedLocation(real));
        }
        Ok(real)
    }

    fn validate_program_file(&self, canonical_program: &Path) -> Result<(), ToolchainError> {
        if canonical_program.starts_with(&self.worktree_root) {
            return Err(ToolchainError::UntrustedLocation(
                canonical_program.to_path_buf(),
            ));
        }
        let meta =
            fs::symlink_metadata(canonical_program).map_err(|source| ToolchainError::Io {
                path: canonical_program.to_path_buf(),
                source,
            })?;
        if !meta.file_type().is_file() {
            return Err(ToolchainError::UntrustedLocation(
                canonical_program.to_path_buf(),
            ));
        }
        if is_world_writable(canonical_program)? {
            return Err(ToolchainError::UntrustedLocation(
                canonical_program.to_path_buf(),
            ));
        }
        if let Some(parent) = canonical_program.parent() {
            self.validate_immutable_dir(parent)?;
        }
        Ok(())
    }
}

fn validate_short_name(name: &str) -> Result<(), ToolchainError> {
    if name.is_empty()
        || name.len() > MAX_SHORT_NAME_BYTES
        || name.contains(['\0', '/', '\\'])
        || matches!(name, "." | "..")
    {
        return Err(ToolchainError::InvalidCommand);
    }
    Ok(())
}

fn validate_command_text(command: &str) -> Result<(), ToolchainError> {
    if command.is_empty() || command.len() > MAX_COMMAND_BYTES || command.contains('\0') {
        return Err(ToolchainError::InvalidCommand);
    }
    Ok(())
}

fn validate_args(args: &[String]) -> Result<(), ToolchainError> {
    if args.len() > MAX_ARGS_COUNT
        || args.iter().map(String::len).sum::<usize>() > MAX_ARGS_BYTES
        || args.iter().any(|arg| arg.contains('\0'))
    {
        return Err(ToolchainError::InvalidCommand);
    }
    Ok(())
}

fn has_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

fn canonicalize_dir(dir: &Path) -> Result<PathBuf, ToolchainError> {
    let real = fs::canonicalize(dir).map_err(|source| ToolchainError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if !real.is_dir() {
        return Err(ToolchainError::UntrustedLocation(real));
    }
    Ok(real)
}

fn is_public_temp_root(real: &Path) -> bool {
    if let Ok(tmp) = fs::canonicalize(std::env::temp_dir()) {
        if real == tmp {
            return true;
        }
    }
    #[cfg(unix)]
    {
        if real == Path::new("/tmp") || real == Path::new("/var/tmp") {
            return true;
        }
    }
    false
}

#[cfg(unix)]
fn is_world_writable(path: &Path) -> Result<bool, ToolchainError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map_err(|source| ToolchainError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .permissions()
        .mode();
    Ok((mode & 0o002) != 0)
}

#[cfg(not(unix))]
fn is_world_writable(_path: &Path) -> Result<bool, ToolchainError> {
    Ok(false)
}

fn hash_file(path: &Path) -> Result<String, ToolchainError> {
    let mut file = File::open(path).map_err(|source| ToolchainError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let count = file.read(&mut buf).map_err(|source| ToolchainError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn constant_time_str_eq(lhs: &str, rhs: &str) -> bool {
    let lhs_bytes = lhs.as_bytes();
    let rhs_bytes = rhs.as_bytes();
    if lhs_bytes.len() != rhs_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in lhs_bytes.iter().zip(rhs_bytes.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn non_system_prefix_dir(bin_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if bin_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("bin") || name.eq_ignore_ascii_case("cmd")
            })
        {
            if let Some(prefix) = bin_dir.parent() {
                if prefix.parent().is_some() {
                    return Some(prefix.to_path_buf());
                }
            }
        }
        Some(bin_dir.to_path_buf())
    }
    #[cfg(not(windows))]
    {
        if bin_dir.file_name().and_then(|n| n.to_str()) != Some("bin") {
            return None;
        }
        let prefix = bin_dir.parent()?;
        if prefix.parent().is_none()
            || prefix == Path::new("/usr")
            || prefix == Path::new("/usr/local")
            || prefix == Path::new("/opt")
        {
            return None;
        }
        Some(prefix.to_path_buf())
    }
}

fn default_immutable_system_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(unix)]
    {
        roots.extend(
            [
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
                "/opt/homebrew/bin",
                "/usr/local/bin",
            ]
            .map(PathBuf::from),
        );
    }
    #[cfg(windows)]
    {
        if let Some(sys_root) = std::env::var_os("SystemRoot") {
            roots.push(PathBuf::from(sys_root).join("System32"));
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(var) {
                let base = PathBuf::from(base);
                roots.push(base.join("nodejs"));
                roots.push(base.join("Git").join("cmd"));
                roots.push(base.join("Git").join("bin"));
            }
        }
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_default_never_uses_host_path_env() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        let fake_path_dir = dir.path().join("host-path-bin");
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(&fake_path_dir).unwrap();
        let host_tool = fake_path_dir.join("host-only-tool");
        fs::write(&host_tool, "echo from-host-path").unwrap();

        let previous = std::env::var_os("PATH");
        std::env::set_var("PATH", &fake_path_dir);
        let resolver = ToolchainResolver::host_default(&wt).unwrap();
        if let Some(prev) = previous {
            std::env::set_var("PATH", prev);
        } else {
            std::env::remove_var("PATH");
        }

        let err = resolver.resolve("host-only-tool", vec![]).unwrap_err();
        assert!(matches!(err, ToolchainError::Unregistered(_)), "{err}");
    }

    #[test]
    fn rejects_relative_traversal_worktree_and_mutable_paths() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        fs::create_dir_all(wt.join("bin")).unwrap();
        fs::write(wt.join("bin/tool"), "evil").unwrap();

        let mut resolver = ToolchainResolver::empty(&wt).unwrap();
        assert!(resolver
            .register(ToolchainEntry {
                short_name: "wt-tool".into(),
                program: wt.join("bin/tool"),
                ro_runtime_dirs: vec![],
                synthetic_path_dirs: vec![],
            })
            .is_err());

        for bad in ["", "./tool", "../tool", "bin/tool", r"bin\tool", "a\0b"] {
            assert!(resolver.resolve(bad, vec![]).is_err(), "{bad:?}");
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mutable = dir.path().join("world-writable");
            fs::create_dir_all(&mutable).unwrap();
            fs::set_permissions(&mutable, fs::Permissions::from_mode(0o777)).unwrap();
            let bin = mutable.join("tool");
            fs::write(&bin, "x").unwrap();
            let err = resolver
                .register(ToolchainEntry {
                    short_name: "mutable-tool".into(),
                    program: bin,
                    ro_runtime_dirs: vec![mutable],
                    synthetic_path_dirs: vec![],
                })
                .unwrap_err();
            assert!(matches!(err, ToolchainError::UntrustedLocation(_)), "{err}");
        }
    }

    #[test]
    fn detects_toctou_binary_modification_and_escaping_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        let bundle = dir.path().join("bundle");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(&bundle).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let tool = bundle.join("tool");
        fs::write(&tool, b"original-binary").unwrap();

        let mut resolver = ToolchainResolver::empty(&wt).unwrap();
        resolver
            .register(ToolchainEntry {
                short_name: "tool".into(),
                program: tool.clone(),
                ro_runtime_dirs: vec![bundle.clone()],
                synthetic_path_dirs: vec![bundle.clone()],
            })
            .unwrap();

        let resolved = resolver.resolve("tool", vec!["--ok".into()]).unwrap();
        resolver.verify_resolved(&resolved).unwrap();

        // Simulate TOCTOU swap after approval.
        fs::write(&tool, b"tampered-binary").unwrap();
        let err = resolver.verify_resolved(&resolved).unwrap_err();
        assert!(matches!(err, ToolchainError::IntegrityMismatch(_)), "{err}");

        #[cfg(unix)]
        {
            let target = outside.join("escaped");
            fs::write(&target, b"outside").unwrap();
            let link = bundle.join("escaping-link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let err = resolver
                .register(ToolchainEntry {
                    short_name: "escaped".into(),
                    program: link,
                    ro_runtime_dirs: vec![bundle.clone()],
                    synthetic_path_dirs: vec![bundle],
                })
                .unwrap_err();
            assert!(matches!(err, ToolchainError::EscapingSymlink(_)), "{err}");
        }
    }
}
