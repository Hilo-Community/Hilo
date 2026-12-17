import { describe, expect, it } from "vitest";
import {
  classifyAcpError,
  deriveConnectionStatus,
  redactDiagnosticText,
} from "../../src/agent/tools/diagnostics.js";

describe("redactDiagnosticText", () => {
  it("redacts provider API keys, bearer tokens, URL credentials, query secrets, and key=value assignments", () => {
    const raw = [
      "HTTP 401 from https://user:ghp_1234567890abcdef1234@api.github.com/v1?api_key=AIzaSyA1234567890abcdef12345&token=secret_query_tok",
      "Authorization: Bearer sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345",
      "Proxy-Authorization: Basic dXNlcjpzdXBlcnNlY3JldA==",
      "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop",
      '{"access_token":"eyJhbGciOiJIUzI1NiJ9.payload.sig","github":"github_pat_11ABCDEF0123456789_xyz"}',
    ].join("\n");

    const redacted = redactDiagnosticText(raw);
    expect(redacted).not.toContain("ghp_1234567890abcdef1234");
    expect(redacted).not.toContain("AIzaSyA1234567890abcdef12345");
    expect(redacted).not.toContain("secret_query_tok");
    expect(redacted).not.toContain("sk-ant-api03");
    expect(redacted).not.toContain("dXNlcjpzdXBlcnNlY3JldA==");
    expect(redacted).not.toContain("sk-proj-1234567890");
    expect(redacted).not.toContain("eyJhbGciOiJIUzI1NiJ9");
    expect(redacted).not.toContain("github_pat_11ABCDEF");
    expect(redacted).toContain("[REDACTED]");
  });

  it("preserves non-secret diagnostic keywords and bounds oversized payloads", () => {
    expect(redactDiagnosticText("api_key=missing, token: expired")).toBe(
      "api_key=missing, token: expired",
    );
    const huge = `Error: ${"x".repeat(3000)}`;
    const truncated = redactDiagnosticText(huge);
    expect(truncated.length).toBeLessThan(2100);
    expect(truncated).toContain("[truncated]");
  });
});

