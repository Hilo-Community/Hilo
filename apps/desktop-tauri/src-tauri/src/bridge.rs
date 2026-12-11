//! Binary IPC bridge between the Tauri shell, CodeMirror 6 and the Rust host crates.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use context_engine::{
    AclAndSecretScanner, ContextSearchHit, IncrementalAstParser, InputEdit, RopeTextProvider,
    SqliteWalContextEngine, SupportedAstLanguage, SyntaxTree,
};
use host_core::{
    decode_editor_transaction_ipc, encode_editor_snapshot_ipc, BackgroundServicesStatus,
    DocumentError, DocumentService, EditorSnapshot, LazyBootError, LazyBootOrchestrator,
    LazyBootReadySnapshot,
};

/// Keep the active buffer only. Rope identity guards against session replacement,
/// reloads and transactions that bypass the observed editor path.
#[derive(Debug)]
struct CachedAst {
    rope: host_core::ropey::Rope,
    tree: Arc<SyntaxTree>,
    edits: Vec<InputEdit>,
}

impl CachedAst {
    fn record(
        &mut self,
        before: &host_core::ropey::Rope,
        changes: &[host_core::TextChange],
        after: &host_core::ropey::Rope,
    ) -> Option<()> {
        // A cold parse is cheaper than an unbounded queue after a large paste or restore.
        if self.edits.len().saturating_add(changes.len()) > 256 {
            return None;
        }
        let mut current = before.clone();
        for (index, change) in changes.iter().enumerate() {
            let span = host_core::utf16_span_to_utf8(&current, change.range_utf16).ok()?;
            self.edits
                .push(context_engine::build_input_edit_for_utf8_range(
                    &current,
                    span.start,
                    span.end,
                    &change.inserted_text,
                ));
            // Only a subsequent change in this transaction needs an intermediate rope.
            if index + 1 < changes.len() {
                let start = current.byte_to_char(span.start.as_usize());
                let end = current.byte_to_char(span.end.as_usize());
                current.remove(start..end);
                current.insert(start, &change.inserted_text);
            }
        }
        self.rope = after.clone();
        Some(())
    }
}

/// Parse and project away from the editor lock. Both symbol search and LSP
/// enrichment read the same native tree for a given rope snapshot.
pub(crate) fn document_ast(
    bridge: &Mutex<DesktopBinaryEditorBridge>,
    id: &str,
    generation: u32,
) -> Option<(Arc<SyntaxTree>, Option<DocumentImports>)> {
    let language = SupportedAstLanguage::from_path(id);
    let (rope, revision, path, previous) = {
        let bridge = bridge.lock().ok()?;
        let session = bridge.documents.session(id, generation).ok()?;
        let rope = session.rope().clone();
        let previous = bridge
            .ast
            .as_ref()
            .filter(|cache| cache.rope.is_instance(&rope) && cache.tree.language == language)
            .map(|cache| (Arc::clone(&cache.tree), cache.edits.clone()));
        (
            rope,
            session.interactive_revision(),
            session.disk_path().map(Path::to_path_buf),
            previous,
        )
    };
    let tree = match previous {
        Some((tree, edits)) if edits.is_empty() => tree,
        previous => {
            let old = previous.map(|(tree, edits)| {
                let mut old = tree.as_ref().clone();
                for edit in edits {
                    old.edit(&edit);
                }
                old
            });
            Arc::new(IncrementalAstParser::new().parse_with(
                language,
                &RopeTextProvider::new(&rope),
                old.as_ref(),
            ))
        }
    };
    let imports = path.map(|disk_path| DocumentImports {
        disk_path,
        revision,
        rope: rope.clone(),
        imports: tree.imports(),
    });
    let mut bridge = bridge.lock().ok()?;
    if !bridge
        .documents
        .session(id, generation)
        .ok()?
        .rope()
        .is_instance(&rope)
    {
        return None;
    }
    bridge.ast = Some(CachedAst {
        rope,
        tree: Arc::clone(&tree),
        edits: Vec::new(),
    });
    Some((tree, imports))
}

