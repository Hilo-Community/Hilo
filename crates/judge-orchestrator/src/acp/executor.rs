use super::protocol::{
    AcpEvent, ProposedEdit, MAX_FILE_BYTES, MAX_SESSION_ITEMS, MAX_TERMINAL_OUTPUT_BYTES,
};
use super::toolchain::{ResolvedCommand, ToolchainResolver};
use crate::{
    broker::{ExecutionError, ExecutionReport, ToolExecutor},
    budget::BudgetUsage,
    IntentOutcome,
};
use host_core::{TaskSpec, ToolArgValue, ToolCall};
use sandbox_runner::{
    ChildOutput, PathGuard, ResourceLimits, SandboxRunner, SandboxSpec, SandboxedChild,
};
use std::{
    collections::BTreeMap,
    io::Read,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const DRAIN_GRACE: Duration = Duration::from_secs(2);
pub(crate) const RESOLVED_COMMAND_PRECONDITION_PREFIX: &str = "resolved-command:";

/// A trusted Host adapter. Open documents MUST come from host-core's Rope, including unsaved text.
pub trait WorkspaceText: Send + Sync {
    fn text(&self, relative_path: &str) -> Result<String, String>;
    fn query_local_mcp(&self, _request: &str) -> Result<String, String> {
        Err("No brokered local MCP adapter is configured".into())
    }
}

pub(crate) type Children = Arc<Mutex<Vec<Arc<Mutex<SandboxedChild>>>>>;
pub type EventSink = Arc<dyn Fn(AcpEvent) + Send + Sync>;

/// This executor's write schema stores proposals only. It has no document/disk write API.
pub struct AgentToolExecutor {
    root: PathBuf,
    reader: Arc<dyn WorkspaceText>,
    runner: Arc<dyn SandboxRunner>,
    limits: ResourceLimits,
    /// Dependency folders the snapshot links to, readable (never writable) by its commands.
    read_only_paths: Vec<PathBuf>,
    toolchain: Arc<ToolchainResolver>,
    resolved_commands: Mutex<BTreeMap<String, ResolvedCommand>>,
    /// The agent process itself, killed only when the session stops.
    pub(crate) agent: Mutex<Option<Arc<Mutex<SandboxedChild>>>>,
    /// Running terminal commands, killed when the turn is cancelled too.
    pub(crate) children: Children,
    pub(crate) cancelled: Arc<AtomicBool>,
    proposals: Mutex<BTreeMap<String, ProposedEdit>>,
    sink: EventSink,
}

impl AgentToolExecutor {
    pub fn new(
        root: PathBuf,
        reader: Arc<dyn WorkspaceText>,
        runner: Arc<dyn SandboxRunner>,
        limits: ResourceLimits,
        read_only_paths: Vec<PathBuf>,
        toolchain: Arc<ToolchainResolver>,
        sink: EventSink,
    ) -> Self {
        Self {
            root,
            reader,
            runner,
            limits,
            read_only_paths,
            toolchain,
            resolved_commands: Mutex::new(BTreeMap::new()),
            agent: Mutex::new(None),
            children: Arc::new(Mutex::new(Vec::new())),
            cancelled: Arc::new(AtomicBool::new(false)),
            proposals: Mutex::new(BTreeMap::new()),
            sink,
        }
    }

    pub(crate) fn register_resolved(&self, idempotency_key: String, resolved: ResolvedCommand) {
        self.resolved_commands
            .lock()
            .expect("resolved lock")
            .insert(idempotency_key, resolved);
    }

    pub(crate) fn clear_resolved(&self, idempotency_key: &str) {
        self.resolved_commands
            .lock()
            .expect("resolved lock")
            .remove(idempotency_key);
    }

    pub fn proposed_edits(&self) -> Vec<ProposedEdit> {
        self.proposals
            .lock()
            .expect("proposal lock")
            .values()
            .cloned()
            .collect()
    }

    /// Ends the session: no new command starts, and every process, the agent included, is killed.
    pub(crate) fn stop(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.kill_commands();
        if let Some(agent) = self.agent.lock().expect("agent lock").as_ref() {
            agent.lock().expect("child lock").kill();
        }
    }

    /// Ends the running commands only (a cancelled turn); the agent stays to answer the cancel.
    pub(crate) fn kill_commands(&self) {
        for child in self.children.lock().expect("children lock").iter() {
            child.lock().expect("child lock").kill();
        }
    }

    pub(crate) fn process_ids(&self) -> Vec<u32> {
        let agent = self.agent.lock().expect("agent lock").clone();
        let children = self.children.lock().expect("children lock").clone();
        agent
            .iter()
            .chain(&children)
            .map(|child| child.lock().expect("child lock").id())
            .collect()
    }

    fn text_arg<'a>(&self, call: &'a ToolCall, key: &str) -> Result<&'a str, ExecutionError> {
        match call.validated_args.get(key) {
            Some(ToolArgValue::Text(text)) => Ok(text),
            _ => Err(ExecutionError::NotStarted("missing text argument".into())),
        }
    }

    fn base(&self, spec: &TaskSpec, call: &ToolCall) -> Result<(String, String), ExecutionError> {
        let path = self.text_arg(call, "path")?;
        let resolved = PathGuard::verify_within_worktree(&self.root, &self.root.join(path))
            .map_err(|e| ExecutionError::NotStarted(e.to_string()))?;
        let relative = resolved
            .strip_prefix(&self.root)
            .map_err(|e| ExecutionError::NotStarted(e.to_string()))?
            .to_string_lossy()
            .replace('\\', "/");
        if !crate::policy::paths::permitted(
            &relative,
            &spec.policy.allowed_paths,
            &spec.policy.forbidden_paths,
        ) {
            return Err(ExecutionError::NotStarted(
                "resolved path is forbidden by policy".into(),
            ));
        }
        if call.tool_name == "propose_edit" && !resolved.is_file() {
            return Err(ExecutionError::NotStarted(
                "Edit proposals require an existing file in the project snapshot".into(),
            ));
        }
        let text = self.reader.text(path).map_err(ExecutionError::NotStarted)?;
        if text.len() > MAX_FILE_BYTES {
            return Err(ExecutionError::NotStarted("file size limit".into()));
        }
        Ok((path.to_string(), text))
    }

    fn command_spec(&self, call: &ToolCall) -> Result<SandboxSpec, ExecutionError> {
        let resolved = self
            .resolved_commands
            .lock()
            .expect("resolved lock")
            .get(&call.idempotency_key)
            .cloned()
            .ok_or_else(|| {
                ExecutionError::NotStarted("missing resolved toolchain binding".into())
            })?;
        if self.text_arg(call, "program")? != resolved.canonical_program.to_string_lossy().as_ref()
        {
            return Err(ExecutionError::NotStarted(
                "program does not match resolved toolchain entry".into(),
            ));
        }
        match call.validated_args.get("args") {
            Some(ToolArgValue::StringList(args)) if args == &resolved.args => {}
            _ => {
                return Err(ExecutionError::NotStarted(
                    "args do not match resolved toolchain entry".into(),
                ))
            }
        }
        let expected_digest = resolved
            .binding_digest()
            .map_err(|e| ExecutionError::NotStarted(e.to_string()))?;
        let expected_precondition =
            format!("{RESOLVED_COMMAND_PRECONDITION_PREFIX}{expected_digest}");
        if !call
            .preconditions
            .iter()
            .any(|p| p.description == expected_precondition)
        {
            return Err(ExecutionError::NotStarted(
                "approval precondition does not bind ResolvedCommand".into(),
            ));
        }
        self.toolchain
            .verify_resolved(&resolved)
            .map_err(|e| ExecutionError::NotStarted(e.to_string()))?;

        let mut spec = SandboxSpec::new(&self.root, &resolved.canonical_program);
        let cwd_rel = self.text_arg(call, "cwd")?;
        spec.cwd = PathGuard::verify_within_worktree(&self.root, &self.root.join(cwd_rel))
            .map_err(|e| ExecutionError::NotStarted(e.to_string()))?;
        spec.args = resolved.args.iter().map(Into::into).collect();
        // Until LOT-015 applies changes in a checkpoint, terminal tools cannot write source either.
        spec.worktree_read_only = true;
        spec.read_only_paths = self.read_only_paths.clone();
        for dir in &resolved.ro_runtime_dirs {
            if !spec.read_only_paths.contains(dir) {
                spec.read_only_paths.push(dir.clone());
            }
        }
        if !resolved.synthetic_path_dirs.is_empty() {
            let synthetic_path = std::env::join_paths(&resolved.synthetic_path_dirs)
                .map_err(|e| ExecutionError::NotStarted(e.to_string()))?;
            spec.env.insert("PATH".into(), synthetic_path);
        }
        spec.limits = self.limits;
        Ok(spec)
    }

    fn command(&self, call: &ToolCall) -> Result<String, ExecutionError> {
        let spec = self.command_spec(call)?;
        let child;
        let stdout;
        let stderr;
        {
            // Serialize the cancellation check, spawn and registration: stop cannot miss a child.
            let mut children = self.children.lock().expect("children lock");
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(ExecutionError::NotStarted("session cancelled".into()));
            }
            let mut process = self.runner.spawn(&spec).map_err(spawn_error)?;
            stdout = process.take_stdout();
            stderr = process.take_stderr();
            child = Arc::new(Mutex::new(process));
            children.push(child.clone());
        }
        let out = spawn_tail_reader(stdout);
        let err = spawn_tail_reader(stderr);
        let status = loop {
            let status = child
                .lock()
                .expect("child lock")
                .try_wait()
                .map_err(|e| ExecutionError::Invalid(e.to_string()))?;
            if let Some(status) = status {
                break status;
            }
            thread::sleep(Duration::from_millis(5));
        };
        let grace_deadline = Instant::now() + DRAIN_GRACE;
        let output = drain_tail(out, grace_deadline)?;
        let errors = drain_tail(err, grace_deadline)?;
        self.children
            .lock()
            .expect("children lock")
            .retain(|c| !Arc::ptr_eq(c, &child));
        Ok(terminal_result(&output, &errors, status.code()))
    }
}