describe("classifyAcpError", () => {
  it("classifies missing CLI binary and runtime ENOENT failures with External Agents guidance", () => {
    for (const raw of [
      "spawn claude-code-acp ENOENT",
      "Node missing: install Node.js 20+ to run this npm ACP agent",
      "There is no installation for codex-acp",
      "hilo-local-acp is not available next to Hilo",
    ]) {
      const diag = classifyAcpError(raw, "Claude Code");
      expect(diag.category).toBe("missing-binary");
      expect(diag.statusPhase).toBe("missing-binary");
      expect(diag.statusLabel).toBe("Missing binary");
      expect(diag.title).toBe("Claude Code binary or runtime not found");
      expect(diag.hint).toContain("Settings → External Agents");
      expect(diag.canOpenSettings).toBe(true);
      expect(diag.canReauthenticate).toBe(false);
    }
  });

  it("classifies authentication and expired-token errors and redacts embedded keys", () => {
    const diag = classifyAcpError(
      new Error("401 Unauthorized: invalid_api_key sk-ant-secret1234567890abcdef"),
      "Claude Code",
    );
    expect(diag.category).toBe("auth");
    expect(diag.statusPhase).toBe("error");
    expect(diag.title).toBe("Authentication required for Claude Code");
    expect(diag.canReauthenticate).toBe(true);
    expect(diag.canOpenSettings).toBe(true);
    expect(diag.technicalDetails).not.toContain("sk-ant-secret1234567890abcdef");
    expect(diag.technicalDetails).toContain("[REDACTED]");
  });

  it("classifies untrusted or closed workspace gates", () => {
    const diag = classifyAcpError(
      "ACP launch refused: workspace '/tmp/demo' is not trusted (WorkspaceLocalBinary)",
      "Codex",
    );
    expect(diag.category).toBe("untrusted-workspace");
    expect(diag.title).toBe("Workspace trust required");
    expect(diag.hint).toContain("trust this workspace");
    expect(diag.canOpenSettings).toBe(false);
  });

  it("classifies fail-closed OS sandbox errors with platform-specific hints", () => {
    const linux = classifyAcpError(
      "Sandbox runner failed: bwrap: No permissions to creating new namespace (AppArmor userns)",
      "Codex",
    );
    expect(linux.category).toBe("sandbox");
    expect(linux.title).toBe("OS sandbox unavailable");
    expect(linux.explanation).toContain("never falls back to an unsandboxed shell");
    expect(linux.hint).toContain("AppArmor");
    expect(linux.canOpenSettings).toBe(false);

    const macos = classifyAcpError("macOS Seatbelt sandbox-exec unavailable", "Codex");
    expect(macos.category).toBe("sandbox");
    expect(macos.hint).toContain("Seatbelt");

    const windowsAppContainer = classifyAcpError(
      "Windows AppContainer profile creation failed",
      "Codex",
    );
    expect(windowsAppContainer.category).toBe("sandbox");
    expect(windowsAppContainer.hint).toContain("AppContainer");

    const netguard = classifyAcpError(
      "Online sandbox session requires Windows hilo-netguard service",
      "GitHub Copilot",
    );
    expect(netguard.category).toBe("sandbox");
    expect(netguard.hint).toContain("hilo-netguard");
    expect(netguard.canOpenSettings).toBe(true);
  });

  it("classifies network/proxy, protocol/handshake, cancelled, and generic IPC failures", () => {
    expect(classifyAcpError("connect ECONNREFUSED 127.0.0.1:8080", "Codex").category).toBe(
      "network",
    );
    expect(classifyAcpError("ACP initialize handshake timed out", "Codex").category).toBe(
      "protocol",
    );
    expect(classifyAcpError("Agent launch cancelled", "Codex").category).toBe("cancelled");

    const generic = classifyAcpError("IPC channel closed by host", "Codex");
    expect(generic.category).toBe("unknown");
    expect(generic.title).toBe("Unable to connect to Codex");
    expect(generic.canOpenSettings).toBe(true);
  });
});

describe("deriveConnectionStatus", () => {
  it("derives idle, connecting, authenticating, connected, missing-binary, and error phases", () => {
    expect(
      deriveConnectionStatus({
        ready: false,
        starting: false,
        pendingPrompt: false,
        authenticating: false,
        error: "",
        agentName: "Codex",
      }),
    ).toMatchObject({ phase: "idle", label: "Idle" });

    expect(
      deriveConnectionStatus({
        ready: false,
        starting: true,
        pendingPrompt: false,
        authenticating: false,
        error: "",
        agentName: "Codex",
      }),
    ).toMatchObject({ phase: "connecting", label: "Connecting" });

    expect(
      deriveConnectionStatus({
        ready: false,
        starting: false,
        pendingPrompt: false,
        authenticating: true,
        error: "stale error hidden during auth",
        agentName: "Codex",
      }),
    ).toMatchObject({ phase: "authenticating", label: "Authenticating" });

    expect(
      deriveConnectionStatus({
        ready: true,
        starting: false,
        pendingPrompt: false,
        authenticating: false,
        error: "",
        agentName: "Codex",
      }),
    ).toMatchObject({ phase: "connected", label: "Connected" });

    expect(
      deriveConnectionStatus({
        ready: false,
        starting: false,
        pendingPrompt: false,
        authenticating: false,
        error: "spawn codex ENOENT",
        agentName: "Codex",
      }),
    ).toMatchObject({ phase: "missing-binary", label: "Missing binary" });

    expect(
      deriveConnectionStatus({
        ready: false,
        starting: false,
        pendingPrompt: false,
        authenticating: false,
        error: "401 Unauthorized",
        agentName: "Codex",
      }),
    ).toMatchObject({ phase: "error", label: "Error" });
  });
});
