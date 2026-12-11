//! Linux engine: bubblewrap (`bwrap`).
//!
//! The process gets its own user, PID, IPC, UTS and network namespaces and a root file system
//! made of nothing but what is bound into it:
//!
//! * the system (`/usr`, `/lib*`, `/opt`, and a minimal `/etc`: the loader cache, certificates,
//!   `alternatives`, the time zone) read-only; no `/home`, `/root`, `/var`, `/run`, `/mnt`, no
//!   `/etc/passwd`;
//! * the task worktree, writable, and the read-only paths of the request, read-only; the root,
//!   `/etc` and `/dev` are remounted read-only, so a write anywhere else is refused, not just
//!   discarded;
//! * a private `/tmp` (memory) unless a shared path is under `/tmp`, `/proc` of the new PID
//!   namespace, a minimal `/dev`;
//! * no network: the namespace has a loopback that is down.
//!
//! A PID namespace brings what a process group cannot: when `bwrap` dies (`--die-with-parent`)
//! the kernel kills every process of the namespace, including those that called `setsid`.
//!
//! The user's secrets (`~/.ssh`, `~/.aws`, ...) simply do not exist inside. If a shared path
//! contains one anyway (the whole home shared by mistake), it is hidden under an empty `tmpfs`
//! (directories) or `/dev/null` (files), after the binds, so it cannot show through.
//!
//! **Requires unprivileged user namespaces.** Ubuntu 24.04 restricts them with AppArmor
//! (`kernel.apparmor_restrict_unprivileged_userns=1`): without a profile that gives `bwrap` the
//! `userns` permission, `bwrap` fails and so does the self-test, with that hint: the sandbox is
//! unavailable, never silently weaker.
//!
//! A private launcher applies Landlock inside the namespaces before running the
//! requested executable. Optional delegated cgroups enforce memory and task
//! limits across the tree. CPU time and individual file size use rlimits.
//! Linux has no route to the Host's loopback in this engine.

#[cfg(any(target_os = "linux", all(test, unix)))]
use std::ffi::{OsStr, OsString};
#[cfg(any(target_os = "linux", all(test, unix)))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Command;

#[cfg(target_os = "linux")]
use crate::common::check_program_is_readable;
#[cfg(any(target_os = "linux", all(test, unix)))]
use crate::common::{cpu_seconds, CONTAINER_SOCKETS, HOME_SECRETS};
use crate::engine::{EngineCapabilities, Launch, OsSandboxEngine};
use crate::error::SandboxError;
#[cfg(target_os = "linux")]
use crate::linux::{Delegation, LinuxLaunchResources};
#[cfg(target_os = "linux")]
use crate::probe;
#[cfg(any(target_os = "linux", all(test, unix)))]
use crate::spec::NetworkPolicy;
use crate::spec::ValidatedSpec;
use crate::OsSandboxKind;

const BWRAP_CANDIDATES: &[&str] = &["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"];
const ENGINE: &str = "linux-landlock-bubblewrap";
#[cfg(any(target_os = "linux", all(test, unix)))]
const LAUNCHER: &str = "/.hilo-landlock";
#[cfg(any(target_os = "linux", all(test, unix)))]
const ENVIRONMENT: &str = "/.hilo-environment";
/// Read-only inside the sandbox (symbolic links, as on merged-`/usr` systems, are recreated).
#[cfg(any(target_os = "linux", all(test, unix)))]
const SYSTEM_ROOTS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/opt",
];
/// The only parts of `/etc` that exist inside; each is skipped if the system does not have it.
#[cfg(any(target_os = "linux", all(test, unix)))]
const ETC_ENTRIES: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/alternatives",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/pki",
    "/etc/localtime",
    // `localhost` must resolve (Vite, which Vitest runs on, looks it up even with no server);
    // the network namespace stays empty. Seatbelt allows the same file on macOS.
    "/etc/hosts",
];

#[derive(Debug, Clone)]
pub struct BubblewrapEngine {
    bwrap: PathBuf,
    #[cfg(target_os = "linux")]
    delegation: Option<Delegation>,
    /// Canonical home directory whose secrets are hidden if a shared path contains them.
    #[cfg(target_os = "linux")]
    home: PathBuf,
}