struct TailReader {
    state: Arc<Mutex<(Vec<u8>, bool)>>,
    done: mpsc::Receiver<std::io::Result<()>>,
}

fn spawn_tail_reader(pipe: Option<ChildOutput>) -> TailReader {
    let state = Arc::new(Mutex::new((Vec::new(), false)));
    let shared = Arc::clone(&state);
    let (tx, done) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let result = match pipe {
            Some(mut pipe) => {
                let mut buffer = [0u8; 8192];
                loop {
                    match pipe.read(&mut buffer) {
                        Ok(0) => break Ok(()),
                        Ok(count) => {
                            let mut guard = shared.lock().expect("tail lock");
                            guard.0.extend_from_slice(&buffer[..count]);
                            if guard.0.len() > MAX_TERMINAL_OUTPUT_BYTES {
                                let excess = guard.0.len() - MAX_TERMINAL_OUTPUT_BYTES;
                                guard.0.drain(..excess);
                                guard.1 = true;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => break Err(error),
                    }
                }
            }
            None => Ok(()),
        };
        let _ = tx.send(result);
    });
    TailReader { state, done }
}

fn drain_tail(reader: TailReader, deadline: Instant) -> Result<(Vec<u8>, bool), ExecutionError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match reader.done.recv_timeout(remaining) {
        Ok(Ok(())) => {
            let mut guard = reader.state.lock().expect("tail lock");
            Ok((std::mem::take(&mut guard.0), guard.1))
        }
        Ok(Err(error)) => Err(ExecutionError::Invalid(error.to_string())),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // A detached descendant kept the pipe open past the grace period: return what was
            // captured without blocking `cancel` or `stop` indefinitely.
            let mut guard = reader.state.lock().expect("tail lock");
            Ok((std::mem::take(&mut guard.0), true))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(ExecutionError::Invalid("pipe reader panicked".into()))
        }
    }
}

