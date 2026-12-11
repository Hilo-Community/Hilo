//! `JudgePipeline` (`LOT-015`): one verification of one snapshot.
//!
//! 1. An invisible Git checkpoint records the workspace as the user sees it (`LOT-011`).
//! 2. A Copy-on-Write task worktree is made from it; the snapshot under test (the compiled
//!    `ChangeSet` result) is written there, never in the user's workspace.
//! 3. In the native OS sandbox (`LOT-012`, fail closed, no network): the impacted tests first,
//!    for early feedback, then Biome, the TypeScript checker and the whole suite.
//! 4. The result is an `Evidence` bound to the exact content hashes tested, signed by the Host.
//!
//! The commands are the Host's, from the plan: no model output chooses a program or an
//! argument. What they execute (tests importing the agent's code) runs inside the sandbox.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use context_engine::is_test_file_path;
use host_core::{
    crashed_report, is_component_file, parse_probe_report, preview_harness, ropey::Rope,
    snapshot_document, Checkpoint, CheckpointError, CheckpointKind, CheckpointManager,
    DiagnosticEntry, DiagnosticSeverity, DiagnosticSource, Evidence, EvidenceArtifact,
    ExecutedCommandRecord, HiloValidationState, PreviewRuntimeReport, QualityDiagnosticsSummary,
    TaskWorktree, UnsavedBuffer, CONTRACT_SCHEMA_VERSION, PREVIEW_CONFIG, PREVIEW_DIR,
    PREVIEW_REPORT, RENDER_WATCHDOG_MS, TESTED_FILE_ARTIFACT_KIND,
};
use sandbox_runner::{
    ResourceLimits, RunOutput, SandboxError, SandboxRunner, SandboxSpec, Termination,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::compiler::{hash, result_digest, CompiledChangeSet};
use super::diagnostics::{
    parse_biome, parse_compiler_output, parse_tsc, parse_vitest, require_vitest_coverage,
    MAX_ITEMS_PER_RUN,
};
use super::languages::{
    CheckStrength, LanguageCommand, LanguagePlan, MAX_RUNS_PER_CHECK, NODE_EXTENSIONS,
};
use crate::policy::{AuthorityError, HostAuthority, SignedEvidence};

/// A tool: the absolute program, the arguments before the tool's own, and the variables it
/// needs on top of the sandbox's fixed environment (`SDKROOT` for an Xcode compiler).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCommand {
    pub program: PathBuf,
    pub leading_args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

/// Which checks run and with what. Built by the Host from the trusted workspace.
#[derive(Debug, Clone)]
pub struct VerificationPlan {
    /// `vitest`: impacted tests, then the whole suite.
    pub vitest: Option<ToolCommand>,
    /// `biome check` on the changed files.
    pub biome: Option<ToolCommand>,
    /// The TypeScript compiler probe, when the workspace has a `tsconfig.json`.
    pub typescript: Option<ToolCommand>,
    /// Run the whole test suite after everything else passed.
    pub full_suite: bool,
    /// Compilers and syntax checkers of other languages (`languages.rs`).
    pub languages: LanguagePlan,
    /// Toolchain directories the commands may read, never write.
    pub read_only_paths: Vec<PathBuf>,
    pub limits: ResourceLimits,
}

impl Default for VerificationPlan {
    /// Nothing to run: every change stays `🟡`.
    fn default() -> Self {
        Self {
            vitest: None,
            biome: None,
            typescript: None,
            full_suite: false,
            languages: LanguagePlan::default(),
            read_only_paths: Vec::new(),
            limits: ResourceLimits::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StepKind {
    ImpactedTests,
    Lint,
    TypeCheck,
    /// Changed UI components mounted in the sandbox (`LOT-016`).
    Preview,
    FullSuite,
    /// A compiler that type-checks the changed files of another language (`languages.rs`).
    Compile,
    /// A parser of another language: it finds broken code and proves nothing more.
    Syntax,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReport {
    pub kind: StepKind,
    pub record: ExecutedCommandRecord,
    pub passed: bool,
    pub items: Vec<DiagnosticEntry>,
}

/// Reported while a verification runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeProgress {
    /// The first check's provisional result. Only the final evidence can validate the change.
    FirstVerdict {
        state: HiloValidationState,
        elapsed: Duration,
    },
    StepFinished {
        kind: StepKind,
        passed: bool,
    },
}

/// The snapshot to verify: every file that differs from the workspace, with its content.
#[derive(Debug, Clone)]
pub struct Verification<'a> {
    /// The checkpoint task id: `A-Z a-z 0-9 . _ -`, unique per verification.
    pub checkpoint_task: &'a str,
    pub task_id: &'a str,
    /// Workspace-relative path → content under test.
    pub files: &'a BTreeMap<String, String>,
    /// The user's unsaved buffers (workspace-relative path → text): what the checkpoint and the
    /// worktree show for files outside the snapshot.
    pub buffers: &'a BTreeMap<String, String>,
    /// Workspace-relative test files covering the change (Test Impact Analysis, `LOT-007`).
    pub impacted_tests: &'a [String],
}

#[derive(Debug, Clone)]
pub struct JudgeOutcome {
    pub evidence: SignedEvidence,
    pub steps: Vec<StepReport>,
    pub first_verdict_after: Option<Duration>,
    /// Same failure, same signature: what the correction loop compares between attempts.
    pub failure_signature: Option<String>,
    pub before: Checkpoint,
    /// What the changed components rendered, for the review (`LOT-016`).
    pub preview: Option<PreviewSnapshot>,
}

/// The rendered DOM of the previewed components, as a static document the IDE shows in an
/// iframe with no script and an opaque origin, and its accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSnapshot {
    pub document: String,
    pub a11y: String,
}

impl JudgeOutcome {
    #[must_use]
    pub fn verdict(&self) -> HiloValidationState {
        self.evidence.evidence.verdict
    }
}

#[derive(Debug, Error)]
pub enum JudgeError {
    #[error("checkpoint: {0}")]
    Checkpoint(#[from] CheckpointError),
    /// The sandbox could not run a check. Fail closed: no verdict, and nothing ran on the host.
    #[error("sandbox: {0}")]
    Sandbox(#[from] SandboxError),
    #[error("invalid snapshot path {0:?}")]
    InvalidPath(String),
    #[error("evidence signature: {0}")]
    Authority(#[from] AuthorityError),
    #[error("worktree I/O on {path:?}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Starting Vitest and loading React, on top of the render watchdog.
const PREVIEW_STARTUP: Duration = Duration::from_secs(5);

pub struct JudgePipeline {
    checkpoints: Arc<CheckpointManager>,
    runner: Arc<dyn SandboxRunner>,
    authority: Arc<HostAuthority>,
    plan: VerificationPlan,
}

impl JudgePipeline {
    pub fn new(
        checkpoints: Arc<CheckpointManager>,
        runner: Arc<dyn SandboxRunner>,
        authority: Arc<HostAuthority>,
        plan: VerificationPlan,
    ) -> Self {
        Self {
            checkpoints,
            runner,
            authority,
            plan,
        }
    }

    #[must_use]
    pub fn authority(&self) -> &HostAuthority {
        &self.authority
    }

    #[must_use]
    pub fn workspace_root(&self) -> PathBuf {
        self.checkpoints.workspace_root()
    }

    /// Verifies the result of `compiled` (`JudgePipeline::evaluate_changeset` of the spec).
    pub fn evaluate_changeset(
        &self,
        compiled: &CompiledChangeSet,
        attempt: u32,
        buffers: &BTreeMap<String, String>,
        impacted_tests: &[String],
        on_progress: &mut dyn FnMut(JudgeProgress),
    ) -> Result<JudgeOutcome, JudgeError> {
        let files: BTreeMap<String, String> = compiled
            .files
            .iter()
            .map(|file| (file.file_path.clone(), file.result_text.clone()))
            .collect();
        let checkpoint_task = format!("{}.{attempt}", compiled.task_id);
        self.evaluate(
            &Verification {
                checkpoint_task: &checkpoint_task,
                task_id: &compiled.task_id,
                files: &files,
                buffers,
                impacted_tests,
            },
            on_progress,
        )
    }

    pub fn evaluate(
        &self,
        request: &Verification<'_>,
        on_progress: &mut dyn FnMut(JudgeProgress),
    ) -> Result<JudgeOutcome, JudgeError> {
        for path in request
            .files
            .keys()
            .chain(request.buffers.keys())
            .chain(request.impacted_tests)
        {
            if !is_plain_relative(path) {
                return Err(JudgeError::InvalidPath(path.clone()));
            }
        }
        let started = Instant::now();
        let root = self.checkpoints.workspace_root();
        let before_buffers: Vec<(PathBuf, &str)> = request
            .buffers
            .iter()
            .map(|(path, text)| (root.join(path), text.as_str()))
            .collect();
        let before = self.checkpoints.create_checkpoint(
            request.checkpoint_task,
            CheckpointKind::BeforeAgent,
            &unsaved(&before_buffers),
        )?;
        let worktree = self
            .checkpoints
            .provision_worktree_or_copy(request.checkpoint_task)?;
        let result = self.run_checks(request, &worktree, started, on_progress);
        let released = self.checkpoints.release_worktree(request.checkpoint_task);
        let steps = result?;
        released?;

        // The agent's result, recorded for rollback (`LOT-011`): the buffers with the snapshot.
        let mut after = request.buffers.clone();
        after.extend(request.files.iter().map(|(p, t)| (p.clone(), t.clone())));
        let after_buffers: Vec<(PathBuf, &str)> = after
            .iter()
            .map(|(path, text)| (root.join(path), text.as_str()))
            .collect();
        self.checkpoints.create_checkpoint(
            request.checkpoint_task,
            CheckpointKind::AfterAgent,
            &unsaved(&after_buffers),
        )?;

        let first_verdict_after = steps.first_verdict;
        let evidence = self.evidence(request, &before, &steps);
        let failure_signature = failure_signature(&steps.reports);
        Ok(JudgeOutcome {
            evidence: self.authority.sign_evidence(evidence)?,
            steps: steps.reports,
            first_verdict_after,
            failure_signature,
            before,
            preview: steps.preview_snapshot,
        })
    }

    fn run_checks(
        &self,
        request: &Verification<'_>,
        worktree: &TaskWorktree,
        started: Instant,
        on_progress: &mut dyn FnMut(JudgeProgress),
    ) -> Result<Steps, JudgeError> {
        for (path, text) in request.files {
            let target = worktree.workspace.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|source| JudgeError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            std::fs::write(&target, text).map_err(|source| JudgeError::Io {
                path: target.clone(),
                source,
            })?;
        }
        let mut read_only = self.plan.read_only_paths.clone();
        read_only.extend(self.plan.languages.read_only_paths.iter().cloned());
        for store in &worktree.shared_package_stores {
            if let Ok(real) = store.source.canonicalize() {
                read_only.push(real);
            }
        }
        read_only.sort();
        read_only.dedup();
        let context = StepContext {
            runner: self.runner.as_ref(),
            worktree,
            read_only: &read_only,
            limits: self.plan.limits,
            files: request.files,
        };

        let mut steps = Steps::default();
        let mut report = |steps: &mut Steps, report: StepReport| {
            on_progress(JudgeProgress::StepFinished {
                kind: report.kind,
                passed: report.passed,
            });
            if steps.first_verdict.is_none() {
                let elapsed = started.elapsed();
                steps.first_verdict = Some(elapsed);
                on_progress(JudgeProgress::FirstVerdict {
                    state: if report.passed {
                        HiloValidationState::ReviewYellow
                    } else {
                        HiloValidationState::FailedRed
                    },
                    elapsed,
                });
            }
            steps.reports.push(report);
        };

        // A changed test is required even if the workspace's impact index is still loading.
        let mut impacted = request.impacted_tests.to_vec();
        impacted.extend(
            request
                .files
                .keys()
                .filter(|path| is_test_file_path(path) && !request.impacted_tests.contains(path))
                .cloned(),
        );
        if let Some(vitest) = &self.plan.vitest {
            if !impacted.is_empty() {
                let step = context.vitest_step(StepKind::ImpactedTests, vitest, &impacted)?;
                report(&mut steps, step);
            }
        }
        if let Some(biome) = &self.plan.biome {
            let lintable: Vec<&String> = request
                .files
                .keys()
                .filter(|path| is_lintable(path))
                .collect();
            if !lintable.is_empty() {
                let mut args = biome.leading_args.clone();
                args.extend(["check", "--reporter=json", "--colors=off"].map(OsString::from));
                args.extend(lintable.iter().map(|path| OsString::from(path.as_str())));
                let (step, complete) = context.biome_step(biome, args, lintable.len())?;
                if step.passed && complete {
                    steps.linted.extend(lintable.into_iter().cloned());
                }
                report(&mut steps, step);
            }
        }
        if let Some(typescript) = &self.plan.typescript {
            if worktree.workspace.join("tsconfig.json").is_file()
                && request.files.keys().any(|path| is_node_code(path))
            {
                let (step, compiled) = context.typescript_step(typescript)?;
                if step.passed {
                    steps.compiled = compiled;
                }
                report(&mut steps, step);
            }
        }
        for command in &self.plan.languages.commands {
            let files: Vec<&str> = request
                .files
                .keys()
                .map(String::as_str)
                .filter(|path| command.check.covers(path))
                .collect();
            if files.is_empty() {
                continue;
            }
            let runs: Vec<Vec<&str>> = if command.check.per_file() {
                files.iter().map(|file| vec![*file]).collect()
            } else {
                vec![files.clone()]
            };
            for (index, run) in runs.iter().enumerate() {
                if index == MAX_RUNS_PER_CHECK {
                    break;
                }
                // A checker that failed without saying where (it could not start, or crashed)
                // proves nothing either way: its files stay unchecked, never a false `🔴`.
                match context.language_step(command, run, &files)? {
                    Some(step) => {
                        if step.passed && command.check.strength == CheckStrength::Build {
                            steps
                                .covered
                                .extend(run.iter().map(|file| (*file).to_string()));
                        }
                        report(&mut steps, step);
                    }
                    None => steps.notes.push(note(format!(
                        "The {} check could not run ({}): these files were not checked.",
                        command.check.language,
                        command.tool.program.display()
                    ))),
                }
            }
        }
        let components: Vec<String> = request
            .files
            .keys()
            .filter(|path| is_component_file(path))
            .cloned()
            .collect();
        if !components.is_empty() {
            match &self.plan.vitest {
                Some(vitest) if preview_ready(&worktree.workspace) => {
                    let (step, runtime, snapshot) = context.preview_step(vitest, &components)?;
                    steps.preview_report = Some(runtime);
                    steps.preview_snapshot = snapshot;
                    report(&mut steps, step);
                }
                // A UI change nothing could render is never `🟢`.
                _ => steps
                    .notes
                    .push(note("The required component preview could not run.".into())),
            }
        }
        if let Some(vitest) = &self.plan.vitest {
            if self.plan.full_suite && steps.reports.iter().all(|step| step.passed) {
                let step = context.vitest_step(StepKind::FullSuite, vitest, &[])?;
                report(&mut steps, step);
            }
        }
        let tests_required =
            !impacted.is_empty() || request.files.keys().any(|path| is_node_code(path));
        if tests_required
            && !steps
                .reports
                .iter()
                .any(|step| step.kind == StepKind::FullSuite)
        {
            steps
                .notes
                .push(note("The required tests were not run.".into()));
        }
        // The sandbox can write to its worktree. Never sign a green verdict for a
        // different snapshot if a test or a compiler rewrote a reviewed source.
        for (path, text) in request.files {
            if !snapshot_matches(&worktree.workspace, path, text) {
                let mut item = note("The file changed during verification.".into());
                item.file_path.clone_from(path);
                steps.notes.push(item);
            }
        }
        Ok(steps)
    }

    /// A successful check on one file must never cover a different file or a missing tool.
    fn unchecked_files(&self, request: &Verification<'_>, all: &Steps) -> Vec<DiagnosticEntry> {
        let languages = &self.plan.languages;
        request
            .files
            .keys()
            .filter_map(|path| {
                let reason =
                    if is_lintable(path) && !all.linted.contains(path) {
                        "Biome did not confirm checking every changed file.".to_string()
                    } else if is_node_code(path) && !all.compiled.contains(path) {
                        "TypeScript did not confirm type checking and compiling this file. Check the compiler, tsconfig.json and project inclusion.".to_string()
                    } else if all.covered.contains(path) || all.compiled.contains(path) {
                        return None;
                    } else if let Some(unchecked) = languages.unchecked.iter().find(|u| u.covers(path)) {
                        unchecked.reason.clone()
                    } else if let Some(command) =
                        languages.commands.iter().find(|c| c.check.covers(path))
                    {
                        match command.check.strength {
                            CheckStrength::Syntax => format!(
                                "Only the {} syntax was checked: review what this code does.",
                                command.check.language
                            ),
                            CheckStrength::Build => format!(
                                "The {} check did not pass on this file.",
                                command.check.language
                            ),
                        }
                    } else {
                        "No check verified this file.".to_string()
                    };
                let mut item = note(reason);
                item.file_path.clone_from(path);
                Some(item)
            })
            .chain(languages.config_error.clone().map(note))
            .collect()
    }

    fn evidence(&self, request: &Verification<'_>, before: &Checkpoint, all: &Steps) -> Evidence {
        let steps = all.reports.as_slice();
        let file_hashes: Vec<(String, String)> = request
            .files
            .iter()
            .map(|(path, text)| (path.clone(), hash(text)))
            .collect();
        let tested_snapshot_hash = match file_hashes.as_slice() {
            [(_, only)] => only.clone(),
            many => result_digest(many.iter().map(|(p, h)| (p.as_str(), h.as_str()))),
        };
        let mut diagnostics = QualityDiagnosticsSummary::default();
        let unchecked = self.unchecked_files(request, all);
        for item in steps
            .iter()
            .flat_map(|step| &step.items)
            .chain(&all.notes)
            .chain(&unchecked)
        {
            let error = item.severity == DiagnosticSeverity::Error;
            match item.source {
                _ if item.severity == DiagnosticSeverity::Information => {}
                DiagnosticSource::Compiler | DiagnosticSource::Vtsls => {
                    if error {
                        diagnostics.vtsls_error_count += 1;
                    } else {
                        diagnostics.vtsls_warning_count += 1;
                    }
                }
                DiagnosticSource::Biome => {
                    if error {
                        diagnostics.biome_error_count += 1;
                    } else {
                        diagnostics.biome_warning_count += 1;
                    }
                }
                _ => {}
            }
            if diagnostics.items.len() < MAX_ITEMS_PER_RUN * 4 {
                diagnostics.items.push(item.clone());
            }
        }
        let verdict = if steps.is_empty() || request.files.is_empty() {
            // Nothing could check it: a human decides.
            HiloValidationState::ReviewYellow
        } else if steps
            .iter()
            .all(|step| step.passed && step.record.exit_code == 0)
            && diagnostics.vtsls_error_count == 0
            && diagnostics.biome_error_count == 0
        {
            HiloValidationState::ValidatedGreen
        } else {
            HiloValidationState::FailedRed
        };
        // Missing verification leaves the change for review even if the checks that ran passed.
        let verdict = if (!unchecked.is_empty() || !all.notes.is_empty())
            && verdict == HiloValidationState::ValidatedGreen
        {
            HiloValidationState::ReviewYellow
        } else {
            verdict
        };
        let artifacts = file_hashes
            .iter()
            .map(|(path, digest)| EvidenceArtifact {
                name: path.clone(),
                kind: TESTED_FILE_ARTIFACT_KIND.into(),
                digest_blake3: digest.clone(),
                byte_size: request.files[path].len() as u32,
            })
            .collect();
        let evidence_id = blake3::hash(
            format!(
                "{}\0{}\0{}\0{tested_snapshot_hash}",
                request.task_id, request.checkpoint_task, before.commit
            )
            .as_bytes(),
        )
        .to_hex()[..32]
            .to_string();
        Evidence {
            schema_version: CONTRACT_SCHEMA_VERSION,
            evidence_id,
            task_id: request.task_id.to_string(),
            tested_snapshot_hash,
            checkpoint_ref: before.reference.clone(),
            commands: steps.iter().map(|step| step.record.clone()).collect(),
            diagnostics,
            // Empty when no UI component changed: nothing to render.
            preview_report: all.preview_report.clone().unwrap_or(PreviewRuntimeReport {
                inspected_url: String::new(),
                console_error_count: 0,
                uncaught_exception_count: 0,
                failed_network_request_count: 0,
                crashed: false,
                dom_snapshot_hash: None,
            }),
            artifacts,
            verdict,
        }
    }
}

#[derive(Default)]
struct Steps {
    reports: Vec<StepReport>,
    first_verdict: Option<Duration>,
    preview_report: Option<PreviewRuntimeReport>,
    preview_snapshot: Option<PreviewSnapshot>,
    // Separate sets: lint, compilation and other language checks cannot substitute for each other.
    linted: BTreeSet<String>,
    compiled: BTreeSet<String>,
    covered: BTreeSet<String>,
    /// Why some files could not be checked, for the evidence.
    notes: Vec<DiagnosticEntry>,
}

#[derive(Clone, Copy)]
struct StepContext<'a> {
    runner: &'a dyn SandboxRunner,
    worktree: &'a TaskWorktree,
    read_only: &'a [PathBuf],
    limits: ResourceLimits,
    files: &'a BTreeMap<String, String>,
}

impl StepContext<'_> {
    fn run(
        &self,
        tool: &ToolCommand,
        args: Vec<OsString>,
    ) -> Result<(RunOutput, ExecutedCommandRecord), JudgeError> {
        let mut spec = SandboxSpec::new(&self.worktree.path, &tool.program);
        spec.cwd = self.worktree.workspace.clone();
        spec.args = args;
        spec.read_only_paths = self.read_only.to_vec();
        spec.limits = self.limits;
        spec.env = BTreeMap::from([
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("CI".into(), "1".into()),
            ("NO_COLOR".into(), "1".into()),
            ("FORCE_COLOR".into(), "0".into()),
        ]);
        spec.env.extend(tool.env.iter().cloned());
        let started = Instant::now();
        let output = self.runner.run(&spec)?;
        let exit_code = match output.termination {
            sandbox_runner::Termination::Exited {
                code: Some(code), ..
            } => code,
            _ => -1,
        };
        let record = ExecutedCommandRecord {
            command: tool.program.to_string_lossy().into_owned(),
            args: spec
                .args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            exit_code: if output.incomplete && exit_code == 0 {
                -1
            } else {
                exit_code
            },
            duration_ms: started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32,
            impacted_tests_only: false,
        };
        Ok((output, record))
    }

    fn text_of(&self, path: &str) -> Option<Rope> {
        if let Some(text) = self.files.get(path) {
            return Some(Rope::from_str(text));
        }
        if !is_plain_relative(path) {
            return None;
        }
        std::fs::read_to_string(self.worktree.workspace.join(path))
            .ok()
            .map(|text| Rope::from_str(&text))
    }

    fn vitest_step(
        &self,
        kind: StepKind,
        tool: &ToolCommand,
        required: &[String],
    ) -> Result<StepReport, JudgeError> {
        let mut args = vitest_args(tool);
        args.extend(
            required
                .iter()
                .map(|path| OsString::from(format!("./{path}"))),
        );
        let (output, mut record) = self.run(tool, args)?;
        record.impacted_tests_only = kind == StepKind::ImpactedTests;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut items = parse_vitest(&stdout, &self.worktree.workspace);
        if record.exit_code == 0 {
            if let Err(diagnostic) =
                require_vitest_coverage(&stdout, &self.worktree.workspace, required)
            {
                items.push(diagnostic);
            }
        }
        let passed = record.exit_code == 0 && items.is_empty();
        if !passed && items.is_empty() {
            items.push(tool_failure(DiagnosticSource::TestRunner, &output));
        }
        self.clean(&mut items);
        Ok(StepReport {
            kind,
            record,
            passed,
            items,
        })
    }

    fn biome_step(
        &self,
        tool: &ToolCommand,
        args: Vec<OsString>,
        expected: usize,
    ) -> Result<(StepReport, bool), JudgeError> {
        let (output, record) = self.run(tool, args)?;
        let complete = biome_covered(&output.stdout, expected);
        let mut items = parse_biome(&String::from_utf8_lossy(&output.stdout), &|path| {
            self.text_of(path)
        });
        let errors = items
            .iter()
            .any(|item| item.severity == DiagnosticSeverity::Error);
        let passed = record.exit_code == 0 && !errors;
        if !passed && items.is_empty() {
            items.push(tool_failure(DiagnosticSource::Biome, &output));
        }
        self.clean(&mut items);
        Ok((
            StepReport {
                kind: StepKind::Lint,
                record,
                passed,
                items,
            },
            complete,
        ))
    }

    fn typescript_step(
        &self,
        tool: &ToolCommand,
    ) -> Result<(StepReport, BTreeSet<String>), JudgeError> {
        let (output, record) = self.run(tool, tool.leading_args.clone())?;
        let compiled = serde_json::from_slice(&output.stdout).unwrap_or_default();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let mut items = parse_tsc(&text, &|path| self.text_of(path));
        let passed = record.exit_code == 0;
        if !passed && items.is_empty() {
            items.push(tool_failure(DiagnosticSource::Compiler, &output));
        }
        self.clean(&mut items);
        Ok((
            StepReport {
                kind: StepKind::TypeCheck,
                record,
                passed,
                items,
            },
            compiled,
        ))
    }

    /// One run of a language check over `run` (all of `files` when it checks the workspace).
    /// `None` when it failed without a diagnostic on a checked file.
    fn language_step(
        &self,
        command: &LanguageCommand,
        run: &[&str],
        files: &[&str],
    ) -> Result<Option<StepReport>, JudgeError> {
        let check = &command.check;
        let (output, record) = self.run(&command.tool, check.arguments(run))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let named = if check.whole_workspace() { files } else { run };
        let mut items =
            parse_compiler_output(&text, named, check.columns, &check.language, &|path| {
                self.text_of(path)
            });
        let errors = items
            .iter()
            .any(|item| item.severity == DiagnosticSeverity::Error);
        let passed = record.exit_code == 0 && !errors;
        if !passed && !errors {
            return Ok(None);
        }
        self.clean(&mut items);
        Ok(Some(StepReport {
            kind: match check.strength {
                CheckStrength::Build => StepKind::Compile,
                CheckStrength::Syntax => StepKind::Syntax,
            },
            record,
            passed,
            items,
        }))
    }

    /// Messages must not depend on where the worktree was: the same failure in two attempts
    /// has to read (and hash) the same.
    fn clean(&self, items: &mut [DiagnosticEntry]) {
        self.clean_paths(items);
        for item in items {
            item.message = item
                .message
                .lines()
                .filter(|line| !line.trim_start().starts_with("at "))
                .collect::<Vec<_>>()
                .join("\n");
        }
    }

    /// Like `clean`, keeping stack traces (a runtime crash is reported with its stack).
    fn clean_paths(&self, items: &mut [DiagnosticEntry]) {
        let roots = [
            self.worktree.workspace.to_string_lossy().into_owned(),
            self.worktree
                .workspace
                .canonicalize()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ];
        for item in items {
            for root in roots.iter().filter(|root| !root.is_empty()) {
                item.message = item.message.replace(root.as_str(), ".");
                item.file_path = item.file_path.replace(root.as_str(), ".");
            }
        }
    }

    /// Mounts `components` with the workspace's React in `happy-dom`, in the sandbox, behind
    /// the render watchdog (`LOT-016`).
    fn preview_step(
        &self,
        tool: &ToolCommand,
        components: &[String],
    ) -> Result<(StepReport, PreviewRuntimeReport, Option<PreviewSnapshot>), JudgeError> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|error| JudgeError::Io {
            path: PathBuf::from(PREVIEW_DIR),
            source: std::io::Error::other(error.to_string()),
        })?;
        let nonce: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
        let dir = self.worktree.workspace.join(PREVIEW_DIR);
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| JudgeError::Io { path, source }
        };
        std::fs::create_dir_all(&dir).map_err(io(&dir))?;
        for (path, content) in preview_harness(components, &nonce) {
            let target = self.worktree.workspace.join(path);
            std::fs::write(&target, content).map_err(io(&target))?;
        }
        let mut args = tool.leading_args.clone();
        args.extend(["run", "--config", PREVIEW_CONFIG, "--reporter=json"].map(OsString::from));
        let context = StepContext {
            limits: ResourceLimits {
                wall_timeout: Duration::from_millis(RENDER_WATCHDOG_MS) + PREVIEW_STARTUP,
                ..self.limits
            },
            ..*self
        };
        let (output, record) = context.run(tool, args)?;
        let report = std::fs::read(self.worktree.workspace.join(PREVIEW_REPORT));
        // The harness and its report never reach the rest of the checks.
        let _ = std::fs::remove_dir_all(&dir);
        let parsed = match report {
            Ok(bytes) => parse_probe_report(&bytes, &nonce).map_err(|error| error.to_string()),
            Err(_) if output.termination == Termination::WallTimeout => Err(format!(
                "The component did not finish rendering within the {} s watchdog.",
                RENDER_WATCHDOG_MS / 1000
            )),
            Err(_) => Err(format!(
                "The preview produced no report.\n{}",
                tool_failure(DiagnosticSource::PreviewRuntime, &output).message
            )),
        };
        let (passed, runtime, mut items, snapshot) = match parsed {
            Ok(probe) => (
                record.exit_code == 0 && probe.passed(),
                probe.runtime_report(),
                probe.diagnostics(),
                Some(PreviewSnapshot {
                    document: snapshot_document(&probe.html),
                    a11y: probe.a11y.clone(),
                }),
            ),
            Err(reason) => {
                let (runtime, item) = crashed_report(components, &reason);
                (false, runtime, vec![item], None)
            }
        };
        self.clean_paths(&mut items);
        Ok((
            StepReport {
                kind: StepKind::Preview,
                record,
                passed,
                items,
            },
            runtime,
            snapshot,
        ))
    }
}

/// What a preview needs from the workspace: React, its DOM renderer and `happy-dom`.
fn preview_ready(workspace: &Path) -> bool {
    ["react", "react-dom", "happy-dom"].iter().all(|package| {
        workspace
            .join("node_modules")
            .join(package)
            .join("package.json")
            .is_file()
    })
}

fn vitest_args(tool: &ToolCommand) -> Vec<OsString> {
    let mut args = tool.leading_args.clone();
    // Worker threads, not forks: the sandbox forbids signalling other processes, so a forks
    // pool cannot stop its workers and waits for its own timeout.
    args.extend(
        [
            "run",
            "--pool=threads",
            // Bundling a project config writes .vite-temp under read-only node_modules.
            "--configLoader=runner",
            "--reporter=json",
            "--passWithNoTests",
        ]
        .map(OsString::from),
    );
    args
}

fn tool_failure(source: DiagnosticSource, output: &RunOutput) -> DiagnosticEntry {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: String = stderr
        .lines()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    DiagnosticEntry {
        file_path: String::new(),
        span_utf16: Default::default(),
        line_col: Default::default(),
        source,
        severity: DiagnosticSeverity::Error,
        code: format!("{:?}", output.termination),
        message: tail,
    }
}

fn unsaved<'a>(buffers: &'a [(PathBuf, &'a str)]) -> Vec<UnsavedBuffer<'a>> {
    buffers
        .iter()
        .map(|(path, text)| UnsavedBuffer { path, text })
        .collect()
}

/// A path the snapshot may name: relative, no `..`, no root or prefix.
pub(crate) fn is_plain_relative(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn snapshot_matches(workspace: &Path, path: &str, text: &str) -> bool {
    let Ok(root) = workspace.canonicalize() else {
        return false;
    };
    let file = root.join(path);
    // A check may have replaced a source with a link, a device or a very large file.
    file.canonicalize().is_ok_and(|resolved| resolved == file)
        && file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == text.len() as u64)
        && std::fs::read(file).is_ok_and(|bytes| bytes == text.as_bytes())
}

fn is_lintable(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".json", ".jsonc", ".css",
    ]
    .iter()
    .any(|extension| lower.ends_with(extension))
}

fn biome_covered(stdout: &[u8], expected: usize) -> bool {
    let Ok(report) = serde_json::from_slice::<serde_json::Value>(stdout) else {
        return false;
    };
    let summary = &report["summary"];
    report["command"] == "check"
        && report["diagnostics"].is_array()
        && summary["errors"] == 0
        && summary["skipped"] == 0
        && summary["unchanged"].as_u64() == Some(expected as u64)
}

fn is_node_code(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    NODE_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// The code of a note saying why something was not checked (the review shows these notes;
/// `UNCHECKED_CODE` in `apps/web-ui/src/judge/review-panel.ts`).
pub const UNCHECKED_NOTE_CODE: &str = "unchecked";

/// An informational note of the evidence: what was not checked, and why.
fn note(message: String) -> DiagnosticEntry {
    DiagnosticEntry {
        file_path: String::new(),
        span_utf16: Default::default(),
        line_col: Default::default(),
        source: DiagnosticSource::Compiler,
        severity: DiagnosticSeverity::Information,
        code: UNCHECKED_NOTE_CODE.into(),
        message,
    }
}

/// What failed, independent of timing and location: failing steps and their diagnostics.
fn failure_signature(steps: &[StepReport]) -> Option<String> {
    let mut parts: Vec<String> = steps
        .iter()
        .filter(|step| !step.passed)
        .flat_map(|step| {
            let kind = format!("{:?}", step.kind);
            let mut lines = vec![kind.clone()];
            lines.extend(step.items.iter().map(|item| {
                format!(
                    "{kind}\0{:?}\0{}\0{}\0{}",
                    item.source, item.file_path, item.code, item.message
                )
            }));
            lines
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts.sort();
    Some(
        blake3::hash(parts.join("\n").as_bytes())
            .to_hex()
            .to_string(),
    )
}

#[cfg(test)]
mod coverage_tests {
    use super::biome_covered;

    #[test]
    fn biome_requires_an_explicit_complete_report() {
        let report = br#"{"command":"check","diagnostics":[],"summary":{"errors":0,"skipped":0,"unchanged":1}}"#;
        assert!(biome_covered(report, 1));
        assert!(!biome_covered(report, 2));
        assert!(!biome_covered(b"", 1));
        assert!(!biome_covered(br#"{"command":"check","diagnostics":[],"summary":{"errors":0,"skipped":1,"unchanged":1}}"#, 1));
    }
}
