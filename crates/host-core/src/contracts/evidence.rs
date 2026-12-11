//! Contract #8: `Evidence` (diagnostics, previews, executed commands).

use super::*;

// ============================================================================
// 10. Contract #8 — Evidence
// ============================================================================

/// Record of a command executed inside the isolated sandbox during verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ExecutedCommandRecord {
    pub command: String,
    pub args: Vec<String>,
    pub exit_code: i32,
    pub duration_ms: u32,
    pub impacted_tests_only: bool,
}

/// Severity of a diagnostic reported by `vtsls`, Biome, or runtime checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Information,
}

/// Tool or subsystem that emitted a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub enum DiagnosticSource {
    Vtsls,
    Biome,
    Compiler,
    TestRunner,
    PreviewRuntime,
}

/// Structured diagnostic entry anchored on explicit UTF-16 spans for CodeMirror 6 projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DiagnosticEntry {
    pub file_path: String,
    pub span_utf16: Utf16Span,
    pub line_col: LineCol,
    pub source: DiagnosticSource,
    pub severity: DiagnosticSeverity,
    pub code: String,
    pub message: String,
}

/// All diagnostics one tool reports for one document, computed for one exact revision.
///
/// Spans are UTF-16 offsets into the text of `base_revision`. A consumer holding a newer
/// revision must not apply them as they are: it either maps them through the edits made since
/// `base_revision` or, when an edit touched the range, discards them (`LOT-010`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentDiagnostics {
    pub schema_version: u16,
    pub document_id: String,
    pub session_generation: u32,
    pub base_revision: u32,
    pub content_blake3_hash: String,
    pub source: DiagnosticSource,
    pub items: Vec<DiagnosticEntry>,
}

/// Aggregated `vtsls` and Biome diagnostics for an `Evidence` bundle.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct QualityDiagnosticsSummary {
    pub vtsls_error_count: u32,
    pub vtsls_warning_count: u32,
    pub biome_error_count: u32,
    pub biome_warning_count: u32,
    pub items: Vec<DiagnosticEntry>,
}

/// Runtime report captured by the isolated `Preview Service` (Browser Loop).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PreviewRuntimeReport {
    pub inspected_url: String,
    pub console_error_count: u32,
    pub uncaught_exception_count: u32,
    pub failed_network_request_count: u32,
    pub crashed: bool,
    pub dom_snapshot_hash: Option<String>,
}

/// Verifiable artifact produced during sandbox validation (coverage, logs, screenshots, trace).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EvidenceArtifact {
    pub name: String,
    pub kind: String,
    pub digest_blake3: String,
    pub byte_size: u32,
}

/// Contract #8: Cryptographically bound verification proof determining the Hilo state (`🟢/🟡/🔴`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Evidence {
    pub schema_version: u16,
    pub evidence_id: String,
    pub task_id: String,
    pub tested_snapshot_hash: String,
    pub checkpoint_ref: String,
    pub commands: Vec<ExecutedCommandRecord>,
    pub diagnostics: QualityDiagnosticsSummary,
    pub preview_report: PreviewRuntimeReport,
    pub artifacts: Vec<EvidenceArtifact>,
    pub verdict: HiloValidationState,
}

/// `EvidenceArtifact::kind` of a file the Judge tested: `name` is its workspace-relative path
/// and `digest_blake3` the BLAKE3 of the exact content tested (`LOT-015`).
pub const TESTED_FILE_ARTIFACT_KIND: &str = "tested-file";

impl Evidence {
    /// Enforces Invariant #4: `ValidatedGreen` (`🟢 ✓ Validated`) requires a matching
    /// `content_blake3_hash`, all executed commands succeeding (`exit_code == 0`),
    /// 0 `vtsls`/Biome errors, and 0 `Preview Service` crashes or `console.error`.
    #[must_use]
    pub fn satisfies_validated_green(&self, current_content_blake3_hash: &str) -> bool {
        !current_content_blake3_hash.is_empty()
            && self.tested_snapshot_hash == current_content_blake3_hash
            && self.all_checks_passed()
    }

    /// Invariant #4 for one file of a multi-file snapshot: the content tested for `path` must
    /// be exactly `current_content_blake3_hash`.
    #[must_use]
    pub fn satisfies_validated_green_for_file(
        &self,
        path: &str,
        current_content_blake3_hash: &str,
    ) -> bool {
        !current_content_blake3_hash.is_empty()
            && self.tested_file_hash(path) == Some(current_content_blake3_hash)
            && self.all_checks_passed()
    }

    /// The content hash tested for `path`, if the Judge tested that file.
    #[must_use]
    pub fn tested_file_hash(&self, path: &str) -> Option<&str> {
        self.artifacts
            .iter()
            .find(|artifact| artifact.kind == TESTED_FILE_ARTIFACT_KIND && artifact.name == path)
            .map(|artifact| artifact.digest_blake3.as_str())
    }

    fn all_checks_passed(&self) -> bool {
        !self.commands.is_empty()
            && self.commands.iter().all(|cmd| cmd.exit_code == 0)
            && self.diagnostics.vtsls_error_count == 0
            && self.diagnostics.biome_error_count == 0
            && self
                .diagnostics
                .items
                .iter()
                .all(|item| item.severity != DiagnosticSeverity::Error && item.code != "unchecked")
            && !self.preview_report.crashed
            && self.preview_report.console_error_count == 0
            && self.preview_report.uncaught_exception_count == 0
            && self.verdict == HiloValidationState::ValidatedGreen
    }
}
