//! The private temporary directory of a run, and run identifiers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::error::SandboxError;
use crate::spec::TMP_DIR_NAME;

static COUNTER: AtomicU64 = AtomicU64::new(1);

/// Held while a run creates or removes the shared `TMP_DIR_NAME` parent of its directory.
static PARENTS: Mutex<()> = Mutex::new(());

/// A fresh identifier, unique among the runs of this Host and, with the process id and the
/// clock, across Hosts. Letters, digits and `-` only.
pub(crate) fn new_run_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "{}-{}-{nanos:x}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// The private temporary directory of one run, inside the worktree. Removed when dropped.
#[derive(Debug)]
pub(crate) struct TmpDir {
    path: PathBuf,
    parent: PathBuf,
}

impl TmpDir {
    pub(crate) fn create(worktree_root: &Path) -> Result<Self, SandboxError> {
        let parent = worktree_root.join(TMP_DIR_NAME);
        // A run ending removes the shared parent once it is empty (see `Drop`): without this
        // lock it could do so between our check of the parent and the creation of our own
        // directory in it, and a run starting while another ends (an agent relaunched after
        // its login) would fail.
        let _parents = PARENTS.lock().unwrap_or_else(PoisonError::into_inner);
        match fs::symlink_metadata(&parent) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(SandboxError::InvalidSpec(format!(
                    "{TMP_DIR_NAME} exists in the worktree and is not a plain directory"
                )))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => create_private_dir(&parent)?,
            Err(error) => return Err(error.into()),
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        let name = format!(
            "{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = parent.join(name);
        create_private_dir(&path)?;
        Ok(Self { path, parent })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
        let _parents = PARENTS.lock().unwrap_or_else(PoisonError::into_inner);
        // Only succeeds when empty: the worktree is left as it was.
        let _ = fs::remove_dir(&self.parent);
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs that start while others end must not fail because an ending run removed the shared
    /// parent directory between the check and the creation of the new run's directory.
    #[test]
    fn runs_starting_while_others_end_always_get_their_directory() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().to_path_buf();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        let dir = TmpDir::create(&root).expect("private tmp dir");
                        assert!(dir.path().is_dir());
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(
            !root.join(TMP_DIR_NAME).exists(),
            "the worktree is left as it was"
        );
    }
}
