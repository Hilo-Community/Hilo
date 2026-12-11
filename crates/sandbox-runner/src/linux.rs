use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::statfs;

use crate::{ResourceLimits, SandboxError, ValidatedSpec};

/// Private launch files remain alive until bubblewrap has finished. The
/// staging directory is outside every path bound from the host.
#[derive(Debug)]
pub struct LinuxLaunchResources {
    staging: tempfile::TempDir,
    pub(crate) group: Option<TaskCgroup>,
}

impl LinuxLaunchResources {
    pub(crate) fn new(
        group: Option<TaskCgroup>,
        spec: &ValidatedSpec,
    ) -> Result<Self, SandboxError> {
        let prepare = || -> io::Result<Self> {
            let base = ["/tmp", "/var/tmp"]
                .iter()
                .filter_map(|base| Path::new(base).canonicalize().ok())
                .find(|base| {
                    [
                        Path::new("/usr"),
                        Path::new("/opt"),
                        Path::new("/etc"),
                        Path::new("/dev"),
                        Path::new("/proc"),
                    ]
                    .into_iter()
                    .chain(std::iter::once(spec.worktree_root.as_path()))
                    .chain(spec.read_only_paths.iter().map(PathBuf::as_path))
                    .chain(spec.writable_paths.iter().map(PathBuf::as_path))
                    .all(|root| !base.starts_with(root))
                })
                .ok_or_else(|| {
                    io::Error::other("no private staging location outside the shared paths")
                })?;
            let staging = tempfile::Builder::new()
                .prefix("hilo-launch-")
                .tempdir_in(base)?;
            let result = Self { staging, group };

            let mut helper = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o500)
                .open(result.helper_source())?;
            helper.write_all(include_bytes!(concat!(env!("OUT_DIR"), "/hilo-landlock")))?;
            let mut environment = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o400)
                .open(result.environment_source())?;
            for (key, value) in spec.environment() {
                environment.write_all(key.as_os_str().as_bytes())?;
                environment.write_all(b"=")?;
                environment.write_all(value.as_os_str().as_bytes())?;
                environment.write_all(b"\0")?;
            }
            Ok(result)
        };
        prepare().map_err(|error| {
            SandboxError::unavailable(format!("cannot stage the Landlock launcher: {error}"))
        })
    }

    pub(crate) fn helper_source(&self) -> PathBuf {
        self.staging.path().join("launcher")
    }

    pub(crate) fn environment_source(&self) -> PathBuf {
        self.staging.path().join("environment")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Delegation {
    root: PathBuf,
    pub(crate) memory: bool,
    pub(crate) pids: bool,
}

impl Delegation {
    /// This environment variable belongs to the Host's launch configuration.
    /// No sandbox request can supply or modify it.
    pub(crate) fn discover() -> Option<Self> {
        Self::at(Path::new(&std::env::var_os("HILO_SANDBOX_CGROUP")?))
    }

    pub(crate) fn at(root: &Path) -> Option<Self> {
        const CGROUP2_SUPER_MAGIC: u32 = 0x6367_7270;
        let root = root.canonicalize().ok()?;
        if !root.starts_with("/sys/fs/cgroup")
            || root == Path::new("/sys/fs/cgroup")
            || statfs(&root).ok()?.f_type as u32 != CGROUP2_SUPER_MAGIC
        {
            return None;
        }
        let controllers = fs::read_to_string(root.join("cgroup.subtree_control")).ok()?;
        let enabled = |name| controllers.split_whitespace().any(|entry| entry == name);
        Some(Self {
            root,
            memory: enabled("memory"),
            pids: enabled("pids"),
        })
    }

    pub(crate) fn create(
        &self,
        id: &str,
        limits: ResourceLimits,
    ) -> Result<TaskCgroup, SandboxError> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(SandboxError::InvalidSpec("invalid cgroup run ID".into()));
        }
        let path = self.root.join(format!("hilo-{id}"));
        let setup = || -> io::Result<TaskCgroup> {
            fs::create_dir(&path)?;
            let group = TaskCgroup(path);
            if let Some(bytes) = limits.max_memory_bytes {
                fs::write(group.0.join("memory.max"), bytes.to_string())?;
                fs::write(group.0.join("memory.swap.max"), "0")?;
                fs::write(group.0.join("memory.oom.group"), "1")?;
            }
            if let Some(tasks) = limits.max_processes {
                fs::write(group.0.join("pids.max"), tasks.to_string())?;
            }
            // Verify that the launch has a migration endpoint and teardown can
            // kill the whole domain. cgroupfs never creates missing controls.
            File::options()
                .write(true)
                .open(group.0.join("cgroup.procs"))?;
            File::options()
                .write(true)
                .open(group.0.join("cgroup.kill"))?;
            Ok(group)
        };
        setup().map_err(|error| {
            SandboxError::unavailable(format!("cannot configure task cgroup: {error}"))
        })
    }
}

#[derive(Debug)]
pub(crate) struct TaskCgroup(PathBuf);

impl TaskCgroup {
    pub(crate) fn membership(&self) -> PathBuf {
        self.0.join("cgroup.procs")
    }
}

impl Drop for TaskCgroup {
    fn drop(&mut self) {
        if let Err(error) = fs::write(self.0.join("cgroup.kill"), "1") {
            tracing::warn!(path = ?self.0, %error, "could not kill task cgroup");
        }
        // SIGKILL is asynchronous. All processes in this cgroup also belong
        // to the bubblewrap tree, which the runner reaps before releasing it.
        for _ in 0..20 {
            match fs::remove_dir(&self.0) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        tracing::warn!(path = ?self.0, "could not remove task cgroup");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn launcher_enforces_landlock_even_when_both_directories_are_visible() {
        let root = tempfile::tempdir().unwrap();
        let allowed = root.path().join("allowed");
        let denied = root.path().join("denied");
        fs::create_dir(&allowed).unwrap();
        fs::create_dir(&denied).unwrap();
        fs::write(denied.join("fixture"), "private").unwrap();
        let spec = crate::SandboxSpec::new(&allowed, "/bin/sh")
            .validate()
            .unwrap();
        let launch = LinuxLaunchResources::new(None, &spec).unwrap();
        let result = Command::new(launch.helper_source())
            .env_clear()
            .arg(launch.environment_source())
            .arg("rw")
            .arg(&allowed)
            .args([
                "--",
                "/bin/sh",
                "-ec",
                r#"
                printf ok > "$1/created"
                test -f "$2/fixture"
                if /bin/cat "$2/fixture"; then exit 13; fi
                if (printf bad > "$2/created"); then exit 14; fi
            "#,
                "probe",
            ])
            .arg(&allowed)
            .arg(&denied)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(fs::read_to_string(allowed.join("created")).unwrap(), "ok");
        assert!(!denied.join("created").exists());
    }
}