#[derive(Debug, Clone)]
pub struct DocumentImports {
    pub disk_path: PathBuf,
    pub revision: u32,
    pub rope: host_core::ropey::Rope,
    pub imports: Vec<context_engine::ImportDeclaration>,
}

/// Binary IPC bridge connecting the Tauri v2 shell and CodeMirror 6 (`LOT-004`, `LOT-005`)
/// to `host_core::DocumentService` and `LazyBootOrchestrator`.
#[derive(Debug)]
pub struct DesktopBinaryEditorBridge {
    documents: DocumentService,
    ast: Option<CachedAst>,
    lazy_boot: LazyBootOrchestrator,
}

impl Default for DesktopBinaryEditorBridge {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

impl DesktopBinaryEditorBridge {
    #[must_use]
    pub fn new_in_memory() -> Self {
        Self {
            documents: DocumentService::new_in_memory(),
            lazy_boot: LazyBootOrchestrator::new(),
            ast: None,
        }
    }

    pub fn with_journal(
        journal_path: impl Into<std::path::PathBuf>,
    ) -> Result<Self, DocumentError> {
        Ok(Self {
            documents: DocumentService::with_journal(journal_path)?,
            lazy_boot: LazyBootOrchestrator::new(),
            ast: None,
        })
    }

    /// Execute Lazy Boot Phase 1 (`workspace_session_cache.bin` + active buffer restoration in `< 3 s`).
    pub fn lazy_boot_restore(
        &mut self,
        cache_dir: Option<&Path>,
    ) -> Result<LazyBootReadySnapshot, LazyBootError> {
        self.lazy_boot
            .restore_interactive_session(cache_dir, &mut self.documents)
    }

    /// Spawn low-priority Tokio tasks to initialize heavy secondary services after window restoration.
    pub fn spawn_background_services(&self) -> tokio::task::JoinHandle<BackgroundServicesStatus> {
        self.lazy_boot.spawn_deferred_background_services()
    }

    #[must_use]
    pub fn background_services_status(&self) -> BackgroundServicesStatus {
        self.lazy_boot.background_status()
    }

    pub fn open_document_binary(
        &mut self,
        document_id: impl Into<String>,
        session_generation: u32,
        initial_text: &str,
    ) -> Result<Vec<u8>, DocumentError> {
        let snapshot: EditorSnapshot = self.documents.open_document_from_str(
            document_id,
            session_generation,
            None,
            initial_text,
        )?;
        encode_editor_snapshot_ipc(&snapshot).map_err(|error| {
            DocumentError::EditorIpc(format!("EditorSnapshot IPC encode failed: {error}"))
        })
    }

    /// Open a workspace file with the editor's current text (which may hold unsaved edits),
    /// keeping the disk path and hash for saving and conflict detection.
    pub fn open_document_with_editor_text_binary(
        &mut self,
        document_id: impl Into<String>,
        session_generation: u32,
        disk_path: impl Into<PathBuf>,
        editor_text: &str,
    ) -> Result<Vec<u8>, DocumentError> {
        let snapshot = self.documents.open_document_with_editor_text(
            document_id,
            session_generation,
            disk_path,
            editor_text,
        )?;
        encode_editor_snapshot_ipc(&snapshot).map_err(|error| {
            DocumentError::EditorIpc(format!("EditorSnapshot IPC encode failed: {error}"))
        })
    }

    pub fn apply_binary_transaction(&mut self, tx_bytes: &[u8]) -> Result<Vec<u8>, DocumentError> {
        let tx = decode_editor_transaction_ipc(tx_bytes).map_err(|error| {
            DocumentError::EditorIpc(format!("EditorTransaction IPC decode failed: {error}"))
        })?;
        let snapshot = self.documents.apply_transaction(tx)?;
        encode_editor_snapshot_ipc(&snapshot).map_err(|error| {
            DocumentError::EditorIpc(format!("EditorSnapshot IPC encode failed: {error}"))
        })
    }

