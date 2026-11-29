//! Checks of other languages than TypeScript, with real processes: a real Git repository, the
//! native OS sandbox, and the compilers installed on this machine. A language whose compiler
//! is missing here is skipped with a message (its plan entry then says what to install).
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use host_core::{
    CheckpointManager, DiagnosticSeverity, HiloValidationState, LineCol, WorkspaceTrustGate,
};
use judge_orchestrator::judge::*;
use judge_orchestrator::policy::HostAuthority;
use sandbox_runner::{native_sandbox, MemoryAuditSink, ResourceLimits};

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git must be installed");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

struct Fixture {
    _dirs: [tempfile::TempDir; 3],
    pipeline: JudgePipeline,
    plan: LanguagePlan,
}

/// An untrusted workspace: the built-in checks read code and run nothing of it.
fn fixture() -> Fixture {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    std::fs::write(root.join("README.md"), "C++ exercises\n").unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "fixture"]);
    let worktrees = tempfile::tempdir().unwrap();
    let trust = tempfile::tempdir().unwrap();
    let gate = WorkspaceTrustGate::open(trust.path().join("trust.json"), root).unwrap();
    let plan = language_plan(&gate);
    let checkpoints = CheckpointManager::open(root)
        .unwrap()
        .with_worktrees_dir(worktrees.path())
        .unwrap();
    let runner = native_sandbox(Arc::new(MemoryAuditSink::default()))
        .expect("the native OS sandbox is required (fail closed)");
    let pipeline = JudgePipeline::new(
        Arc::new(checkpoints),
        Arc::from(runner),
        Arc::new(HostAuthority::new().unwrap()),
        VerificationPlan {
            languages: plan.clone(),
            limits: ResourceLimits {
                wall_timeout: Duration::from_secs(60),
                ..ResourceLimits::default()
            },
            ..VerificationPlan::default()
        },
    );
    Fixture {
        _dirs: [workspace, worktrees, trust],
        pipeline,
        plan,
    }
}

impl Fixture {
    fn checks(&self, path: &str) -> bool {
        let found = self.plan.commands.iter().any(|c| c.check.covers(path));
        if !found {
            let reason = self.plan.unchecked.iter().find(|u| u.covers(path));
            eprintln!("skipped {path}: {:?}", reason.map(|u| &u.reason));
        }
        found
    }

    fn verify(&self, task: &str, files: &[(&str, &str)]) -> JudgeOutcome {
        let files: BTreeMap<String, String> = files
            .iter()
            .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
            .collect();
        self.pipeline
            .evaluate(
                &Verification {
                    checkpoint_task: task,
                    task_id: task,
                    files: &files,
                    buffers: &BTreeMap::new(),
                    impacted_tests: &[],
                },
                &mut |_| {},
            )
            .expect("the verification runs in the sandbox")
    }
}

const PASCAL: &str = "#include <iostream>\n#include <vector>\nusing namespace std;\n\nint main() {\n    vector<long long> ligne(1, 1);\n    for (int i = 1; i < 5; i++) {\n        ligne.push_back(1);\n        for (int j = i - 1; j > 0; j--) ligne[j] += ligne[j - 1];\n    }\n    for (long long v : ligne) cout << v << ' ';\n    cout << endl;\n    return 0;\n}\n";

#[test]
fn a_cpp_file_compiles_green_or_fails_red_on_its_line() {
    let fixture = fixture();
    if !fixture.checks("02.2.cpp") {
        return;
    }
    let good = fixture.verify("cpp-good", &[("02.2.cpp", PASCAL)]);
    assert_eq!(
        good.verdict(),
        HiloValidationState::ValidatedGreen,
        "{:#?}",
        good.steps
    );
    assert_eq!(good.steps[0].kind, StepKind::Compile);

    let broken = PASCAL.replace("ligne.push_back(1);", "ligne.push_back(1)");
    let bad = fixture.verify("cpp-bad", &[("02.2.cpp", &broken)]);
    assert_eq!(bad.verdict(), HiloValidationState::FailedRed);
    let error = bad.steps[0]
        .items
        .iter()
        .find(|item| item.severity == DiagnosticSeverity::Error)
        .expect("the compiler error, on its line");
    assert_eq!(error.file_path, "02.2.cpp");
    // The missing `;` is reported at the end of line 8 (or the start of line 9).
    assert!(matches!(error.line_col.line, 7 | 8), "{error:?}");
    assert!(error.message.contains("';'"), "{error:?}");
    assert!(agent_feedback(&bad, 1, 2).contains("Compiler: FAILED"));
}