impl BubblewrapEngine {
    /// `home` is the directory of the user whose secrets must stay out of reach. `bwrap` is
    /// looked up in fixed system locations only, never through `PATH` (a binary planted in the
    /// workspace must not become the sandbox).
    pub fn new(home: &Path) -> Result<Self, SandboxError> {
        let home = home.canonicalize().map_err(|error| {
            SandboxError::unavailable(format!("the home directory {home:?} is unusable: {error}"))
        })?;
        if !home.is_dir() || home.parent().is_none() {
            return Err(SandboxError::unavailable(
                "the home directory must be an existing directory other than /",
            ));
        }
        let first_file = |candidates: &[&str]| {
            candidates
                .iter()
                .map(PathBuf::from)
                .find(|path| path.is_file())
        };
        Ok(Self {
            #[cfg(target_os = "linux")]
            home,
            // Missing: the self-test says so, with the fix.
            bwrap: first_file(BWRAP_CANDIDATES).unwrap_or_else(|| BWRAP_CANDIDATES[0].into()),
            #[cfg(target_os = "linux")]
            delegation: Delegation::discover(),
        })
    }

    /// The home directory of the current user, from `$HOME`.
    pub fn for_current_user() -> Result<Self, SandboxError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or_else(|| SandboxError::unavailable("HOME is not set to an absolute path"))?;
        Self::new(&home)
    }

    /// Uses another `bwrap` binary (a missing one makes the self-test fail, closed).
    #[must_use]
    pub fn with_bwrap_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.bwrap = path.into();
        self
    }
}

/// The arguments of `bwrap` (and of the wrapper that sets the CPU budget).
#[cfg(any(target_os = "linux", all(test, unix)))]
#[derive(Default)]
struct Args(Vec<OsString>);

#[cfg(any(target_os = "linux", all(test, unix)))]
impl Args {
    fn flags(&mut self, flags: &[&str]) {
        self.0.extend(flags.iter().map(OsString::from));
    }

    fn with(&mut self, flag: &str, value: impl AsRef<OsStr>) {
        self.0.push(flag.into());
        self.0.push(value.as_ref().to_os_string());
    }

    fn bind(&mut self, flag: &str, source: impl AsRef<OsStr>, destination: impl AsRef<OsStr>) {
        self.0.push(flag.into());
        self.0.push(source.as_ref().to_os_string());
        self.0.push(destination.as_ref().to_os_string());
    }
}

