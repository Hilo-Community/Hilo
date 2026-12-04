//! Bounded, protected post-reboot persistence for `ProposedEdit` sets (`LOT 14-D`).
//!
//! Security invariants:
//! 1. Restored proposals always wake up in [`RestoredProposalState::DormantPending`]; nothing is
//!    evaluated by the Judge or applied to a buffer without an explicit user action.
//! 2. Before reaching the Judge (`LOT-015`), both [`WorkspaceTrustGate`] and the full-file BLAKE3
//!    digest of the current Host text (live `Rope` or disk via [`WorkspaceText`]) must match. Any
//!    divergence (such as an unsaved `Rope` lost in a crash) transitions the set to
//!    [`RestoredProposalState::StaleBaseMismatch`] and blocks Judge evaluation and acceptance.
//! 3. At-rest storage is capped by a strict per-workspace byte quota (16 MiB default), written
//!    atomically (`tmp` + `fsync` + `rename`), and protected for a standard non-admin account
//!    via `0600` owner-only permissions on Unix and user-scoped DPAPI (`CryptProtectData` without
//!    `CRYPTPROTECT_LOCAL_MACHINE`) on Windows.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use constant_time_eq::constant_time_eq_32;
use host_core::{ropey::Rope, ChangeSet, GatedCapability, TrustError, WorkspaceTrustGate};
use sandbox_runner::{PathGuard, PathGuardError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::acp::{ProposedEdit, WorkspaceText, MAX_FILE_BYTES, MAX_SESSION_ITEMS};
use crate::judge::{
    changeset_from_proposals, AstChangeSetCompiler, CompileError, FileProposal, JudgeError,
    JudgeOutcome, JudgePipeline, JudgeProgress, JudgedChange, ReviewFile,
};
use crate::Millis;

/// Default strict on-disk quota per workspace (16 MiB).
pub const MAX_WORKSPACE_PERSISTENCE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of dormant proposal sets retained per workspace.
pub const MAX_PERSISTED_SETS: usize = 64;

const STORE_FILENAME: &str = "proposals.hpd";
const MAGIC: [u8; 4] = *b"HLPD";
const FORMAT_VERSION: u16 = 1;
const SCHEMA_VERSION: u16 = 1;
const HEADER_LEN: usize = 4 + 2 + 1 + 1 + 4 + 32; // 44 bytes

#[cfg(unix)]
const PROTECTION_UNIX_0600: u8 = 0x01;
#[cfg(windows)]
const PROTECTION_WINDOWS_DPAPI_USER: u8 = 0x02;
#[cfg(not(any(unix, windows)))]
const PROTECTION_HOST_OS: u8 = 0x03;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Lifecycle state of a persisted `ProposedEdit` batch across Host restarts (`LOT 14-D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RestoredProposalState {
    DormantPending,
    ReadyForJudge,
    StaleBaseMismatch,
    Dismissed,
}

/// Diagnostic recorded when a restored proposal's expected base BLAKE3 diverges from Host text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaleBaseMismatchInfo {
    pub path: String,
    pub expected_blake3: String,
    pub actual_blake3: String,
    pub reason: String,
}

/// One persisted batch of `ProposedEdit` items belonging to a workspace session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedProposalSet {
    pub set_id: String,
    pub conversation_id: Option<String>,
    pub task_id: String,
    pub agent_id: String,
    pub created_at_ms: Millis,
    pub state: RestoredProposalState,
    pub mismatch: Option<StaleBaseMismatchInfo>,
    pub edits: Vec<ProposedEdit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedWorkspaceFile {
    schema_version: u16,
    workspace_root: String,
    updated_at_ms: Millis,
    sets: Vec<PersistedProposalSet>,
}

/// Proof token produced only after `WorkspaceTrustGate` and BLAKE3 checks succeed.
#[derive(Debug, Clone)]
pub struct VerifiedProposalSet {
    set_id: String,
    task_id: String,
    changeset: ChangeSet,
    base_texts: BTreeMap<String, String>,
}

impl VerifiedProposalSet {
    #[must_use]
    pub fn set_id(&self) -> &str {
        &self.set_id
    }

    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    #[must_use]
    pub fn changeset(&self) -> &ChangeSet {
        &self.changeset
    }

    #[must_use]
    pub fn base_texts(&self) -> &BTreeMap<String, String> {
        &self.base_texts
    }
}

#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("proposal store I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("workspace root {0} is not valid UTF-8")]
    NonUtf8Workspace(PathBuf),
    #[error("invalid proposal set identifier {0:?}")]
    InvalidSetId(String),
    #[error(
        "proposal persistence quota exceeded: {projected_bytes} bytes > {quota_bytes} bytes limit"
    )]
    QuotaExceeded {
        projected_bytes: u64,
        quota_bytes: u64,
    },
    #[error("too many persisted proposal sets in workspace (max {MAX_PERSISTED_SETS})")]
    TooManySets,
    #[error("invalid proposal entry: {0}")]
    InvalidProposal(String),
    #[error("corrupt or unsupported proposal store at {path}: {reason}")]
    Corrupt { path: PathBuf, reason: String },
    #[error("insecure permissions on proposal store {path} (mode {mode:#o})")]
    InsecurePermissions { path: PathBuf, mode: u32 },
    #[error("at-rest protection failure: {0}")]
    Protection(String),
    #[error("serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("unknown proposal set {0}")]
    UnknownSet(String),
    #[error("workspace trust gate blocked restored proposal: {0}")]
    UntrustedWorkspace(#[from] TrustError),
    #[error("trust gate root {gate_root} does not match proposal workspace {store_root}")]
    WorkspaceMismatch {
        gate_root: PathBuf,
        store_root: PathBuf,
    },
    #[error("invalid proposal path: {0}")]
    Path(#[from] PathGuardError),
    #[error("stale base mismatch on {path}: expected BLAKE3 {expected}, got {actual} ({reason})")]
    StaleBaseMismatch {
        path: String,
        expected: String,
        actual: String,
        reason: String,
    },
    #[error("proposal compilation failed: {0}")]
    Compile(#[from] CompileError),
    #[error("Judge verification failed: {0}")]
    Judge(#[from] JudgeError),
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn workspace_dir_id(canonical_root: &str) -> String {
    blake3::hash(canonical_root.as_bytes()).to_hex().to_string()
}

#[cfg(windows)]
fn workspace_dpapi_entropy(canonical_root: &str) -> Vec<u8> {
    let mut entropy = Vec::with_capacity(24 + canonical_root.len());
    entropy.extend_from_slice(b"hilo.lot14d.dpapi.v1\0");
    entropy.extend_from_slice(canonical_root.as_bytes());
    entropy
}

fn expected_protection_tag() -> u8 {
    #[cfg(unix)]
    {
        PROTECTION_UNIX_0600
    }
    #[cfg(windows)]
    {
        PROTECTION_WINDOWS_DPAPI_USER
    }
    #[cfg(not(any(unix, windows)))]
    {
        PROTECTION_HOST_OS
    }
}

fn protect_payload(
    _canonical_root: &str,
    plaintext: &[u8],
) -> Result<(u8, Vec<u8>), PersistenceError> {
    #[cfg(windows)]
    {
        let entropy = workspace_dpapi_entropy(_canonical_root);
        let sealed = sandbox_windows::dpapi_protect_user(plaintext, &entropy)
            .map_err(|e| PersistenceError::Protection(e.to_string()))?;
        Ok((PROTECTION_WINDOWS_DPAPI_USER, sealed))
    }
    #[cfg(unix)]
    {
        Ok((PROTECTION_UNIX_0600, plaintext.to_vec()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok((PROTECTION_HOST_OS, plaintext.to_vec()))
    }
}

fn unprotect_payload(
    _canonical_root: &str,
    protection_tag: u8,
    body: &[u8],
) -> Result<Vec<u8>, PersistenceError> {
    if protection_tag != expected_protection_tag() {
        return Err(PersistenceError::Protection(format!(
            "unexpected protection kind {protection_tag:#x}"
        )));
    }
    #[cfg(windows)]
    {
        let entropy = workspace_dpapi_entropy(_canonical_root);
        sandbox_windows::dpapi_unprotect_user(body, &entropy)
            .map_err(|e| PersistenceError::Protection(e.to_string()))
    }
    #[cfg(not(windows))]
    {
        Ok(body.to_vec())
    }
}

/// Bounded, atomic, encrypted/permission-locked store for one workspace's dormant proposals.
pub struct DormantProposalStore {
    store_dir: PathBuf,
    file_path: PathBuf,
    workspace_root: PathBuf,
    workspace_key: String,
    quota_bytes: u64,
    sets: Mutex<Vec<PersistedProposalSet>>,
}

impl DormantProposalStore {
    /// Opens (or initializes) the store for `workspace_root` under `base_dir` with the 16 MiB quota.
    pub fn open(
        base_dir: impl AsRef<Path>,
        workspace_root: &Path,
    ) -> Result<Self, PersistenceError> {
        Self::open_with_quota(base_dir, workspace_root, MAX_WORKSPACE_PERSISTENCE_BYTES)
    }

    /// Opens the store with an explicit byte quota (`1..=MAX_WORKSPACE_PERSISTENCE_BYTES`).
    pub fn open_with_quota(
        base_dir: impl AsRef<Path>,
        workspace_root: &Path,
        quota_bytes: u64,
    ) -> Result<Self, PersistenceError> {
        let quota_bytes = quota_bytes.clamp(1, MAX_WORKSPACE_PERSISTENCE_BYTES);
        let workspace_root =
            workspace_root
                .canonicalize()
                .map_err(|source| PersistenceError::Io {
                    path: workspace_root.to_path_buf(),
                    source,
                })?;
        let workspace_key = workspace_root
            .to_str()
            .ok_or_else(|| PersistenceError::NonUtf8Workspace(workspace_root.clone()))?
            .to_string();
        let store_dir = base_dir.as_ref().join(workspace_dir_id(&workspace_key));
        ensure_private_dir(&store_dir)?;
        cleanup_stale_temps(&store_dir);
        let file_path = store_dir.join(STORE_FILENAME);
        let sets = if file_path.exists() {
            load_sets(&file_path, &workspace_key, quota_bytes)?
        } else {
            Vec::new()
        };
        Ok(Self {
            store_dir,
            file_path,
            workspace_root,
            workspace_key,
            quota_bytes,
            sets: Mutex::new(sets),
        })
    }

    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    #[must_use]
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    #[must_use]
    pub fn quota_bytes(&self) -> u64 {
        self.quota_bytes
    }

    /// Snapshot of all non-dismissed proposal sets in deterministic creation order.
    #[must_use]
    pub fn list(&self) -> Vec<PersistedProposalSet> {
        self.lock().clone()
    }

    #[must_use]
    pub fn get(&self, set_id: &str) -> Option<PersistedProposalSet> {
        self.lock().iter().find(|set| set.set_id == set_id).cloned()
    }

    /// Inserts or replaces a proposal batch in [`RestoredProposalState::DormantPending`] and
    /// flushes atomically under the workspace quota. If the quota would be exceeded, neither
    /// memory nor the existing on-disk file is modified.
    pub fn save_dormant_set(
        &self,
        set_id: impl Into<String>,
        conversation_id: Option<String>,
        task_id: impl Into<String>,
        agent_id: impl Into<String>,
        edits: Vec<ProposedEdit>,
        now: Millis,
    ) -> Result<PersistedProposalSet, PersistenceError> {
        let set_id = set_id.into();
        let task_id = task_id.into();
        let agent_id = agent_id.into();
        if !valid_id(&set_id) {
            return Err(PersistenceError::InvalidSetId(set_id));
        }
        if !valid_id(&task_id) || agent_id.is_empty() || agent_id.len() > 128 {
            return Err(PersistenceError::InvalidProposal(
                "invalid task_id or agent_id".into(),
            ));
        }
        if let Some(conv) = &conversation_id {
            if !valid_id(conv) {
                return Err(PersistenceError::InvalidProposal(
                    "invalid conversation_id".into(),
                ));
            }
        }
        validate_edits(&edits)?;

        let mut guard = self.lock();
        let mut staged = guard.clone();
        let entry = PersistedProposalSet {
            set_id: set_id.clone(),
            conversation_id,
            task_id,
            agent_id,
            created_at_ms: now,
            state: RestoredProposalState::DormantPending,
            mismatch: None,
            edits,
        };
        if let Some(existing) = staged.iter_mut().find(|s| s.set_id == set_id) {
            *existing = entry.clone();
        } else {
            if staged.len() >= MAX_PERSISTED_SETS {
                return Err(PersistenceError::TooManySets);
            }
            staged.push(entry.clone());
        }
        self.write_atomic(&staged, now)?;
        *guard = staged;
        Ok(entry)
    }

    /// Explicitly dismisses (`RestoredProposalState::Dismissed`) and purges a persisted set.
    pub fn dismiss_set(
        &self,
        set_id: &str,
        now: Millis,
    ) -> Result<RestoredProposalState, PersistenceError> {
        let mut guard = self.lock();
        if !guard.iter().any(|set| set.set_id == set_id) {
            return Err(PersistenceError::UnknownSet(set_id.to_string()));
        }
        let mut staged = guard.clone();
        staged.retain(|set| set.set_id != set_id);
        self.write_or_remove(&staged, now)?;
        *guard = staged;
        Ok(RestoredProposalState::Dismissed)
    }

    /// Re-verifies the workspace trust gate and full-file BLAKE3 hashes against the Host reader
    /// (`Rope` if open in `host-core`, else disk).
    ///
    /// - Any trust failure leaves the set in `DormantPending` and refuses execution.
    /// - Any BLAKE3 divergence (including a lost unsaved `Rope` buffer after a crash) durably
    ///   transitions the set to [`RestoredProposalState::StaleBaseMismatch`] and blocks Judge
    ///   submission.
    /// - On exact match, transitions the set to [`RestoredProposalState::ReadyForJudge`] and
    ///   returns a [`VerifiedProposalSet`] token.
    pub fn prepare_for_judge(
        &self,
        set_id: &str,
        gate: &WorkspaceTrustGate,
        reader: &dyn WorkspaceText,
        allowed_paths: &[String],
        forbidden_paths: &[String],
        now: Millis,
    ) -> Result<VerifiedProposalSet, PersistenceError> {
        if gate.workspace_root() != self.workspace_root {
            return Err(PersistenceError::WorkspaceMismatch {
                gate_root: gate.workspace_root().to_path_buf(),
                store_root: self.workspace_root.clone(),
            });
        }
        gate.authorize(GatedCapability::WorkspaceLocalBinary)?;

        let target = {
            let guard = self.lock();
            let set = guard
                .iter()
                .find(|s| s.set_id == set_id)
                .ok_or_else(|| PersistenceError::UnknownSet(set_id.to_string()))?;
            if let (RestoredProposalState::StaleBaseMismatch, Some(info)) =
                (set.state, &set.mismatch)
            {
                return Err(PersistenceError::StaleBaseMismatch {
                    path: info.path.clone(),
                    expected: info.expected_blake3.clone(),
                    actual: info.actual_blake3.clone(),
                    reason: info.reason.clone(),
                });
            }
            if set.state == RestoredProposalState::Dismissed {
                return Err(PersistenceError::UnknownSet(set_id.to_string()));
            }
            set.clone()
        };

        let mut file_proposals = Vec::with_capacity(target.edits.len());
        let mut base_texts = BTreeMap::new();

        for edit in &target.edits {
            let relative = self.verify_edit_path(&edit.path, allowed_paths, forbidden_paths)?;
            let recorded_old_hash = blake3::hash(edit.old_text.as_bytes()).to_hex().to_string();
            if recorded_old_hash != edit.base_content_hash {
                let info = StaleBaseMismatchInfo {
                    path: relative.clone(),
                    expected_blake3: edit.base_content_hash.clone(),
                    actual_blake3: recorded_old_hash.clone(),
                    reason: "recorded old_text does not match base_content_hash".into(),
                };
                self.mark_stale_mismatch(set_id, info.clone(), now)?;
                return Err(PersistenceError::StaleBaseMismatch {
                    path: info.path,
                    expected: info.expected_blake3,
                    actual: info.actual_blake3,
                    reason: info.reason,
                });
            }

            let current_text = match reader.text(&relative) {
                Ok(text) => text,
                Err(reason) => {
                    let info = StaleBaseMismatchInfo {
                        path: relative.clone(),
                        expected_blake3: edit.base_content_hash.clone(),
                        actual_blake3: String::from("<missing>"),
                        reason: format!("current file could not be read: {reason}"),
                    };
                    self.mark_stale_mismatch(set_id, info.clone(), now)?;
                    return Err(PersistenceError::StaleBaseMismatch {
                        path: info.path,
                        expected: info.expected_blake3,
                        actual: info.actual_blake3,
                        reason: info.reason,
                    });
                }
            };

            let actual_blake3 = blake3::hash(current_text.as_bytes()).to_hex().to_string();
            if actual_blake3 != edit.base_content_hash {
                let info = StaleBaseMismatchInfo {
                    path: relative.clone(),
                    expected_blake3: edit.base_content_hash.clone(),
                    actual_blake3: actual_blake3.clone(),
                    reason: "Host current content (Rope or disk) diverged from proposal base"
                        .into(),
                };
                self.mark_stale_mismatch(set_id, info.clone(), now)?;
                return Err(PersistenceError::StaleBaseMismatch {
                    path: info.path,
                    expected: info.expected_blake3,
                    actual: info.actual_blake3,
                    reason: info.reason,
                });
            }

            base_texts.insert(relative.clone(), current_text);
            file_proposals.push(FileProposal {
                path: relative,
                old_text: edit.old_text.clone(),
                new_text: edit.new_text.clone(),
            });
        }

        let changeset =
            changeset_from_proposals(&target.set_id, &target.task_id, 0, &file_proposals)
                .ok_or_else(|| {
                    PersistenceError::InvalidProposal("restored proposal makes no change".into())
                })?;

        {
            let mut guard = self.lock();
            let mut staged = guard.clone();
            let set = staged
                .iter_mut()
                .find(|s| s.set_id == set_id)
                .ok_or_else(|| PersistenceError::UnknownSet(set_id.to_string()))?;
            set.state = RestoredProposalState::ReadyForJudge;
            set.mismatch = None;
            self.write_atomic(&staged, now)?;
            *guard = staged;
        }

        Ok(VerifiedProposalSet {
            set_id: target.set_id,
            task_id: target.task_id,
            changeset,
            base_texts,
        })
    }

    /// Evaluates a restored proposal set through the `LOT-015` [`JudgePipeline`] after enforcing
    /// both [`WorkspaceTrustGate`] and full-file BLAKE3 verification. Produces a [`JudgedChange`]
    /// awaiting human review (`[✓ Accept]` / `[✕ Reject]`) and removes the dormant entry once
    /// handed over to the Judge review queue.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_with_judge(
        &self,
        set_id: &str,
        review_id: impl Into<String>,
        gate: &WorkspaceTrustGate,
        reader: &dyn WorkspaceText,
        allowed_paths: &[String],
        forbidden_paths: &[String],
        pipeline: &JudgePipeline,
        buffers: &BTreeMap<String, String>,
        impacted_tests: &[String],
        now: Millis,
        on_progress: &mut dyn FnMut(JudgeProgress),
    ) -> Result<(JudgedChange, JudgeOutcome), PersistenceError> {
        let verified =
            self.prepare_for_judge(set_id, gate, reader, allowed_paths, forbidden_paths, now)?;
        let compiled = AstChangeSetCompiler::compile_changeset(&verified.changeset, |path| {
            verified.base_texts.get(path).map(|t| Rope::from_str(t))
        })?;
        let outcome =
            pipeline.evaluate_changeset(&compiled, 1, buffers, impacted_tests, on_progress)?;
        let change = JudgedChange {
            review_id: review_id.into(),
            changeset: verified.changeset,
            files: compiled
                .files
                .iter()
                .map(|file| ReviewFile::from_compiled(&verified.base_texts[&file.file_path], file))
                .collect(),
            evidence: outcome.evidence.clone(),
            attempts: 1,
        };
        let _ = self.dismiss_set(set_id, now)?;
        Ok((change, outcome))
    }

    fn verify_edit_path(
        &self,
        raw_path: &str,
        allowed_paths: &[String],
        forbidden_paths: &[String],
    ) -> Result<String, PersistenceError> {
        let normalized = crate::policy::paths::normalize(raw_path)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                PersistenceError::InvalidProposal(format!("invalid relative path {raw_path:?}"))
            })?;
        if !crate::policy::paths::permitted(&normalized, allowed_paths, forbidden_paths) {
            return Err(PersistenceError::InvalidProposal(format!(
                "path {normalized:?} is denied by workspace policy"
            )));
        }
        let candidate = self.workspace_root.join(&normalized);
        if candidate.exists() {
            let resolved = PathGuard::verify_within_worktree(&self.workspace_root, &candidate)?;
            let rel = resolved
                .strip_prefix(&self.workspace_root)
                .map_err(|_| {
                    PersistenceError::InvalidProposal("resolved path escaped workspace".into())
                })?
                .to_string_lossy()
                .replace('\\', "/");
            if !crate::policy::paths::permitted(&rel, allowed_paths, forbidden_paths) {
                return Err(PersistenceError::InvalidProposal(format!(
                    "resolved path {rel:?} is denied by workspace policy"
                )));
            }
            Ok(rel)
        } else {
            let parent = candidate.parent().ok_or_else(|| {
                PersistenceError::InvalidProposal("missing parent directory".into())
            })?;
            let resolved_parent = PathGuard::verify_within_worktree(&self.workspace_root, parent)?;
            let file_name = candidate
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| PersistenceError::InvalidProposal("invalid file name".into()))?;
            let joined = resolved_parent.join(file_name);
            let rel = joined
                .strip_prefix(&self.workspace_root)
                .map_err(|_| {
                    PersistenceError::InvalidProposal("resolved path escaped workspace".into())
                })?
                .to_string_lossy()
                .replace('\\', "/");
            Ok(rel)
        }
    }

    fn mark_stale_mismatch(
        &self,
        set_id: &str,
        info: StaleBaseMismatchInfo,
        now: Millis,
    ) -> Result<(), PersistenceError> {
        let mut guard = self.lock();
        let mut staged = guard.clone();
        if let Some(set) = staged.iter_mut().find(|s| s.set_id == set_id) {
            set.state = RestoredProposalState::StaleBaseMismatch;
            set.mismatch = Some(info);
            self.write_atomic(&staged, now)?;
            *guard = staged;
        }
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PersistedProposalSet>> {
        self.sets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_or_remove(
        &self,
        sets: &[PersistedProposalSet],
        now: Millis,
    ) -> Result<(), PersistenceError> {
        if sets.is_empty() {
            match fs::remove_file(&self.file_path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(PersistenceError::Io {
                    path: self.file_path.clone(),
                    source,
                }),
            }
        } else {
            self.write_atomic(sets, now)
        }
    }

    fn write_atomic(
        &self,
        sets: &[PersistedProposalSet],
        now: Millis,
    ) -> Result<(), PersistenceError> {
        ensure_private_dir(&self.store_dir)?;
        let payload = bincode::serialize(&PersistedWorkspaceFile {
            schema_version: SCHEMA_VERSION,
            workspace_root: self.workspace_key.clone(),
            updated_at_ms: now,
            sets: sets.to_vec(),
        })?;
        let (protection_tag, protected) = protect_payload(&self.workspace_key, &payload)?;
        let body_len =
            u32::try_from(protected.len()).map_err(|_| PersistenceError::QuotaExceeded {
                projected_bytes: u64::MAX,
                quota_bytes: self.quota_bytes,
            })?;
        let envelope_len = (HEADER_LEN as u64).saturating_add(u64::from(body_len));
        let sibling_bytes = other_directory_bytes(&self.store_dir, &self.file_path)?;
        let projected_bytes = sibling_bytes.saturating_add(envelope_len);
        if projected_bytes > self.quota_bytes {
            return Err(PersistenceError::QuotaExceeded {
                projected_bytes,
                quota_bytes: self.quota_bytes,
            });
        }

        let mut envelope = Vec::with_capacity(HEADER_LEN + protected.len());
        envelope.extend_from_slice(&MAGIC);
        envelope.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        envelope.push(protection_tag);
        envelope.push(0u8);
        envelope.extend_from_slice(&body_len.to_le_bytes());
        envelope.extend_from_slice(blake3::hash(&protected).as_bytes());
        envelope.extend_from_slice(&protected);

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.store_dir.join(format!(
            ".{STORE_FILENAME}.tmp.{}.{seq}",
            std::process::id()
        ));

        let write_result = (|| -> Result<(), PersistenceError> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.share_mode(0);
            }
            let mut file = options
                .open(&tmp_path)
                .map_err(|source| PersistenceError::Io {
                    path: tmp_path.clone(),
                    source,
                })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .map_err(|source| PersistenceError::Io {
                        path: tmp_path.clone(),
                        source,
                    })?;
            }
            file.write_all(&envelope)
                .and_then(|()| file.sync_all())
                .map_err(|source| PersistenceError::Io {
                    path: tmp_path.clone(),
                    source,
                })?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(source) = fs::rename(&tmp_path, &self.file_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(PersistenceError::Io {
                path: self.file_path.clone(),
                source,
            });
        }
        sync_parent(&self.file_path)?;
        Ok(())
    }
}

fn validate_edits(edits: &[ProposedEdit]) -> Result<(), PersistenceError> {
    if edits.is_empty() {
        return Err(PersistenceError::InvalidProposal(
            "proposal set cannot be empty".into(),
        ));
    }
    if edits.len() > MAX_SESSION_ITEMS {
        return Err(PersistenceError::InvalidProposal(
            "proposal count exceeds session bound".into(),
        ));
    }
    for edit in edits {
        if edit.id.is_empty() || edit.id.len() > 128 {
            return Err(PersistenceError::InvalidProposal("invalid edit id".into()));
        }
        if edit.path.is_empty() || edit.path.len() > 4096 {
            return Err(PersistenceError::InvalidProposal(
                "invalid edit path".into(),
            ));
        }
        if edit.old_text.len() > MAX_FILE_BYTES || edit.new_text.len() > MAX_FILE_BYTES {
            return Err(PersistenceError::InvalidProposal(
                "proposal text exceeds MAX_FILE_BYTES".into(),
            ));
        }
        let computed = blake3::hash(edit.old_text.as_bytes()).to_hex();
        if computed.as_str() != edit.base_content_hash {
            return Err(PersistenceError::InvalidProposal(
                "base_content_hash does not match old_text BLAKE3".into(),
            ));
        }
    }
    Ok(())
}

fn load_sets(
    file_path: &Path,
    expected_workspace: &str,
    quota_bytes: u64,
) -> Result<Vec<PersistedProposalSet>, PersistenceError> {
    let meta = fs::symlink_metadata(file_path).map_err(|source| PersistenceError::Io {
        path: file_path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "store file must not be a symlink".into(),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(PersistenceError::InsecurePermissions {
                path: file_path.to_path_buf(),
                mode,
            });
        }
    }
    if meta.len() > quota_bytes {
        return Err(PersistenceError::QuotaExceeded {
            projected_bytes: meta.len(),
            quota_bytes,
        });
    }
    let bytes = fs::read(file_path).map_err(|source| PersistenceError::Io {
        path: file_path.to_path_buf(),
        source,
    })?;
    if bytes.len() < HEADER_LEN {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "truncated HLPD header".into(),
        });
    }
    if bytes[0..4] != MAGIC {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "invalid HLPD magic".into(),
        });
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != FORMAT_VERSION {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: format!("unsupported HLPD format version {version}"),
        });
    }
    let protection_tag = bytes[6];
    if bytes[7] != 0 {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "non-zero reserved header byte".into(),
        });
    }
    let body_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if HEADER_LEN.saturating_add(body_len) != bytes.len() {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "body length mismatch".into(),
        });
    }
    let expected_mac: &[u8; 32] = bytes[12..44].try_into().expect("32-byte slice");
    let body = &bytes[HEADER_LEN..];
    if !constant_time_eq_32(blake3::hash(body).as_bytes(), expected_mac) {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "BLAKE3 body digest mismatch".into(),
        });
    }
    let plaintext = unprotect_payload(expected_workspace, protection_tag, body)?;
    let decoded: PersistedWorkspaceFile =
        bincode::deserialize(&plaintext).map_err(|_| PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "invalid bincode payload".into(),
        })?;
    if decoded.schema_version != SCHEMA_VERSION {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: format!("unsupported schema version {}", decoded.schema_version),
        });
    }
    if decoded.workspace_root != expected_workspace {
        return Err(PersistenceError::Corrupt {
            path: file_path.to_path_buf(),
            reason: "persisted workspace root mismatch".into(),
        });
    }
    if decoded.sets.len() > MAX_PERSISTED_SETS {
        return Err(PersistenceError::TooManySets);
    }

    // Invariant #1: on restart, every non-dismissed, non-mismatched set returns strictly dormant.
    let mut restored = Vec::with_capacity(decoded.sets.len());
    for mut set in decoded.sets {
        if set.state == RestoredProposalState::Dismissed {
            continue;
        }
        validate_edits(&set.edits)?;
        if set.state != RestoredProposalState::StaleBaseMismatch {
            set.state = RestoredProposalState::DormantPending;
            set.mismatch = None;
        }
        restored.push(set);
    }
    Ok(restored)
}

fn ensure_private_dir(dir: &Path) -> Result<(), PersistenceError> {
    fs::create_dir_all(dir).map_err(|source| PersistenceError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
            PersistenceError::Io {
                path: dir.to_path_buf(),
                source,
            }
        })?;
    }
    Ok(())
}

fn cleanup_stale_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!(".{STORE_FILENAME}.tmp.");
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with(&prefix))
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn other_directory_bytes(dir: &Path, target_file: &Path) -> Result<u64, PersistenceError> {
    let entries = fs::read_dir(dir).map_err(|source| PersistenceError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut total = 0u64;
    for entry in entries {
        let entry = entry.map_err(|source| PersistenceError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path == target_file {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), PersistenceError> {
    if let Some(parent) = path.parent() {
        fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|source| PersistenceError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn sync_parent(_path: &Path) -> Result<(), PersistenceError> {
    Ok(())
}
