/**
 * Deterministic ACP connection status derivation, error classification, and secret redaction.
 * Ensures raw stderr, IPC, sandbox, and credential failures become actionable diagnostics
 * without ever exposing API keys or session tokens in the DOM.
 */

export type AcpConnectionPhase =
  | "idle"
  | "connecting"
  | "authenticating"
  | "connected"
  | "missing-binary"
  | "error";

export interface AcpConnectionStatus {
  readonly phase: AcpConnectionPhase;
  readonly label: string;
  readonly summary: string;
}

export type AcpErrorCategory =
  | "missing-binary"
  | "auth"
  | "untrusted-workspace"
  | "sandbox"
  | "network"
  | "protocol"
  | "cancelled"
  | "unknown";

export interface AcpErrorDiagnostic {
  readonly category: AcpErrorCategory;
  readonly statusPhase: "missing-binary" | "error";
  readonly statusLabel: "Missing binary" | "Error";
  readonly title: string;
  readonly explanation: string;
  readonly hint: string;
  /** Redacted raw error message safe for collapsible technical details. */
  readonly technicalDetails: string;
  readonly canReauthenticate: boolean;
  readonly canOpenSettings: boolean;
}

const MAX_DIAGNOSTIC_DETAIL_CHARS = 2048;

const SAFE_DIAGNOSTIC_WORDS = new Set([
  "missing",
  "none",
  "null",
  "nil",
  "empty",
  "unset",
  "undefined",
  "required",
  "invalid",
  "expired",
  "revoked",
  "rejected",
  "refused",
  "redacted",
  "[redacted]",
  "true",
  "false",
  "error",
  "failed",
  "unavailable",
]);

function normalizeRawError(rawError: unknown): string {
  if (rawError instanceof Error) return rawError.message.trim();
  if (typeof rawError === "string") return rawError.trim();
  return String(rawError ?? "").trim();
}

/**
 * Scrubs API keys, bearer tokens, URL credentials, query tokens, and secret assignments
 * from raw error text before displaying technical details to the user.
 */
export function redactDiagnosticText(raw: string): string {
  let text = raw.trim();
  if (!text) return "";

  // 1. Authorization / Proxy-Authorization headers (Bearer, Basic, Token, or raw value).
  text = text.replace(
    /\b((?:Proxy-)?Authorization\s*:\s*)(?:(?:Bearer|Basic|Token|Digest)\s+)?[^\s"',;}{)\]]+/gi,
    "$1[REDACTED]",
  );

  // 2. Standalone Bearer tokens.
  text = text.replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}/gi, "$1[REDACTED]");

  // 3. Credentials embedded in URLs (https://user:token@host or https://token@host).
  text = text.replace(/\b(https?:\/\/)([^/\s@]+@)/gi, "$1[REDACTED]@");

  // 4. Query-string secrets (?api_key=..., &token=..., &access_token=..., &key=...).
  text = text.replace(
    /([?&](?:api[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|token|secret|password|key)=)[^&\s"'#]+/gi,
    "$1[REDACTED]",
  );

  // 5. Well-known provider API key and PAT prefixes.
  text = text.replace(
    /\b(?:sk-(?:ant-|proj-|live-|test-)?[A-Za-z0-9_-]{10,}|gh[pousr]_[A-Za-z0-9_]{12,}|github_pat_[A-Za-z0-9_]{12,}|AIza[0-9A-Za-z_-]{16,}|AQ\.[A-Za-z0-9._-]{12,}|xai-[A-Za-z0-9_-]{12,}|hf_[A-Za-z0-9]{12,}|AKIA[0-9A-Z]{12,}|xox[baprs]-[A-Za-z0-9-]{10,})\b/g,
    "[REDACTED]",
  );

  // 6. Generic key=value / JSON / environment secret assignments.
  text = text.replace(
    /\b([A-Za-z0-9_]*(?:api[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|bearer[_-]?token|private[_-]?key|secret|password|token)\s*["']?\s*[:=]\s*["']?)([^\s"',;}{)\]]+)/gi,
    (full, prefix: string, value: string) => {
      if (SAFE_DIAGNOSTIC_WORDS.has(value.toLowerCase())) return full;
      return `${prefix}[REDACTED]`;
    },
  );

  if (text.length > MAX_DIAGNOSTIC_DETAIL_CHARS) {
    return `${text.slice(0, MAX_DIAGNOSTIC_DETAIL_CHARS)}… [truncated]`;
  }
  return text;
}

const UNTRUSTED_WORKSPACE_PATTERN =
  /\bnot trusted\b|\buntrusted workspace\b|\bWorkspaceLocalBinary\b|\btrust gate\b|open this chat's workspace before reconnecting|chat's workspace is unavailable|workspace .* is no longer open/i;