    /// Like `apply_binary_transaction`, then hands the applied delta to `observe`: the text
    /// before the transaction, its changes, and the session after it. This is how language
    /// servers are fed from the `ropey` buffer without re-reading the document.
    ///
    /// Writes to the WAL in group-commit mode (`apply_transaction_unflushed`): the keystroke
    /// returns as soon as the change is in memory and written to the OS page cache, without
    /// waiting for an `fsync`. A background task durably flushes the journal shortly after
    /// (see `DesktopBinaryEditorBridge::flush_journal`); a save or app exit flushes it first.
    pub fn apply_binary_transaction_observed(
        &mut self,
        tx_bytes: &[u8],
        observe: impl FnOnce(
            &host_core::ropey::Rope,
            &[host_core::TextChange],
            &host_core::DocumentSession,
        ),
    ) -> Result<Vec<u8>, DocumentError> {
        let tx = decode_editor_transaction_ipc(tx_bytes).map_err(|error| {
            DocumentError::EditorIpc(format!("EditorTransaction IPC decode failed: {error}"))
        })?;
        let rope_before = self
            .documents
            .session(&tx.document_id, tx.session_generation)
            .ok()
            .map(|session| session.rope().clone());
        let (document_id, session_generation, changes) = (
            tx.document_id.clone(),
            tx.session_generation,
            tx.changes.clone(),
        );
        let snapshot = self.documents.apply_transaction_unflushed(tx)?;
        if let (Some(rope_before), Ok(session)) = (
            rope_before,
            self.documents.session(&document_id, session_generation),
        ) {
            if let Some(cache) = self
                .ast
                .as_mut()
                .filter(|cache| cache.rope.is_instance(&rope_before))
            {
                if cache
                    .record(&rope_before, &changes, session.rope())
                    .is_none()
                {
                    self.ast = None;
                }
            }
            observe(&rope_before, &changes, session);
        }
        encode_editor_snapshot_ipc(&snapshot).map_err(|error| {
            DocumentError::EditorIpc(format!("EditorSnapshot IPC encode failed: {error}"))
        })
    }

    /// Durably `fsync` any WAL entries written since the last flush, advancing every session's
    /// `journaled_revision`. Run on a short timer in the background and before app exit, so a
    /// keystroke never blocks on disk I/O.
    pub fn flush_journal(&mut self) -> Result<(), DocumentError> {
        self.documents.flush_journal()?;
        Ok(())
    }

    #[must_use]
    pub const fn document_service(&self) -> &DocumentService {
        &self.documents
    }

    pub fn documents_mut(&mut self) -> &mut DocumentService {
        &mut self.documents
    }

    /// A copy (O(1)) of a live buffer, to work on without holding the bridge.
    pub fn document_rope(
        &self,
        document_id: &str,
        session_generation: u32,
    ) -> Option<host_core::ropey::Rope> {
        self.documents
            .session(document_id, session_generation)
            .ok()
            .map(|session| session.rope().clone())
    }

    /// The imports of a live buffer with the text, revision and file they were read from.
    pub fn document_imports(
        &self,
        document_id: &str,
        session_generation: u32,
    ) -> Option<DocumentImports> {
        let session = self
            .documents
            .session(document_id, session_generation)
            .ok()?;
        let mut parser = IncrementalAstParser::new();
        let provider = RopeTextProvider::new(session.rope());
        let tree = parser.parse_with(
            SupportedAstLanguage::from_path(document_id),
            &provider,
            None,
        );
        Some(DocumentImports {
            disk_path: session.disk_path()?.to_path_buf(),
            revision: session.interactive_revision(),
            rope: session.rope().clone(),
            imports: tree.imports(),
        })
    }

