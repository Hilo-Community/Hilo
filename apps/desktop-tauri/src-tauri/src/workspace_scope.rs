//! Everything that belongs to the shown workspace, swapped as one piece when another one opens.
//!
//! Root, trust gate, language servers, debug session and context index used to be five separate
//! fields of the app state, each behind its own lock. Read one after the other, they could come
//! from two different workspaces in the middle of a switch (a gate of the new one with the
//! language servers of the old one, a debugger launched for the old root and installed after the
//! switch). A command now takes one [`WorkspaceScope`] and reads all of them from it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use context_engine::SqliteWalContextEngine;
use host_core::{
    DebugSession, DiagnosticsSink, LanguageServices, RetiredServers, WorkspaceTrustGate,
};

pub(crate) struct WorkspaceScope {
    /// Canonical root of the open folder; `None` before any folder is opened.
    root: Option<PathBuf>,
    /// `None` (no workspace, or a root whose decision cannot be recorded) means untrusted:
    /// nothing may be launched. The gate's trust state changes in place (grant, revoke); the
    /// gate itself never changes within a scope.
    gate: Option<WorkspaceTrustGate>,
    /// They exist only for a workspace with a gate and run only once it is trusted.
    language_services: Option<Arc<LanguageServices>>,
    /// The program being debugged, if any (one at a time).
    debug_session: Mutex<Option<Arc<DebugSession>>>,
    /// The workspace index. Built in the background, installed only through
    /// [`Self::install_context_engine`].
    context_engine: Mutex<Option<SqliteWalContextEngine>>,
    /// Set by [`Self::retire`] once another workspace is shown: nothing more is installed here.
    retired: AtomicBool,
}

/// What a retired scope still had running, to be ended off the caller's path.
pub(crate) struct RetiredWorkspace {
    debug_session: Option<Arc<DebugSession>>,
    servers: Option<RetiredServers>,
}

impl RetiredWorkspace {
    pub(crate) fn is_empty(&self) -> bool {
        self.debug_session.is_none() && self.servers.is_none()
    }

    /// Stops the debuggee and shuts the language servers down; waits for each of them.
    pub(crate) fn end(self) {
        if let Some(session) = self.debug_session {
            session.stop();
        }
        if let Some(servers) = self.servers {
            servers.shutdown();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WorkspaceScope {
    /// The scope before any folder is opened.
    pub(crate) fn empty() -> Self {
        Self {
            root: None,
            gate: None,
            language_services: None,
            debug_session: Mutex::new(None),
            context_engine: Mutex::new(None),
            retired: AtomicBool::new(false),
        }
    }

    /// The scope of the folder at the canonical `root`, with its own (idle) language servers
    /// when it has a gate.
    pub(crate) fn open(
        root: PathBuf,
        gate: Option<WorkspaceTrustGate>,
        sink: &DiagnosticsSink,
    ) -> Self {
        let language_services = gate
            .as_ref()
            .map(|gate| Arc::new(LanguageServices::new(gate.clone(), sink.clone())));
        Self {
            root: Some(root),
            gate,
            language_services,
            ..Self::empty()
        }
    }

    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(crate) fn gate(&self) -> Option<&WorkspaceTrustGate> {
        self.gate.as_ref()
    }

    pub(crate) fn language_services(&self) -> Option<&Arc<LanguageServices>> {
        self.language_services.as_ref()
    }

    pub(crate) fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }

    /// The workspace index, if built. Lock order: the document bridge first, then this.
    pub(crate) fn context_engine(&self) -> MutexGuard<'_, Option<SqliteWalContextEngine>> {
        lock(&self.context_engine)
    }

    /// Installs a freshly built index, unless one is already there or another workspace is
    /// shown by now (then `built` is dropped). Returns whether this scope has an index.
    pub(crate) fn install_context_engine(&self, built: Option<SqliteWalContextEngine>) -> bool {
        let mut engine = lock(&self.context_engine);
        if self.is_retired() {
            return false;
        }
        if engine.is_none() {
            *engine = built;
        }
        engine.is_some()
    }

    pub(crate) fn debug_session(&self) -> Option<Arc<DebugSession>> {
        lock(&self.debug_session).clone()
    }

    /// Takes the running debug session out; the caller stops it.
    pub(crate) fn take_debug_session(&self) -> Option<Arc<DebugSession>> {
        lock(&self.debug_session).take()
    }

    /// Keeps `session` as the program being debugged. If this workspace was replaced while the
    /// debugger started, the session is stopped instead and an error says so.
    ///
    /// # Errors
    /// Another workspace is shown by now.
    pub(crate) fn install_debug_session(&self, session: DebugSession) -> Result<(), String> {
        let mut slot = lock(&self.debug_session);
        if self.is_retired() {
            drop(slot);
            session.stop();
            return Err("Another workspace was opened while the debugger started".into());
        }
        let previous = slot.replace(Arc::new(session));
        drop(slot);
        if let Some(previous) = previous {
            previous.stop();
        }
        Ok(())
    }

    /// Ends this scope for good: nothing more is installed in it, its index is dropped, and
    /// what it still runs is returned to be ended off the caller's path.
    pub(crate) fn retire(&self) -> RetiredWorkspace {
        // The flag is set under each slot's lock before that slot is emptied, so an install
        // either lands before (and is taken here) or sees the flag.
        {
            let mut engine = lock(&self.context_engine);
            self.retired.store(true, Ordering::Release);
            *engine = None;
        }
        let debug_session = self.take_debug_session();
        let servers = self
            .language_services
            .as_ref()
            .map(|services| services.retire())
            .filter(|servers| !servers.is_empty());
        RetiredWorkspace {
            debug_session,
            servers,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retired_scope_installs_no_index() {
        let data = tempfile::tempdir().unwrap();
        let scope = WorkspaceScope::empty();
        let engine = || {
            crate::bridge::DesktopBinaryEditorBridge::open_context_engine(
                &data.path().join("context.sqlite3"),
                "workspace",
            )
            .ok()
        };
        assert!(scope.install_context_engine(engine()));
        assert!(scope.retire().is_empty());
        assert!(scope.context_engine().is_none());
        assert!(!scope.install_context_engine(engine()));
        assert!(scope.context_engine().is_none());
    }
}