const SANDBOX_FAILURE_PATTERN =
  /\bsandbox(?:\s+runner)?\s+(?:is\s+)?(?:unavailable|cannot|failed|refused|blocked|error)|failed to launch the sandboxed process|the \S+ sandbox cannot enforce|\bseatbelt\b|\bsandbox-exec\b|\bbwrap\b|\bbubblewrap\b|\blandlock\b|\bapparmor\b|\buser namespaces?\b|\buserns\b|\bappcontainer\b|\bhilo-netguard\b|\bverify_local_proxy_isolation\b|process supervision is not available/i;

const MISSING_BINARY_PATTERN =
  /\bENOENT\b|no such file or directory|command not found|not recognized as an internal or external command|cannot find the file|there is no installation|the registry has no agent|is not available next to Hilo|\b(?:agent|node|nodejs|npm|npx|uv|uvx|python|python3|binary|executable|runtime|cli|adapter)\s+(?:is\s+)?(?:missing|not found|not installed|unavailable)\b|\bnot installed\b|executable not found|binary not found/i;

const AUTH_FAILURE_PATTERN =
  /\b401\b|\bunauthorized\b|\bunauthenticated\b|authentication (?:failed|required|error|expired|refused)|authentication request is no longer pending|\binvalid[_ -]?api[_ -]?key\b|incorrect api key|api key (?:is )?(?:missing|invalid|expired|required|rejected)|save a provider api key in settings|token (?:is )?(?:expired|invalid|revoked|missing)|expired token|invalid token|credential(?:s)? (?:missing|invalid|expired|unavailable|error)|not logged in|login required|sign[- ]?in required|please (?:run .* )?(?:login|sign in|authenticate)/i;

const NETWORK_FAILURE_PATTERN =
  /\b(?:ECONNREFUSED|ENOTFOUND|ETIMEDOUT|ECONNRESET|EHOSTUNREACH|ENETUNREACH|EAI_AGAIN)\b|network (?:is )?unreachable|could not be reached|connection (?:refused|timed out|reset)|\boffline\b|proxy (?:error|refused|unreachable)|dns (?:lookup|error|failed)|socket hang up|fetch failed|\b(?:502|503|504)\b|certificate|tls handshake/i;

const PROTOCOL_FAILURE_PATTERN =
  /ACP (?:protocol|launch) refused|\bhandshake\b|\bjson-?rpc\b|malformed|invalid json|unexpected eof|broken pipe|\bEPIPE\b|protocol version|\binitialize\b.*(?:failed|timed out|refused)|exited (?:early|unexpectedly|before|with code|with status)|process exited|unknown method/i;

const CANCELLED_PATTERN = /\bcancelled\b|\bcanceled\b/i;

function sandboxTroubleshootingHint(raw: string): { hint: string; canOpenSettings: boolean } {
  if (/\bhilo-netguard\b/i.test(raw)) {
    return {
      hint: "Start the Windows hilo-netguard service in Settings → External Agents, or switch the agent's connection mode to Offline.",
      canOpenSettings: true,
    };
  }
  if (/\b(?:bwrap|bubblewrap|apparmor|user namespaces?|userns|landlock)\b/i.test(raw)) {
    return {
      hint: "On Linux, ensure bubblewrap (bwrap) is installed and unprivileged user namespaces (for example, an AppArmor bwrap profile) are enabled.",
      canOpenSettings: false,
    };
  }
  if (/\b(?:seatbelt|sandbox-exec)\b/i.test(raw)) {
    return {
      hint: "Verify macOS Seatbelt (sandbox-exec) is available on this machine and not restricted by an outer container.",
      canOpenSettings: false,
    };
  }
  if (/\bappcontainer\b/i.test(raw)) {
    return {
      hint: "Verify Windows AppContainer isolation and user-owned folder permissions are available on this machine.",
      canOpenSettings: false,
    };
  }
  return {
    hint: "Verify your OS sandbox (macOS Seatbelt, Linux bubblewrap/AppArmor user namespaces, or Windows AppContainer) is available. Hilo fails closed rather than running unsandboxed.",
    canOpenSettings: false,
  };
}

/**
 * Classifies an ACP startup, authentication, sandbox, or transport failure into a
 * human-readable explanation, concrete troubleshooting hint, and redacted technical detail.
 */
