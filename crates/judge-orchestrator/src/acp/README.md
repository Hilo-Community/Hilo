# LOT-014: scoped ACP bridge and agent panel

This task covers the ACP bridge, Tauri Host commands, generic agent panel and the standard MCP
relay. Provider egress and credentials live in `crates/agent-gateway`. The Model
Gateway is `crates/model-gateway`; changeset application is the Judge's (LOT-015,
`../judge/README.md`). A successful tool call is never presented as `ValidatedGreen` evidence.

## Transport and dependency decision

The client implements the bounded ACP v1 subset over newline-delimited UTF-8 JSON-RPC.
No new Cargo or JavaScript dependencies were introduced, so there are no new version ranges.
The existing workspace dependency versions were preserved. The official Rust SDK was reviewed
through its [documentation](https://agentclientprotocol.com/libraries/rust) and
[workspace manifest](https://github.com/agentclientprotocol/rust-sdk/blob/main/Cargo.toml):
the current manifest uses edition 2024 / Rust 1.88, above Hilo's declared Rust 1.80, and
introduces a separate protocol schema/transport stack. Retaining the existing synchronous
`SandboxedChild` pipes also makes the byte, request and lifetime boundaries explicit. This is
a constrained client, not a claim of implementing every ACP capability.

Sources checked: [initialization](https://agentclientprotocol.com/protocol/v1/initialization),
[session setup](https://agentclientprotocol.com/protocol/v1/session-setup),
[prompt turns](https://agentclientprotocol.com/protocol/v1/prompt-turn),
[filesystem](https://agentclientprotocol.com/protocol/v1/file-system),
[terminals](https://agentclientprotocol.com/protocol/v1/terminals),
[tool permissions](https://agentclientprotocol.com/protocol/v1/tool-calls) and
[stdio framing](https://agentclientprotocol.com/protocol/v1/transports).

## Host boundary

Only trusted Host code constructs `AcpHost`, the signed LOT-013 contract, lease, sandbox runner,
workspace reader, clock and event sink. Start itself passes through `ToolBroker`, so launch
has an authenticated policy decision, upfront budget reservation, durable intent and outcome.
There is no raw process-launch fallback. The Host creates a LOT-011 checkpoint from host-core
buffers and provisions a separate CoW task worktree; unsupported filesystems fail closed.
The source workspace's trust gate remains authoritative across a switch or revocation.

The complete agent environment is empty; sandbox-runner supplies only private temporary-directory
variables. No inherited BYOK variables, credential fields, `HOME`, writable source workspace,
arbitrary external mount or user directory is accepted by the supervisor. The Host may share
registry-resolved installation folders read-only so agents can load their bundled modules.
Requested CPU/memory/process
limits are passed unchanged to sandbox-runner; a backend that cannot enforce them refuses.
The agent's source reads are also mediated: macOS denies worktree file data except the exact
executable and scratch directory; Linux exposes only those two paths inside an empty task root.
The kernel prevents reading source directly to bypass a denied ACP request. Approved broker
terminal commands can read the task snapshot but cannot write it. Agents loading their own code
modules from the task worktree need a standalone/system-installed executable instead.

`AgentNetwork::Offline` and `AgentCredentials::Unauthenticated` are the strict defaults. When the
Host configures `AgentNetwork::ProviderOnly { destination }` together with
`AgentCredentials::HostMediated` and a `HostCredentialProvider`, `AcpSessionSupervisor` validates
the exact `https://` public DNS origin against the reviewed `ProviderProfile`, starts a unified L7
reverse-proxy (`crates/agent-gateway`) on `127.0.0.1:<ephemeral>` serving both
`/provider/<provider_id>/...` and `POST /hilo-mcp` behind separate constant-time CSPRNG
`ProxyBearerToken`s, and requires `SandboxRunner::verify_local_proxy_isolation` to prove pre-spawn
that outbound traffic is locked to that single loopback port (on Windows via the optional signed
`hilo-netguard` dynamic WFP service, failing closed before `spawn` when `hilo-netguard` is absent). Forward `HTTP CONNECT` proxying and `3xx` upstream redirects are
unconditionally blocked. Every outbound provider request is authorized, budget-reserved and
durably settled through `ToolBroker` (`network_egress`); real provider credentials stay in Host
memory and never enter child environment variables or arguments.

## Brokered operations

- Paths are absolute, as ACP specifies. `session/new` gives the agent the canonical worktree
  root as `cwd`; a path under it becomes the worktree-relative path the LOT-013 policy checks,
  and any other path reaches the policy unchanged and is refused. Locations in session updates
  are rewritten the same way, so the panel can open them.
- `fs/read_text_file` runs `read_workspace`. The trusted desktop reader takes the live Rope of
  an open document, including unsaved text, otherwise the file on disk; reading never opens a
  document in the editor. Lexical LOT-013 policy and canonical sandbox path checks both apply, including forbidden-path
  checks after symlink resolution.
- `fs/write_text_file` runs the proposal-only executor for `write_worktree`, after exact-call
  Host approval. It stores one `ProposedEdit` with path, BLAKE3 of the current host-core text,
  old text and new text. It never invokes a document or filesystem write API. Applying it is the Judge's (LOT-015, `../judge/README.md`), after the user accepts.
- `terminal/create` runs `run_sandbox_command` in a separate read-only task sandbox after approval.
  Creation responds after completion. `output`, `wait_for_exit`, `kill` and `release` replay the
  original brokered call to recheck policy and return its bounded cached result; they do not
  start another process. `kill` is a no-op for an already completed terminal. A verbose command
  is not killed for its output: the end is kept and `truncated` is set, as ACP specifies. This
  is intentionally not a live PTY or interactive terminal.
- Cancelling (`AcpSessionSupervisor::cancel`, the panel's Cancel) ends the current turn: running
  commands are killed, pending requests answered as cancelled and `session/cancel` sent. The
  agent and the session stay. `stop` ends the session and kills every process.
- `session/request_permission` only asks the Host; selecting an agent option grants no signed
  Hilo authority. A subsequent fs/terminal request must still pass policy independently.
  `RequiresApproval` retains the exact call. Only `HostAuthority` signs its bound, expiring
  approval, once. Native dialogs display the exact pending operation; the webview cannot approve
  a different operation by supplying an arbitrary digest or signing key.
- `_hilo/query_local_mcp` runs `query_local_mcp`. The desktop adapter reuses LOT-009's
  `LocalMcpServer`, ACL/secret scanner, `LocalOnly` export routing and live host-core overlays.
  No MCP result can sign a permission or change task policy.

## Explicit specification conflicts and limits

1. ACP filesystem writes normally mean a file was written. Here the response follows policy
   approval and proposal recording only. Client capability metadata declares
   `writesAreProposals`; no application is implied (the Judge applies a change only once the user accepts it).
2. `terminal/create` resolves short commands (such as `npm`, `git`, `cargo`) deterministically
   through the Host's `ToolchainResolver` against approved immutable tool entries without ever
   reading the Host's `PATH`. `ResolvedCommand` (canonical path, BLAKE3 binary digest, args,
   read-only runtime mounts and confined synthetic `PATH`) is bound into `HostAuthority`
   approvals and re-verified before `spawn`. The synthetic `PATH` is strictly confined to
   `run_sandbox_command` and never propagated to the ACP agent daemon. Unregistered commands,
   relative/traversal paths, escaping symlinks, mutable locations and agent-supplied `env`
   entries are refused fail-closed.
3. No stdio MCP server is ever registered: the agent would spawn it outside the ToolBroker.
   Instead, when the agent advertises `mcpCapabilities.http` and the session has a gateway,
   `session/new.mcpServers` holds one HTTP entry (`hilo`) served by the gateway at `/hilo-mcp`
   on its loopback port, the only address the sandbox can reach, behind a bearer token of its
   own (`mcp_relay.rs`). Each JSON-RPC request is one brokered `query_local_mcp` call (policy,
   budget, durable intent, idempotency key `mcp:<generation>:<n>`); a refusal is a JSON-RPC
   error and a call needing consent is refused, since the relay cannot ask mid-request.
   Notifications reach no tool and are answered `202`; batches are refused. Only `tools/call` is
   shown in the panel. Offline sessions have no gateway, so `mcpServers` stays empty there and
   the `_hilo/query_local_mcp` extension remains the only path.
4. Files larger than 64 KiB (one journaled summary) cannot be read or proposed; they are refused,
   never cut.
5. Windows offline ACP sessions use an AppContainer with run-scoped read/execute ACLs for the
   user-owned task snapshot and package shares, and write access only to private runtime
   directories. Non-user-owned system directories (such as `System32` or `Program Files`) are
   never passed to `SetNamedSecurityInfoW`: `sandbox-windows` checks read/execute access for
   the AppContainer SID via read-only `AuthzAccessCheck` and refuses fail-closed otherwise.
   Read grants are split around forbidden content, which never inherits a share grant; a
   writable share overlapping forbidden content is rejected. Every user-owned ACL change and
   AppContainer profile is atomically journaled for recovery after a Host crash (`TerminateProcess`).
   In `ProviderOnly` mode (LOT 14-C), `sandbox-windows` delegates to the signed `hilo-netguard`
   dynamic WFP service (`FWPM_SESSION_FLAG_DYNAMIC`) to verify caller PID ownership of the
   `127.0.0.1:<port>` gateway via `GetNamedPipeClientProcessId` + `GetExtendedTcpTable` and commit
   per-SID `BLOCK` + single-port `PERMIT` rules before `NetworkIsolationSetAppContainerConfig` and
   before `CreateProcessW`; if `hilo-netguard` is absent, `Offline` remains 100% functional while
   `ProviderOnly` refuses fail-closed before `spawn`. One-shot interactive CLI login (`LOT 14-E`)
   runs strictly in a dedicated `ConPTY` + `AppContainer` + `JobObject` with an explicit
   `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 1-handle `\\.\NUL` whitelist (`spawn_conpty`), without
   touching synchronous ACP stdio (`SandboxedChild`) or `terminal/create`. There is no user-token
   fallback.
6. Process-tree supervision: Linux uses `CLONE_NEWPID` (`bwrap --unshare-pid --die-with-parent`),
   Windows uses `JobObject` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), and macOS combines `killpg`
   with a pre-reap descendant walk (`ps -Ao pid=,ppid=`) plus a bounded pipe drain grace in
   `acp::executor`. A double-forked descendant calling `setsid()` whose intermediate parent
   already exited before `kill` remains the documented kernel boundary on macOS due to the
   absence of PID namespaces.
7. Dormant `ProposedEdit` batches are persisted atomically (`tmp` + `fsync` + `rename`) per
   workspace under a strict 16 MiB disk quota (`HLPD` v1), protected at rest without elevation
   (`0600` owner-only permissions on Unix; user-scoped DPAPI `CryptProtectData` without
   `CRYPTPROTECT_LOCAL_MACHINE` on Windows). Restored batches wake up strictly in `DormantPending`
   and require an explicit user action that re-verifies both `WorkspaceTrustGate` and full-file
   BLAKE3 against the Host reader (`Rope` or disk) before entering `LOT-015` Judge verification;
   any divergence (such as a lost unsaved `Rope` buffer) transitions to `StaleBaseMismatch` and
   blocks application. Uncertain `ToolBroker` `InFlight` intents found on restart transition to
   `RequiresReconciliation` with zero automatic retry and release their locked budget reservations
   and leases upon explicit `ReconciledCompleted` / `ReconciledAborted` settlement (`LOT 14-D`).

## Bounds and UI

Messages are at most 1 MiB (a 64 KiB file fits even if every byte is escaped), pending incoming
and outgoing requests at most 32, calls/proposals at most 512, file/proposal/MCP text at most
64 KiB, prompts at most 24 KiB and the kept terminal output 16 KiB (its end), cut further if its
JSON would not fit a journaled summary. Session stdout and
stderr have the Host output ceiling; the runner enforces lifetime and requested resource ceilings.
Malformed/oversized envelopes close the session. Unknown methods return errors. The handshake
has a ten-second deadline. The command environment accepts no agent-supplied variables.

The agent panel has an isolated atomic store and 16 ms `requestAnimationFrame` batching. It
renders escaped Markdown, plan checklists, typed tool statuses, location buttons, read-only
line diffs of proposals (only the changes and three lines of context around each), pending
approvals, denial reasons, prompt and cancel controls. It never owns the editor or publishes streaming updates into Zone 4. Transcript retention is bounded.
Starting another session fences late events, stops the previous handle and resets the store.
The desktop starts agents by installed registry id only; the webview supplies no executable,
arguments or provider. Installation retains its native confirmation; opening an installed agent
does not ask again. The + menu lists
local installations without fetching the catalog and refreshes on registry changes from Settings.
Settings Open sends a targeted event to the main window. Session identity and logos survive a
restart; restored panels remain dormant until user interaction. Conversations still start fresh.

## Tests and deliberate mutations

`tests/lot014_acp.rs` launches the compiled `hilo-acp-test-agent` inside the real native
sandbox. No provider agent/account is needed. It covers exact Rope diff bases, no writes,
policy and Host rejection, path/case refusals, absolute ACP paths inside the worktree,
malformed/oversized messages, unknown methods, pending overflow, real child environment
isolation, direct write prevention, turn cancellation that keeps the agent, session stop that
kills every process, durable intent settlement, terminal lifecycle replay, verbose terminal
output and fail-closed launch. `acp::protocol::tests` covers malformed envelopes and
`acp::executor::tests` the terminal result bound; desktop tests cover trust, the live Rope,
closed files read from disk without opening a document, and launch argument bounds.
`apps/web-ui/src/agent/agent.test.ts` covers batching, escaped Markdown, plans/tool updates,
unsafe locations, read-only diffs, prompt/permission/cancel actions and actual singleton
CodeMirror identity/container/mount count while streaming in the mounted cockpit;
`diff.test.ts` covers the proposal line diff.

Each mutation below made its safety test fail with an assertion (not a compile error), and
was restored exactly (checked with `cmp`) before the final checks:

- Reintroduce a proposal disk write; read the base from disk; bypass the desktop Rope reader;
  remove write consent; ignore a Host rejection.
- Bypass tool policy; bypass the sandbox self-test; inherit the Host environment; allow direct
  agent writes; bypass mediated source reads; swallow a sandbox refusal; bypass the
  provider-egress and, separately, the credential refusal; remove workspace trust.
- Permit traversal; remove case-insensitive forbidden-path matching; stop translating absolute
  ACP paths.
- Accept malformed JSON; remove the message-size, raw-output and pending-count limits; accept
  an unknown method; retain a released terminal.
- Omit the cancellation kill; make a turn cancellation kill the agent; stop flagging dropped
  terminal output; stop cutting a terminal result to fit a journaled summary.
- Inject raw Markdown; allow unsafe UI locations; make the diff editable; remove the editor
  DOM during a panel repaint.
- Disable exact `LOT-013` `destination` origin validation (M1); follow an outbound HTTP `302`
  redirect (M2); leak the real `HostMediated` secret into `proxy_bearer_token` or the child
  environment (M3); disable `proxy_bearer_token` verification on the loopback listener (M4).
- `LOT 14-D` (`tests/lot014d_persistence_and_reconciliation.rs`): ignore full-file BLAKE3
  divergence and let the Judge evaluate/apply a `StaleBaseMismatch` proposal (M1); automatically
  re-execute an `InFlight` `ToolBroker` intent on startup (M2); omit releasing the locked budget
  reservation on `RequiresReconciliation -> ReconciledAborted` (M3); bypass the workspace
  `WorkspaceTrustGate` check on a restored proposal (M4).
- `LOT 14-E` (`crates/sandbox-runner/tests/lot014e_conpty.rs`): omit `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
  while keeping `bInheritHandles = 1` in `sandbox_windows::spawn_conpty` (`no_host_inheritable_handles_leak_into_conhost_or_appcontainer`
  fails with `ERROR_SHARING_VIOLATION` on the leaked Host canary handle).

Optional vector/model inference tests are outside this scoped task.