/// Every path the process may read: the system, the worktree, the read-only paths.
#[cfg(target_os = "linux")]
fn readable_roots(spec: &ValidatedSpec) -> Vec<PathBuf> {
    SYSTEM_ROOTS
        .iter()
        .map(PathBuf::from)
        .chain(std::iter::once(spec.worktree_root.clone()))
        .chain(spec.read_only_paths.iter().cloned())
        .chain(spec.writable_paths.iter().cloned())
        .collect()
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn render_args(
    spec: &ValidatedSpec,
    home: &Path,
    launcher: &Path,
    environment: &Path,
) -> Result<Vec<OsString>, SandboxError> {
    let mut args = Args::default();
    args.flags(&[
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--cap-drop",
        "ALL",
    ]);
    // No network at all: the namespace has a loopback that is down. The only other policy, the
    // local proxy, cannot be offered (see the module documentation).
    match spec.network {
        NetworkPolicy::Denied => args.flags(&["--unshare-net"]),
        NetworkPolicy::LocalProxyOnly(_) => {
            return Err(SandboxError::NetworkPolicyNotEnforceable { engine: ENGINE })
        }
    }

    for root in SYSTEM_ROOTS {
        match fs::symlink_metadata(root) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::read_link(root)?;
                args.bind("--symlink", target, root);
            }
            Ok(meta) if meta.is_dir() => args.bind("--ro-bind", root, root),
            _ => {}
        }
    }
    args.with("--tmpfs", "/etc");
    for entry in ETC_ENTRIES {
        args.bind("--ro-bind-try", entry, entry);
    }
    args.with("--proc", "/proc");
    args.with("--dev", "/dev");
    // A private `/tmp` (memory, gone with the run) for tools that hard-code it, unless a shared
    // path lives under `/tmp`: its parent directories would then sit in that writable tmpfs and
    // the process could write beside the worktree. Without it the root, read-only, covers them.
    let shared_under_tmp = std::iter::once(&spec.worktree_root)
        .chain(&spec.read_only_paths)
        .chain(&spec.writable_paths)
        .any(|path| path.starts_with("/tmp"));
    if !shared_under_tmp {
        args.with("--tmpfs", "/tmp");
    }

    for path in &spec.read_only_paths {
        args.bind("--ro-bind", path, path);
    }
    for path in &spec.writable_paths {
        args.bind("--bind", path, path);
    }
    if spec.mediate_worktree_reads {
        args.with("--dir", &spec.worktree_root);
        if spec.program.starts_with(&spec.worktree_root) {
            args.bind("--ro-bind", &spec.program, &spec.program);
        }
    } else {
        args.bind(
            if spec.worktree_read_only {
                "--ro-bind"
            } else {
                "--bind"
            },
            &spec.worktree_root,
            &spec.worktree_root,
        );
    }
    for path in &spec.denied_read_paths {
        if path.is_dir() {
            args.with("--tmpfs", path);
            args.with("--remount-ro", path);
        } else if path.exists() {
            args.bind("--ro-bind", "/dev/null", path);
        }
    }
    if spec.worktree_read_only {
        args.bind("--bind", &spec.tmp_dir, &spec.tmp_dir);
    }

    // Last of the mounts, so that nothing shows through: a secret that sits inside a shared path.
    let shared: Vec<&PathBuf> = std::iter::once(&spec.worktree_root)
        .chain(&spec.read_only_paths)
        .chain(&spec.writable_paths)
        .collect();
    let secrets = HOME_SECRETS
        .iter()
        .map(|secret| home.join(secret))
        .chain(CONTAINER_SOCKETS.iter().map(PathBuf::from));
    for secret in secrets {
        if !shared.iter().any(|root| secret.starts_with(root)) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&secret) else {
            continue;
        };
        if meta.is_dir() {
            args.with("--tmpfs", &secret);
        } else {
            args.bind("--ro-bind", "/dev/null", &secret);
        }
    }
    // The root and the tmpfs mounts of `/etc` and `/dev` (separate mounts, which a remount of `/`
    // does not reach) are now read-only. What stays writable: the worktree, and a private `/tmp`.
    args.bind("--ro-bind", launcher, LAUNCHER);
    args.bind("--ro-bind", environment, ENVIRONMENT);
    for mount in ["/etc", "/dev", "/"] {
        args.with("--remount-ro", mount);
    }
    args.with("--chdir", &spec.cwd);

    args.flags(&["--", LAUNCHER, ENVIRONMENT]);
    for path in &spec.read_only_paths {
        args.with("ro", path);
    }
    for path in &spec.writable_paths {
        args.with("rw", path);
    }
    args.with(
        if spec.worktree_read_only { "ro" } else { "rw" },
        &spec.worktree_root,
    );
    args.with("rw", &spec.tmp_dir);
    if !shared_under_tmp {
        args.with("rw", "/tmp");
    }
    if let Some(seconds) = cpu_seconds(&spec.limits) {
        args.with("cpu", seconds.to_string());
    }
    if let Some(bytes) = spec.limits.max_file_bytes {
        args.with("file", bytes.to_string());
    }
    args.flags(&["--"]);
    args.0.push(spec.program.clone().into());
    args.0.extend(spec.args.iter().cloned());
    Ok(args.0)
}