export function classifyAcpError(rawError: unknown, agentName?: string): AcpErrorDiagnostic {
  const raw = normalizeRawError(rawError);
  const stripped = raw.replace(/^Error:\s*/i, "");
  const technicalDetails = redactDiagnosticText(stripped || raw);
  const label = agentName?.trim() || "the agent";

  if (UNTRUSTED_WORKSPACE_PATTERN.test(stripped)) {
    return {
      category: "untrusted-workspace",
      statusPhase: "error",
      statusLabel: "Error",
      title: "Workspace trust required",
      explanation:
        "Hilo blocks external ACP agents and local binaries in untrusted or closed workspaces.",
      hint: "Open and trust this workspace folder in Hilo, then click Retry.",
      technicalDetails,
      canReauthenticate: false,
      canOpenSettings: false,
    };
  }

  if (SANDBOX_FAILURE_PATTERN.test(stripped)) {
    const { hint, canOpenSettings } = sandboxTroubleshootingHint(stripped);
    return {
      category: "sandbox",
      statusPhase: "error",
      statusLabel: "Error",
      title: "OS sandbox unavailable",
      explanation:
        "Hilo requires OS-level sandboxing before starting any ACP agent and never falls back to an unsandboxed shell.",
      hint,
      technicalDetails,
      canReauthenticate: false,
      canOpenSettings,
    };
  }

  if (MISSING_BINARY_PATTERN.test(stripped)) {
    return {
      category: "missing-binary",
      statusPhase: "missing-binary",
      statusLabel: "Missing binary",
      title: agentName?.trim()
        ? `${agentName.trim()} binary or runtime not found`
        : "Agent binary or runtime not found",
      explanation:
        "The agent executable or a required local runtime (such as Node.js or uv) could not be found on this computer.",
      hint: "Install or reinstall the agent in Settings → External Agents, and verify any required runtime is installed.",
      technicalDetails,
      canReauthenticate: false,
      canOpenSettings: true,
    };
  }

  if (AUTH_FAILURE_PATTERN.test(stripped)) {
    return {
      category: "auth",
      statusPhase: "error",
      statusLabel: "Error",
      title: agentName?.trim()
        ? `Authentication required for ${agentName.trim()}`
        : "Authentication required",
      explanation:
        "The agent could not authenticate with its provider, or its saved API key or session token was rejected or expired.",
      hint: "Sign in again, or configure a valid provider API key in Settings → External Agents.",
      technicalDetails,
      canReauthenticate: true,
      canOpenSettings: true,
    };
  }

  if (NETWORK_FAILURE_PATTERN.test(stripped)) {
    return {
      category: "network",
      statusPhase: "error",
      statusLabel: "Error",
      title: "Network or provider unreachable",
      explanation: `Hilo could not reach the provider service required by ${label}.`,
      hint: "Check your internet or proxy connection, or switch the agent to Offline mode in Settings → External Agents if supported.",
      technicalDetails,
      canReauthenticate: false,
      canOpenSettings: true,
    };
  }

  if (PROTOCOL_FAILURE_PATTERN.test(stripped)) {
    return {
      category: "protocol",
      statusPhase: "error",
      statusLabel: "Error",
      title: "ACP handshake or protocol failure",
      explanation: `${agentName?.trim() || "The agent"} started, but exited early or did not complete the ACP JSON-RPC handshake.`,
      hint: "Click Retry to reconnect, or update the agent in Settings → External Agents to the latest compatible version.",
      technicalDetails,
      canReauthenticate: false,
      canOpenSettings: true,
    };
  }

  if (CANCELLED_PATTERN.test(stripped)) {
    return {
      category: "cancelled",
      statusPhase: "error",
      statusLabel: "Error",
      title: "Connection cancelled",
      explanation: `The launch or sign-in step for ${label} was cancelled before the session became ready.`,
      hint: "Click Retry when you are ready to connect.",
      technicalDetails,
      canReauthenticate: false,
      canOpenSettings: false,
    };
  }

  return {
    category: "unknown",
    statusPhase: "error",
    statusLabel: "Error",
    title: `Unable to connect to ${label}`,
    explanation: "The ACP session stopped unexpectedly before completing the request.",
    hint: "Click Retry to reconnect, or expand Technical details below for the Host diagnostic message.",
    technicalDetails,
    canReauthenticate: false,
    canOpenSettings: true,
  };
}

/**
 * Derives the current accessible ACP connection status phase and label for UI indicators.
 */
export function deriveConnectionStatus(input: {
  readonly ready: boolean;
  readonly starting: boolean;
  readonly pendingPrompt: boolean;
  readonly authenticating: boolean;
  readonly error: string;
  readonly agentName?: string;
}): AcpConnectionStatus {
  const name = input.agentName?.trim() || "Agent";
  if (input.authenticating) {
    return {
      phase: "authenticating",
      label: "Authenticating",
      summary: `Waiting for ${name} sign-in to complete`,
    };
  }
  if (input.error) {
    const diagnostic = classifyAcpError(input.error, input.agentName);
    return {
      phase: diagnostic.statusPhase,
      label: diagnostic.statusLabel,
      summary: diagnostic.title,
    };
  }
  if (input.starting || input.pendingPrompt) {
    return {
      phase: "connecting",
      label: "Connecting",
      summary: `Connecting to ${name}`,
    };
  }
  if (input.ready) {
    return {
      phase: "connected",
      label: "Connected",
      summary: `${name} connected in read-only sandbox`,
    };
  }
  return {
    phase: "idle",
    label: "Idle",
    summary: `${name} idle`,
  };
}