#[test]
fn syntax_checks_find_errors_but_never_make_a_change_green() {
    let fixture = fixture();
    if !fixture.checks("tool.py") {
        return;
    }
    let ok = fixture.verify("py-ok", &[("tool.py", "def f(x):\n    return x + 1\n")]);
    assert_eq!(ok.verdict(), HiloValidationState::ReviewYellow);
    assert_eq!(
        ok.steps.len(),
        1,
        "{:#?}",
        ok.evidence.evidence.diagnostics.items
    );
    assert!(ok.steps[0].kind == StepKind::Syntax && ok.steps[0].passed);
    let notes = &ok.evidence.evidence.diagnostics.items;
    assert!(notes
        .iter()
        .any(|n| n.file_path == "tool.py" && n.message.contains("Only the Python syntax")));

    let bad = fixture.verify("py-bad", &[("tool.py", "def f(x):\n    return (x + 1\n")]);
    assert_eq!(
        bad.verdict(),
        HiloValidationState::FailedRed,
        "{:#?}",
        bad.evidence.evidence.diagnostics.items
    );
    let error = &bad.steps[0].items[0];
    assert_eq!(error.file_path, "tool.py");
    assert_eq!(error.line_col.line, LineCol::new(1, 0).line);
}

#[test]
fn a_language_nothing_checks_keeps_the_whole_change_yellow() {
    let fixture = fixture();
    if !fixture.checks("main.cpp") {
        return;
    }
    let outcome = fixture.verify(
        "mixed",
        &[("main.cpp", PASCAL), ("src/lib.rs", "pub fn f() {}\n")],
    );
    assert!(!outcome.steps.is_empty() && outcome.steps.iter().all(|step| step.passed));
    assert_eq!(outcome.verdict(), HiloValidationState::ReviewYellow);
    assert!(outcome
        .evidence
        .evidence
        .diagnostics
        .items
        .iter()
        .any(|n| n.file_path == "src/lib.rs" && n.message.contains("Rust")));
}

/// Every syntax checker installed here finds a broken file, on its line.
#[test]
fn each_installed_checker_reports_broken_code_on_its_line() {
    let fixture = fixture();
    let samples = [
        ("run.sh", "if true; then\n  echo hi\n"),
        ("run.zsh", "if true; then\n  echo hi\n"),
        ("task.rb", "def f\n  puts 1\n"),
        ("main.go", "package main\n\nfunc main() {\n\tx := \n}\n"),
        ("App/main.swift", "let x = (1,\nprint(x)\n"),
        ("lib/x.lua", "local x =\n"),
        ("web/a.php", "<?php\nfunction f() {\n"),
        ("lib.c", "int f(void) {\n  return 1\n}\n"),
    ];
    let mut checked = 0;
    for (path, text) in samples {
        if !fixture.checks(path) {
            continue;
        }
        checked += 1;
        let task = format!("broken-{checked}");
        let outcome = fixture.verify(&task, &[(path, text)]);
        assert_eq!(
            outcome.verdict(),
            HiloValidationState::FailedRed,
            "{path}: {:#?}",
            outcome.evidence.evidence.diagnostics.items
        );
        let error = outcome
            .steps
            .iter()
            .flat_map(|step| &step.items)
            .find(|item| item.severity == DiagnosticSeverity::Error)
            .unwrap();
        assert_eq!(error.file_path, path, "{error:?}");
        eprintln!(
            "{path}: line {} — {}",
            error.line_col.line + 1,
            error.message
        );
    }
    eprintln!("{checked} languages checked");
}