    /// Query `SqliteWalContextEngine` (`LOT-008`) after synchronizing `UnsavedBufferOverlay`
    /// from `DocumentService` so unsaved edits in CodeMirror 6 take 100% priority.
    pub fn search_workspace_hybrid(
        &self,
        context_engine: &mut SqliteWalContextEngine,
        workspace_root: Option<&Path>,
        query: &str,
        limit: usize,
    ) -> Vec<ContextSearchHit> {
        context_engine
            .overlay_mut()
            .sync_from_document_service(workspace_root, &self.documents);
        context_engine.query_hybrid(query, limit)
    }

    /// Create an initialized `SqliteWalContextEngine` at `db_path` with default `AclAndSecretScanner`.
    pub fn open_context_engine(
        db_path: &Path,
        git_branch: &str,
    ) -> Result<SqliteWalContextEngine, context_engine::ContextStorageError> {
        SqliteWalContextEngine::open(db_path, git_branch, AclAndSecretScanner::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use host_core::{
        encode_editor_transaction_ipc, EditorSelection, EditorTransaction, TextChange,
        TransactionOrigin, Utf16CodeUnitOffset, Utf16Span, CONTRACT_SCHEMA_VERSION,
    };

    #[test]
    fn desktop_binary_editor_bridge_applies_transactions_and_guards_stale_generations() {
        let mut bridge = DesktopBinaryEditorBridge::new_in_memory();
        let open_bytes = bridge
            .open_document_binary("main.ts", 1, "const a = 1;\n")
            .unwrap();
        assert_eq!(&open_bytes[..4], &0x434c_534e_u32.to_le_bytes());
        assert_eq!(
            bridge
                .document_service()
                .session("main.ts", 1)
                .unwrap()
                .interactive_revision(),
            0
        );

        let tx = EditorTransaction {
            schema_version: CONTRACT_SCHEMA_VERSION,
            document_id: "main.ts".to_string(),
            session_generation: 1,
            base_revision: 0,
            op_id: "op-1".to_string(),
            changes: vec![TextChange {
                range_utf16: Utf16Span::new(
                    Utf16CodeUnitOffset::new(10),
                    Utf16CodeUnitOffset::new(11),
                ),
                range_utf8: None,
                inserted_text: "42".to_string(),
            }],
            selection: EditorSelection::default(),
            origin: TransactionOrigin::User,
            ime_composing: false,
        };
        let tx_bytes = encode_editor_transaction_ipc(&tx).unwrap();
        let snap_bytes = bridge.apply_binary_transaction(&tx_bytes).unwrap();
        assert_eq!(&snap_bytes[..4], &0x434c_534e_u32.to_le_bytes());
        assert_eq!(
            bridge
                .document_service()
                .session("main.ts", 1)
                .unwrap()
                .text(),
            "const a = 42;\n"
        );
    }

    #[test]
    fn live_ast_reuses_only_the_matching_buffer_and_replays_sequential_edits() {
        let bridge = Mutex::new(DesktopBinaryEditorBridge::new_in_memory());
        bridge
            .lock()
            .unwrap()
            .open_document_binary("main.ts", 1, "const a = 1;\n")
            .unwrap();
        let initial = document_ast(&bridge, "main.ts", 1).unwrap().0;
        assert_eq!(initial.symbols()[0].name, "a");
        assert!(Arc::ptr_eq(
            &initial,
            &document_ast(&bridge, "main.ts", 1).unwrap().0
        ));
        let change = |start, end, text: &str| TextChange {
            range_utf16: Utf16Span::new(
                Utf16CodeUnitOffset::new(start),
                Utf16CodeUnitOffset::new(end),
            ),
            range_utf8: None,
            inserted_text: text.into(),
        };
        let tx = EditorTransaction {
            schema_version: CONTRACT_SCHEMA_VERSION,
            document_id: "main.ts".into(),
            session_generation: 1,
            base_revision: 0,
            op_id: "rename".into(),
            changes: vec![change(0, 0, "//🌿\n"), change(11, 12, "renamed")],
            selection: EditorSelection::default(),
            origin: TransactionOrigin::User,
            ime_composing: false,
        };
        {
            let mut editor = bridge.lock().unwrap();
            editor
                .apply_binary_transaction_observed(
                    &encode_editor_transaction_ipc(&tx).unwrap(),
                    |_, _, _| {},
                )
                .unwrap();
            assert_eq!(editor.ast.as_ref().unwrap().edits.len(), 2);
        }
        let updated = document_ast(&bridge, "main.ts", 1).unwrap().0;
        assert_eq!(updated.symbols()[0].name, "renamed");
        assert_eq!(updated.symbols()[0].start_point.row, 1);
        assert_eq!(initial.symbols()[0].name, "a");
        assert!(document_ast(&bridge, "main.ts", 2).is_none());
    }

    #[test]
    fn desktop_binary_editor_bridge_rejects_malformed_ipc_without_panicking() {
        let mut bridge = DesktopBinaryEditorBridge::new_in_memory();
        bridge
            .open_document_binary("main.ts", 1, "const safe = true;\n")
            .unwrap();
        let error = bridge.apply_binary_transaction(&[0x43, 0x4c]).unwrap_err();
        assert!(error.to_string().contains("IPC decode failed"));
        assert_eq!(
            bridge
                .document_service()
                .session("main.ts", 1)
                .unwrap()
                .text(),
            "const safe = true;\n"
        );
    }

    #[tokio::test]
    async fn desktop_lazy_boot_restores_cached_session_and_accepts_first_keystroke_under_3s() {
        let dir = tempfile::tempdir().unwrap();
        let cache = host_core::WorkspaceSessionCache {
            schema_version: CONTRACT_SCHEMA_VERSION,
            workspace_root: "/workspace/app".to_string(),
            active_persona: "Develop".to_string(),
            active_activity_panel: "sessions".to_string(),
            active_inspector_tab: "code-diff".to_string(),
            active_chat_id: "chat-1".to_string(),
            active_document_id: "src/app.ts".to_string(),
            active_document_content: "const ready = false;\n".to_string(),
            cursor_utf16_offset: 14,
            scroll_top_px: 0,
            ui_zoom_percent: 100,
            sidebar_visible: true,
        };
        host_core::save_workspace_session_cache(dir.path(), &cache).unwrap();

        let boot_start = std::time::Instant::now();
        let mut bridge = DesktopBinaryEditorBridge::new_in_memory();
        let boot_snap = bridge.lazy_boot_restore(Some(dir.path())).unwrap();
        let bg_handle = bridge.spawn_background_services();

        // First keystroke immediately after window restoration (before background services complete)
        let first_keystroke = EditorTransaction {
            schema_version: CONTRACT_SCHEMA_VERSION,
            document_id: boot_snap.session_cache.active_document_id.clone(),
            session_generation: 1,
            base_revision: 0,
            op_id: "first-keystroke".to_string(),
            changes: vec![TextChange {
                range_utf16: Utf16Span::new(
                    Utf16CodeUnitOffset::new(14),
                    Utf16CodeUnitOffset::new(19),
                ),
                range_utf8: None,
                inserted_text: "true".to_string(),
            }],
            selection: EditorSelection::default(),
            origin: TransactionOrigin::User,
            ime_composing: false,
        };
        let tx_bytes = encode_editor_transaction_ipc(&first_keystroke).unwrap();
        bridge.apply_binary_transaction(&tx_bytes).unwrap();
        let first_keystroke_elapsed = boot_start.elapsed();

        assert!(
            first_keystroke_elapsed.as_millis() <= 3_000,
            "Lazy Boot + first keystroke took {} ms (> 3000 ms)",
            first_keystroke_elapsed.as_millis()
        );
        assert_eq!(
            bridge
                .document_service()
                .session("src/app.ts", 1)
                .unwrap()
                .interactive_revision(),
            1
        );
        assert_eq!(
            bridge
                .document_service()
                .session("src/app.ts", 1)
                .unwrap()
                .text(),
            "const ready = true;\n"
        );

        let bg_status = bg_handle.await.unwrap();
        assert!(bg_status.all_ready());
    }
}