/// Everything a pipe produces, of which only the last [`MAX_TERMINAL_OUTPUT_BYTES`] are kept:
/// a verbose command is not killed for its output, and memory stays bounded. The flag says
/// whether anything was dropped.
#[cfg(test)]
fn read_tail(pipe: Option<ChildOutput>) -> std::io::Result<(Vec<u8>, bool)> {
    let mut kept = Vec::new();
    let mut dropped = false;
    let Some(mut pipe) = pipe else {
        return Ok((kept, dropped));
    };
    let mut buffer = [0u8; 8192];
    loop {
        let count = pipe.read(&mut buffer)?;
        if count == 0 {
            return Ok((kept, dropped));
        }
        kept.extend_from_slice(&buffer[..count]);
        if kept.len() > MAX_TERMINAL_OUTPUT_BYTES {
            kept.drain(..kept.len() - MAX_TERMINAL_OUTPUT_BYTES);
            dropped = true;
        }
    }
}

/// The ACP `terminal/output` result. It is journaled as the call's summary and parsed back on
/// every later terminal request, so it is cut until its JSON fits a summary whole: escaping
/// (control characters become six bytes) can make it several times longer than the text.
pub(crate) fn terminal_result(
    stdout: &(Vec<u8>, bool),
    stderr: &(Vec<u8>, bool),
    exit_code: Option<i32>,
) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&stdout.0),
        String::from_utf8_lossy(&stderr.0)
    );
    let mut keep = MAX_TERMINAL_OUTPUT_BYTES.min(text.len());
    loop {
        let mut start = text.len() - keep;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let result = serde_json::json!({
            "output": &text[start..],
            "truncated": stdout.1 || stderr.1 || start > 0,
            "exitStatus": {"exitCode": exit_code},
        })
        .to_string();
        if result.len() <= crate::broker::MAX_SUMMARY_BYTES || keep == 0 {
            return result;
        }
        keep /= 2;
    }
}