/// Why `bwrap` may have failed to start, when the cause is the restriction of user namespaces.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn userns_hint(stderr: &str) -> Option<&'static str> {
    const SYMPTOMS: &[&str] = &[
        "RTM_NEWADDR",
        "uid map",
        "No permissions to create new namespace",
        "Operation not permitted",
    ];
    SYMPTOMS
        .iter()
        .any(|symptom| stderr.contains(symptom))
        .then_some(
            "unprivileged user namespaces look restricted (Ubuntu 24.04 sets \
         kernel.apparmor_restrict_unprivileged_userns=1): install an AppArmor profile that gives \
         /usr/bin/bwrap the `userns` permission, or set that sysctl to 0",
        )
}

impl OsSandboxEngine for BubblewrapEngine {
    fn capabilities(&self) -> EngineCapabilities {
        #[cfg(target_os = "linux")]
        let (memory, pids) = self
            .delegation
            .as_ref()
            .map_or((false, false), |group| (group.memory, group.pids));
        #[cfg(not(target_os = "linux"))]
        let (memory, pids) = (false, false);
        EngineCapabilities {
            name: ENGINE,
            kind: OsSandboxKind::LinuxLandlockBubblewrap,
            enforces_memory_limit: memory,
            enforces_process_limit: pids,
            enforces_cpu_limit: cfg!(target_os = "linux"),
            enforces_file_limit: cfg!(target_os = "linux"),
            supports_local_proxy: false,
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn self_test(&self) -> Result<(), SandboxError> {
        Err(SandboxError::unavailable(
            "bubblewrap is used on Linux only",
        ))
    }

    #[cfg(target_os = "linux")]
    fn self_test(&self) -> Result<(), SandboxError> {
        if !self.bwrap.is_file() {
            return Err(SandboxError::unavailable(format!(
                "{} is not installed; install the `bubblewrap` package",
                self.bwrap.display()
            )));
        }
        let bwrap = self.bwrap.clone();
        probe::run(
            ENGINE,
            |home| BubblewrapEngine {
                bwrap,
                delegation: None,
                home,
            },
            // `bash` opens TCP connections itself; if it is not there the probe says so.
            "[ -x /usr/bin/bash ] || exit 13\n\
             /usr/bin/bash -c 'exec 3<>/dev/tcp/127.0.0.1/$0' \"$PORT\" >/dev/null 2>&1 && exit 26",
            userns_hint,
        )
    }

    #[cfg(not(target_os = "linux"))]
    fn prepare(&self, _spec: &ValidatedSpec) -> Result<Launch, SandboxError> {
        self.self_test()?;
        Err(SandboxError::unavailable(
            "bubblewrap is used on Linux only",
        ))
    }

    #[cfg(target_os = "linux")]
    fn prepare(&self, spec: &ValidatedSpec) -> Result<Launch, SandboxError> {
        // Never allow writes to kernel control files even when a caller grants
        // a wider path than it intended.
        for path in std::iter::once(&spec.worktree_root).chain(&spec.writable_paths) {
            if [Path::new("/sys"), Path::new("/proc"), Path::new("/dev")]
                .iter()
                .any(|system| path.starts_with(system) || system.starts_with(path))
            {
                return Err(SandboxError::InvalidSpec(
                    "a writable sandbox path overlaps a kernel filesystem".into(),
                ));
            }
        }
        check_program_is_readable(spec, &readable_roots(spec))?;
        let limits = spec.limits;
        let group = match (limits.max_memory_bytes, limits.max_processes) {
            (None, None) => None,
            (memory, tasks) => {
                let caps = self.capabilities();
                if memory.is_some() && !caps.enforces_memory_limit {
                    return Err(SandboxError::LimitNotEnforceable {
                        engine: ENGINE,
                        limit: "memory",
                    });
                }
                if tasks.is_some() && !caps.enforces_process_limit {
                    return Err(SandboxError::LimitNotEnforceable {
                        engine: ENGINE,
                        limit: "process count",
                    });
                }
                Some(
                    self.delegation
                        .as_ref()
                        .expect("delegation checked")
                        .create(&spec.run_id, limits)?,
                )
            }
        };
        let resources = LinuxLaunchResources::new(group, spec)?;
        let args = render_args(
            spec,
            &self.home,
            &resources.helper_source(),
            &resources.environment_source(),
        )?;
        let mut command = if let Some(group) = &resources.group {
            // Fixed shell code. The task environment and executable are only
            // activated by the private launcher after bubblewrap is active.
            let mut bootstrap = Command::new("/bin/sh");
            bootstrap
                .args([
                    "-c",
                    r#"printf '0\n' > "$1" || exit 125; shift; exec "$@""#,
                    "hilo-cgroup",
                ])
                .arg(group.membership())
                .arg(&self.bwrap);
            bootstrap
        } else {
            Command::new(&self.bwrap)
        };
        command.args(args).env_clear();
        Ok(Launch::LinuxCommand(command, resources))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::spec::ResourceLimits;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        spec: ValidatedSpec,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let worktree = home.join(".cache/hilo/wt");
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::write(home.join(".ssh/id_rsa"), "secret").unwrap();
        fs::write(home.join(".netrc"), "secret").unwrap();
        fs::create_dir_all(&worktree).unwrap();
        let spec = ValidatedSpec {
            terminal_device: None,
            mediate_worktree_reads: false,
            worktree_read_only: false,
            worktree_root: worktree.clone(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            cwd: worktree.clone(),
            env: BTreeMap::new(),
            read_only_paths: vec![home.clone()],
            writable_paths: Vec::new(),
            denied_read_paths: Vec::new(),
            preference_domains: Vec::new(),
            loopback_listen_ports: Vec::new(),
            network: NetworkPolicy::Denied,
            limits: ResourceLimits::default(),
            tmp_dir: worktree.join(".hilo-tmp/x"),
            run_id: "1-1-a".into(),
        };
        Fixture {
            _dir: dir,
            home,
            spec,
        }
    }

    fn position(args: &[OsString], flag: &str, value: &Path) -> Option<usize> {
        args.windows(2)
            .position(|pair| pair[0] == flag && pair[1] == value.as_os_str())
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn every_namespace_is_unshared_nothing_is_inherited_and_the_root_is_read_only() {
        let f = fixture();
        let args = strings(
            &render_args(
                &f.spec,
                &f.home,
                Path::new("/test-helper"),
                Path::new("/test-environment"),
            )
            .unwrap(),
        );
        for flag in [
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-net",
        ] {
            assert!(
                args.iter().any(|arg| arg == flag),
                "{flag} missing: {args:?}"
            );
        }
        assert!(!args.iter().any(|arg| arg == "--share-net"), "{args:?}");
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--bind-try" || arg == "--dev-bind"),
            "{args:?}"
        );
        // /home is not part of the system roots: the home of the user does not exist inside
        // except for what is shared on purpose.
        assert!(
            !args.iter().any(|arg| arg == "/home" || arg == "/root"),
            "{args:?}"
        );
        let remount = args.iter().rposition(|arg| arg == "--remount-ro").unwrap();
        let chdir = args.iter().position(|arg| arg == "--chdir").unwrap();
        let program = args.iter().position(|arg| arg == "/bin/sh").unwrap();
        assert!(remount < chdir && chdir < program);
        assert_eq!(&args[program + 1..], ["-c", "true"]);
    }

    #[test]
    fn a_private_tmp_is_mounted_unless_a_shared_path_is_under_tmp() {
        let f = fixture(); // its paths are under the temporary directory, i.e. /tmp on Linux
        let with_tmp = |args: &[OsString]| {
            args.windows(2)
                .any(|pair| pair[0] == "--tmpfs" && pair[1] == "/tmp")
        };
        let under_tmp = render_args(
            &f.spec,
            &f.home,
            Path::new("/test-helper"),
            Path::new("/test-environment"),
        )
        .unwrap();
        assert_eq!(
            with_tmp(&under_tmp),
            !f.spec.worktree_root.starts_with("/tmp")
        );
        // A worktree in a cache directory gets one.
        let mut elsewhere = fixture();
        elsewhere.spec.worktree_root = "/home/u/.cache/hilo/wt".into();
        elsewhere.spec.cwd = elsewhere.spec.worktree_root.clone();
        elsewhere.spec.read_only_paths = vec!["/home/u/project/node_modules".into()];
        assert!(with_tmp(
            &render_args(
                &elsewhere.spec,
                &elsewhere.home,
                Path::new("/test-helper"),
                Path::new("/test-environment")
            )
            .unwrap()
        ));
        // A shared path under /tmp removes it.
        elsewhere.spec.read_only_paths = vec!["/tmp/shared-packages".into()];
        assert!(!with_tmp(
            &render_args(
                &elsewhere.spec,
                &elsewhere.home,
                Path::new("/test-helper"),
                Path::new("/test-environment")
            )
            .unwrap()
        ));
    }

    #[test]
    fn the_worktree_is_the_only_writable_bind() {
        let f = fixture();
        let args = render_args(
            &f.spec,
            &f.home,
            Path::new("/test-helper"),
            Path::new("/test-environment"),
        )
        .unwrap();
        let writable: Vec<&OsString> = args
            .windows(3)
            .filter(|triple| triple[0] == "--bind")
            .map(|triple| &triple[1])
            .collect();
        assert_eq!(writable, vec![&OsString::from(&f.spec.worktree_root)]);
        assert!(position(&args, "--ro-bind", &f.home).is_some());
    }

    #[test]
    fn secrets_inside_a_shared_path_are_hidden_after_the_binds() {
        let f = fixture();
        let args = render_args(
            &f.spec,
            &f.home,
            Path::new("/test-helper"),
            Path::new("/test-environment"),
        )
        .unwrap();
        let share = position(&args, "--ro-bind", &f.home).unwrap();
        let ssh = position(&args, "--tmpfs", &f.home.join(".ssh")).expect(".ssh not hidden");
        let netrc = args
            .windows(3)
            .position(|triple| {
                triple[0] == "--ro-bind"
                    && triple[1] == "/dev/null"
                    && triple[2] == f.home.join(".netrc").as_os_str()
            })
            .expect(".netrc not hidden");
        let remount = args.iter().position(|arg| arg == "--remount-ro").unwrap();
        assert!(share < ssh && ssh < remount && share < netrc && netrc < remount);
        // A secret that does not exist is not mentioned (bubblewrap would refuse the mount).
        assert!(position(&args, "--tmpfs", &f.home.join(".aws")).is_none());
        // And one outside every shared path is not touched: it does not exist inside anyway.
        let mut unshared = fixture();
        unshared.spec.read_only_paths.clear();
        let args = render_args(
            &unshared.spec,
            &unshared.home,
            Path::new("/test-helper"),
            Path::new("/test-environment"),
        )
        .unwrap();
        assert!(position(&args, "--tmpfs", &unshared.home.join(".ssh")).is_none());
    }

    #[test]
    fn the_launcher_applies_cpu_and_file_limits_before_exec() {
        let mut f = fixture();
        f.spec.limits.max_cpu_time = Some(std::time::Duration::from_millis(1500));
        f.spec.limits.max_file_bytes = Some(4096);
        let args = strings(
            &render_args(
                &f.spec,
                &f.home,
                Path::new("/test-helper"),
                Path::new("/test-environment"),
            )
            .unwrap(),
        );
        assert!(args
            .windows(4)
            .any(|args| args == ["cpu", "2", "file", "4096"]));
        assert!(args.windows(2).any(|args| args == ["--", "/bin/sh"]));
    }

    #[test]
    fn the_local_proxy_is_refused() {
        let mut f = fixture();
        f.spec.network = NetworkPolicy::LocalProxyOnly("127.0.0.1:8080".parse().unwrap());
        assert!(matches!(
            render_args(
                &f.spec,
                &f.home,
                Path::new("/test-helper"),
                Path::new("/test-environment")
            ),
            Err(SandboxError::NetworkPolicyNotEnforceable { .. })
        ));
    }

    #[test]
    fn a_restricted_user_namespace_is_explained() {
        assert!(
            userns_hint("bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted")
                .unwrap()
                .contains("AppArmor")
        );
        assert!(
            userns_hint("bwrap: setting up uid map: Permission denied").is_some()
                || userns_hint("uid map").is_some()
        );
        assert!(userns_hint("some unrelated failure").is_none());
    }
}
