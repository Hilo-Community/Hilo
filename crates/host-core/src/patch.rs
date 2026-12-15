//! Materialize a Git-format text patch against supplied document text without touching the workspace.

use std::collections::BTreeSet;
use std::path::Path;

use git2::{Delta, Diff, Index, IndexEntry, IndexTime, Patch, Repository};

const MAX_PATCH_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 64;
const MAX_BASE_BYTES: usize = 8 * MAX_PATCH_BYTES;
const TEXT_MODE: u32 = 0o100644;

pub struct PatchedText {
    pub path: String,
    pub before: String,
    pub after: String,
}

/// A pending patch contains only edits to existing UTF-8 documents.
pub fn apply_text_patch(
    input: &str,
    mut base: impl FnMut(&str) -> Result<String, String>,
) -> Result<Vec<PatchedText>, String> {
    if input.len() > MAX_PATCH_BYTES || input.contains('\0') {
        return Err("The patch must be text and at most 1 MiB".into());
    }
    let git_error = |error: git2::Error| format!("Patch: {error}");
    let diff = Diff::from_buffer(input.as_bytes()).map_err(git_error)?;
    let count = diff.deltas().len();
    if count == 0 || count > MAX_FILES {
        return Err("A patch must change between 1 and 64 text files".into());
    }
    let scratch = tempfile::tempdir().map_err(|error| error.to_string())?;
    let repo = Repository::init_bare(scratch.path()).map_err(git_error)?;
    let mut index = Index::new().map_err(git_error)?;
    let mut seen = BTreeSet::new();
    let mut original = Vec::with_capacity(count);
    let mut total_bytes = 0;
    for (number, delta) in diff.deltas().enumerate() {
        let new = delta.new_file();
        let old = delta.old_file();
        let path = new
            .path_bytes()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .filter(|path| safe_path(path))
            .ok_or("The patch contains an invalid file path")?;
        if !seen.insert(path.to_lowercase()) {
            return Err(format!("The patch changes {path} more than once"));
        }
        if delta.status() != Delta::Modified
            || old.path_bytes() != new.path_bytes()
            || !Patch::from_diff(&diff, number)
                .map_err(git_error)?
                .is_some_and(|patch| patch.num_hunks() > 0)
        {
            return Err(format!("{path}: expected edits to an existing text file"));
        }
        let before = base(path)?;
        total_bytes += before.len();
        if total_bytes > MAX_BASE_BYTES || before.contains('\0') {
            return Err(format!(
                "{path}: the patch base is too large or contains binary data"
            ));
        }
        let time = IndexTime::new(0, 0);
        index
            .add(&IndexEntry {
                ctime: time,
                mtime: time,
                dev: 0,
                ino: 0,
                mode: TEXT_MODE,
                uid: 0,
                gid: 0,
                file_size: 0,
                id: repo.blob(before.as_bytes()).map_err(git_error)?,
                flags: 0,
                flags_extended: 0,
                path: path.as_bytes().to_vec(),
            })
            .map_err(git_error)?;
        original.push((path, before));
    }
    let tree = repo
        .find_tree(index.write_tree_to(&repo).map_err(git_error)?)
        .map_err(git_error)?;
    let applied = repo.apply_to_tree(&tree, &diff, None).map_err(git_error)?;
    original
        .into_iter()
        .map(|(path, before)| {
            let entry = applied
                .get_path(Path::new(path), 0)
                .filter(|entry| entry.mode == TEXT_MODE)
                .ok_or_else(|| format!("{path}: file type and mode changes are unsupported"))?;
            let blob = repo.find_blob(entry.id).map_err(git_error)?;
            let after = std::str::from_utf8(blob.content())
                .ok()
                .filter(|text| !text.contains('\0'))
                .ok_or_else(|| format!("{path}: expected UTF-8 text"))?;
            Ok(PatchedText {
                path: path.to_owned(),
                before,
                after: after.to_owned(),
            })
        })
        .collect()
}

fn safe_path(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && !part.ends_with(['.', ' '])
                && !part.eq_ignore_ascii_case(".git")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/src/a.txt b/src/a.txt\n\
        --- a/src/a.txt\n+++ b/src/a.txt\n@@ -1 +1 @@\n-avant\n+après\n\
        diff --git a/b.txt b/b.txt\n\
        --- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-before\n+after\n";

    #[test]
    fn applies_two_text_edits_against_supplied_bases() {
        let files = apply_text_patch(PATCH, |path| {
            Ok(if path == "src/a.txt" {
                "avant\n"
            } else {
                "before\n"
            }
            .into())
        })
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(
            (&*files[0].path, &*files[0].before, &*files[0].after),
            ("src/a.txt", "avant\n", "après\n")
        );
        assert_eq!((&*files[1].path, &*files[1].after), ("b.txt", "after\n"));
    }

    #[test]
    fn refuses_stale_bases_and_never_reads_protected_paths() {
        assert!(apply_text_patch(PATCH, |_| Ok("different\n".into())).is_err());
        for path in ["../outside", ".GIT/config", "src/../b.txt"] {
            let hostile = PATCH.replace("src/a.txt", path);
            assert!(
                apply_text_patch(&hostile, |_| panic!("unsafe path reached the reader")).is_err()
            );
        }
    }
}