/// Watchdog/I/O failures may occur after a child started: keep their durable intent unknown.
pub(crate) fn spawn_error(error: sandbox_runner::SandboxError) -> ExecutionError {
    use sandbox_runner::SandboxError::*;
    match error {
        SandboxUnavailable { .. }
        | InvalidSpec(_)
        | Path(_)
        | LimitNotEnforceable { .. }
        | NetworkPolicyNotEnforceable { .. }
        | Spawn(_) => ExecutionError::NotStarted(error.to_string()),
        other => ExecutionError::Sandbox(other),
    }
}

impl ToolExecutor for AgentToolExecutor {
    fn estimate(&self, _spec: &TaskSpec, call: &ToolCall) -> Result<BudgetUsage, ExecutionError> {
        let cpu_ms = if call.tool_name == "run_sandbox_command" {
            self.limits
                .max_cpu_time
                .ok_or_else(|| ExecutionError::NotStarted("Host must set a CPU ceiling".into()))?
                .as_secs()
                .saturating_add(1)
                .saturating_mul(1000)
        } else {
            0
        };
        Ok(BudgetUsage {
            tool_calls: 1,
            cpu_ms,
            ..BudgetUsage::default()
        })
    }

    fn execute(
        &self,
        spec: &TaskSpec,
        call: &ToolCall,
        _reserved: BudgetUsage,
    ) -> Result<ExecutionReport, ExecutionError> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(ExecutionError::NotStarted("session cancelled".into()));
        }
        let summary = match call.tool_name.as_str() {
            "read_workspace" => self.base(spec, call)?.1,
            "write_worktree" | "propose_edit" => {
                let (path, old_text) = self.base(spec, call)?;
                let new_text = if call.tool_name == "propose_edit" {
                    if !matches_proposal_base(&old_text, self.text_arg(call, "old_text")?) {
                        return Err(ExecutionError::NotStarted(
                            "The supplied old_text does not match the project snapshot. Read the complete current file and propose the edit again.".into(),
                        ));
                    }
                    let replacement = self.text_arg(call, "new_text")?;
                    if replacement == old_text {
                        return Err(ExecutionError::NotStarted(
                            "The replacement matches the current file.".into(),
                        ));
                    }
                    replacement
                } else {
                    self.text_arg(call, "content")?
                };
                let new_text = new_text.to_string();
                if new_text.len() > MAX_FILE_BYTES {
                    return Err(ExecutionError::NotStarted("proposal size limit".into()));
                }
                let edit = ProposedEdit {
                    id: call.call_id.clone(),
                    path,
                    base_content_hash: blake3::hash(old_text.as_bytes()).to_hex().to_string(),
                    old_text,
                    new_text,
                };
                let mut proposals = self.proposals.lock().expect("proposal lock");
                if proposals.len() >= MAX_SESSION_ITEMS {
                    return Err(ExecutionError::NotStarted("proposal count limit".into()));
                }
                proposals.insert(call.idempotency_key.clone(), edit.clone());
                (self.sink)(AcpEvent::ProposedEdit { edit });
                "Proposal recorded; no file was written. When your turn ends, the Hilo Judge verifies your proposals and the user reviews them.".into()
            }
            "run_sandbox_command" => self.command(call)?,
            "query_local_mcp" => {
                let result = self
                    .reader
                    .query_local_mcp(self.text_arg(call, "request")?)
                    .map_err(ExecutionError::NotStarted)?;
                if result.len() > MAX_FILE_BYTES {
                    return Err(ExecutionError::NotStarted("MCP output limit".into()));
                }
                result
            }
            _ => return Err(ExecutionError::NotStarted("unsupported ACP tool".into())),
        };
        Ok(ExecutionReport {
            outcome: IntentOutcome {
                succeeded: true,
                summary,
            },
            actual: self.estimate(spec, call)?,
            failure_signature: None,
        })
    }
}

