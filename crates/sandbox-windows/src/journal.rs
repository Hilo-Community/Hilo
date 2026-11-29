//! A record of what a run changed outside its process, so that it can be undone even if the
//! Host dies before undoing it.
//!
//! Before a run creates its AppContainer profile and grants it access to directories, it writes
//! one file in the journal directory naming the profile and those directories, and keeps that
//! file open without sharing. Once the run has cleaned up, the file is deleted. If the Host dies
//! first, the kernel closes the file and it stays behind: the next start of the sandbox
//! ([`recover_stale_runs`]) undoes what it names. A file that cannot be opened is still held by
//! a live Host and is left alone, so two Hosts never undo each other's runs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::acl::{ensure_self_contained, is_owned_by_current_user, revoke_access};
use crate::container::{delete_profile, is_valid_name, Sid};

const EXTENSION: &str = "run";
const HEADER_V2: &str = "HILO-RUN-V2";
const FOOTER_V2: &str = "END";

/// The journal file of one live run.
#[derive(Debug)]
pub(crate) struct JournalEntry {
    path: PathBuf,
    /// Held open, unshared, while the run lives: this is what marks it as live.
    file: File,
}

impl JournalEntry {
    /// Creates `{profile}.run` atomically locked (`create_new(true)` + `share_mode(0)` in a single
    /// kernel open so concurrent `recover_stale_runs` callers never race on an unlocked file) and
    /// flushes a `HILO-RUN-V2 ... END` framed record before any profile or ACL change occurs.
    pub(crate) fn create(
        journal_dir: &Path,
        profile: &str,
        dirs: &[PathBuf],
        scratch_dir: Option<&Path>,
    ) -> io::Result<Self> {
        if !is_valid_name(profile) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid AppContainer profile name for journal",
            ));
        }
        let mut text = format!("{HEADER_V2}\nPROFILE:{profile}\n");
        if let Some(tmp) = scratch_dir {
            let tmp_str = tmp.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "scratch directory is not valid Unicode",
                )
            })?;
            text.push_str("TMP:");
            text.push_str(tmp_str);
            text.push('\n');
        }
        for dir in dirs {
            let dir = dir.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a journaled directory is not valid Unicode",
                )
            })?;
            text.push_str("ACL:");
            text.push_str(dir);
            text.push('\n');
        }
        text.push_str(FOOTER_V2);
        text.push('\n');

        fs::create_dir_all(journal_dir)?;
        let path = journal_dir.join(format!("{profile}.{EXTENSION}"));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)?;
        if let Err(err) = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(err);
        }
        Ok(Self { path, file })
    }

    /// Everything the run changed has been undone: the record is no longer needed. Without this
    /// call the file stays, and the next recovery undoes the run again.
    pub(crate) fn complete(self) {
        drop(self.file);
        let _ = fs::remove_file(&self.path);
    }
}

struct ParsedJournal<'a> {
    profile: &'a str,
    acl_dirs: Vec<&'a str>,
    scratch_dir: Option<&'a str>,
}

fn parse_journal(text: &str) -> Option<ParsedJournal<'_>> {
    let mut lines = text.lines();
    let first = lines.next()?;
    if first == HEADER_V2 {
        let mut profile: Option<&str> = None;
        let mut acl_dirs = Vec::new();
        let mut scratch_dir: Option<&str> = None;
        let mut saw_end = false;
        for line in lines {
            if line == FOOTER_V2 {
                saw_end = true;
                break;
            }
            if let Some(p) = line.strip_prefix("PROFILE:") {
                profile = Some(p);
            } else if let Some(t) = line.strip_prefix("TMP:") {
                if !t.is_empty() {
                    scratch_dir = Some(t);
                }
            } else {
                let d = line.strip_prefix("ACL:")?;
                if !d.is_empty() {
                    acl_dirs.push(d);
                }
            }
        }
        if !saw_end {
            return None;
        }
        let profile = profile.filter(|p| is_valid_name(p))?;
        Some(ParsedJournal {
            profile,
            acl_dirs,
            scratch_dir,
        })
    } else {
        // Backward compatibility with legacy v1 records (`<profile>\n<dir>...`).
        if !is_valid_name(first) {
            return None;
        }
        let acl_dirs = lines.filter(|line| !line.is_empty()).collect();
        Some(ParsedJournal {
            profile: first,
            acl_dirs,
            scratch_dir: None,
        })
    }
}

fn purge_stale_scratch(scratch: &Path) -> bool {
    let meta = match fs::symlink_metadata(scratch) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    if !matches!(is_owned_by_current_user(scratch), Ok(true)) {
        return false;
    }
    if ensure_self_contained(scratch).is_err() {
        return false;
    }
    if fs::remove_dir_all(scratch).is_err() {
        return false;
    }
    if let Some(parent) = scratch.parent() {
        let _ = fs::remove_dir(parent);
    }
    true
}

/// Undoes the runs whose Host died before cleaning up: removes their access from user-owned
/// directories they were granted, purges any leftover scratch folder, and deletes their
/// AppContainer profile (`DeleteAppContainerProfile`). Returns how many were undone.
/// Records held by a live Host are skipped; a record that cannot be read or undone completely
/// is kept for the next attempt, so that one bad record never blocks the sandbox. Only failing
/// to list the journal directory is an error.
pub fn recover_stale_runs(journal_dir: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(journal_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut recovered = 0;
    for entry in entries {
        let path = entry?.path();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if file_name.ends_with(".run.tmp") {
            // Host died while writing staging record before creating profile or mutating ACLs.
            if let Ok(file) = OpenOptions::new().read(true).share_mode(0).open(&path) {
                drop(file);
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some(EXTENSION) {
            continue;
        }
        let file = OpenOptions::new().read(true).share_mode(0).open(&path);
        // A sharing violation means a live Host holds the record; any other failure leaves it
        // for the next attempt.
        let Ok(mut file) = file else {
            continue;
        };
        let mut text = String::new();
        if file.read_to_string(&mut text).is_err() {
            continue;
        }
        let Some(parsed) = parse_journal(&text) else {
            if text.starts_with(HEADER_V2) {
                // Truncated v2 write: Host died before `sync_all()` finished and before any
                // AppContainer profile or ACL change could be performed.
                drop(file);
                let _ = fs::remove_file(&path);
            }
            continue;
        };
        let Ok(sid) = Sid::derive(parsed.profile) else {
            continue;
        };
        let mut undone = true;
        for dir in parsed.acl_dirs {
            undone &= revoke_access(Path::new(dir), &sid).is_ok();
        }
        if let Some(scratch) = parsed.scratch_dir {
            undone &= purge_stale_scratch(Path::new(scratch));
        }
        undone &= delete_profile(parsed.profile).is_ok();
        drop(file);
        if undone && fs::remove_file(&path).is_ok() {
            recovered += 1;
        }
    }
    Ok(recovered)
}