/// Some ACP file views add or omit the final line terminator. Keep the actual snapshot
/// text for the proposal, including its original terminator, and require every other byte.
fn matches_proposal_base(snapshot: &str, supplied: &str) -> bool {
    let without_extra_terminator = |with: &str, without: &str| {
        !without.is_empty()
            && !without.ends_with(['\r', '\n'])
            && matches!(with.strip_prefix(without), Some("\n" | "\r\n"))
    };
    snapshot == supplied
        || without_extra_terminator(snapshot, supplied)
        || without_extra_terminator(supplied, snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_base_tolerates_only_one_final_line_terminator() {
        let text = "é\r\nfinish 🦀";
        for ending in ["\n", "\r\n"] {
            let terminated = format!("{text}{ending}");
            assert!(matches_proposal_base(&terminated, text));
            assert!(matches_proposal_base(text, &terminated));
        }
        for different in [
            "é\nfinish 🦀",
            "é\r\nfinish 🦀 ",
            "é\r\nfinish 🦀\n\n",
            "é\r\nfinish",
        ] {
            assert!(!matches_proposal_base(text, different));
        }
        assert!(!matches_proposal_base("a\n", "a\r\n"));
        assert!(!matches_proposal_base("a\n", "a\n\n"));
        assert!(!matches_proposal_base("", "\n"));
    }

    #[test]
    fn only_the_end_of_a_long_output_is_kept_and_the_cut_is_reported() {
        let long: Vec<u8> = (0..MAX_TERMINAL_OUTPUT_BYTES * 3)
            .map(|i| (i % 251) as u8)
            .collect();
        let (kept, dropped) =
            read_tail(Some(Box::new(std::io::Cursor::new(long.clone())))).unwrap();
        assert!(dropped);
        assert_eq!(kept, long[long.len() - MAX_TERMINAL_OUTPUT_BYTES..]);
        let (kept, dropped) =
            read_tail(Some(Box::new(std::io::Cursor::new(vec![7u8; 100])))).unwrap();
        assert!(!dropped);
        assert_eq!(kept.len(), 100);
        assert_eq!(read_tail(None).unwrap(), (Vec::new(), false));
    }

    #[test]
    fn terminal_output_always_fits_a_journaled_summary() {
        // Control characters are escaped as six bytes each: the worst case for the JSON size.
        let noisy = (vec![1u8; MAX_TERMINAL_OUTPUT_BYTES], true);
        let result = terminal_result(&noisy, &(b"tail".to_vec(), false), Some(1));
        assert!(result.len() <= crate::broker::MAX_SUMMARY_BYTES);
        let value: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(value["truncated"], true);
        assert!(value["output"].as_str().unwrap().ends_with("tail"));

        let quiet = terminal_result(&(b"ok\n".to_vec(), false), &(Vec::new(), false), Some(0));
        let value: serde_json::Value = serde_json::from_str(&quiet).unwrap();
        assert_eq!(value["output"], "ok\n");
        assert_eq!(value["truncated"], false);
    }

    struct DummyText;
    impl WorkspaceText for DummyText {
        fn text(&self, _: &str) -> Result<String, String> {
            Ok(String::new())
        }
    }

    struct DummyRunner;
    impl SandboxRunner for DummyRunner {
        fn capabilities(&self) -> sandbox_runner::EngineCapabilities {
            panic!("unused")
        }
        fn run(
            &self,
            _: &SandboxSpec,
        ) -> Result<sandbox_runner::RunOutput, sandbox_runner::SandboxError> {
            panic!("unused")
        }
        fn spawn(&self, _: &SandboxSpec) -> Result<SandboxedChild, sandbox_runner::SandboxError> {
            panic!("unused")
        }
    }

    #[test]
    fn command_spec_mounts_runtime_dirs_confines_synthetic_path_and_blocks_toctou() {
        use super::super::toolchain::ToolchainEntry;
        use host_core::{ToolCapability, ToolPrecondition, CONTRACT_SCHEMA_VERSION};

        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        let runtime_dir = dir.path().join("node-runtime");
        let bin_dir = runtime_dir.join("bin");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script = bin_dir.join("npm");
        std::fs::write(&script, b"#!/usr/bin/env node\n").unwrap();

        let mut resolver = ToolchainResolver::empty(&wt).unwrap();
        resolver
            .register(ToolchainEntry {
                short_name: "npm".into(),
                program: script.clone(),
                ro_runtime_dirs: vec![runtime_dir.clone()],
                synthetic_path_dirs: vec![bin_dir.clone()],
            })
            .unwrap();

        let resolved = resolver.resolve("npm", vec!["--version".into()]).unwrap();
        let digest = resolved.binding_digest().unwrap();
        let executor = AgentToolExecutor::new(
            wt.canonicalize().unwrap(),
            Arc::new(DummyText),
            Arc::new(DummyRunner),
            ResourceLimits::default(),
            vec![],
            Arc::new(resolver),
            Arc::new(|_| {}),
        );

        let call = ToolCall {
            schema_version: CONTRACT_SCHEMA_VERSION,
            call_id: "1".into(),
            task_id: "t".into(),
            tool_name: "run_sandbox_command".into(),
            validated_args: BTreeMap::from([
                (
                    "program".into(),
                    ToolArgValue::Text(resolved.canonical_program.to_string_lossy().into_owned()),
                ),
                ("cwd".into(), ToolArgValue::Text(".".into())),
                (
                    "args".into(),
                    ToolArgValue::StringList(vec!["--version".into()]),
                ),
            ]),
            required_capabilities: vec![ToolCapability::RunSandboxCommand],
            preconditions: vec![ToolPrecondition {
                description: format!("{RESOLVED_COMMAND_PRECONDITION_PREFIX}{digest}"),
                required_snapshot_hash: None,
                requires_human_approval: true,
            }],
            idempotency_key: "acp:1:1".into(),
        };

        // Missing registered ResolvedCommand -> fail-closed.
        assert!(executor.command_spec(&call).is_err());

        executor.register_resolved(call.idempotency_key.clone(), resolved.clone());
        let spec = executor.command_spec(&call).unwrap();
        assert_eq!(spec.program, resolved.canonical_program);
        assert!(spec.worktree_read_only);
        assert!(spec
            .read_only_paths
            .contains(&runtime_dir.canonicalize().unwrap()));
        let expected_path = std::env::join_paths([bin_dir.canonicalize().unwrap()]).unwrap();
        assert_eq!(
            spec.env.get(std::ffi::OsStr::new("PATH")),
            Some(&expected_path)
        );

        // Mismatch between call program (e.g., unresolved short name) and ResolvedCommand -> rejected.
        let mut bad_call = call.clone();
        bad_call
            .validated_args
            .insert("program".into(), ToolArgValue::Text("npm".into()));
        assert!(executor.command_spec(&bad_call).is_err());

        // Missing binding precondition -> rejected.
        let mut unbound_call = call.clone();
        unbound_call.preconditions.clear();
        assert!(executor.command_spec(&unbound_call).is_err());

        // TOCTOU binary swap after resolution -> rejected before spawn.
        std::fs::write(&script, b"#!/usr/bin/env evil\n").unwrap();
        assert!(executor.command_spec(&call).is_err());
    }
}
