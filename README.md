# Hilo

[![CI](https://github.com/Hilo-Community/Hilo/actions/workflows/ci.yml/badge.svg)](https://github.com/Hilo-Community/Hilo/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-gray.svg)](./LICENSE)

Hilo is a desktop code editor that brings your source code, coding agents, and
terminal sessions into one workspace.

![Hilo with two stacked agent chats beside the code editor and file explorer](./.github/assets/hilo-overview.png)

## Features

- **Agent sessions** keep separate conversations alongside the files you are editing.
- **Change review** lets you inspect proposed edits in a diff before applying them.
- **Local code search** indexes the workspace and uses Tree-sitter to find symbols
  and their relationships.
- **Sandboxed commands** restrict tool execution in Hilo-managed agent sessions.
  Running workspace code requires a trusted workspace.
- **Integrated terminals** let you run a shell, a development server, or a
  terminal-based agent alongside your code.

![Two integrated terminals side by side, showing a coding agent and development server logs](./.github/assets/hilo-terminals.png)

## Run from source

You’ll need Rust, Node.js 22 or newer, pnpm 10 or newer, and the Tauri system
dependencies for your platform.

```bash
git clone https://github.com/Hilo-Community/Hilo.git hilo
cd hilo
pnpm install
pnpm dev
```

`pnpm dev` opens the desktop app. Use `pnpm dev:web` to work on the web UI in
a browser.

## Architecture & Repository Layout

Every TypeScript package and Rust crate separates production code (`src/`) from automated test suites (`tests/`).

```text
apps/
├── desktop-tauri/          # Native Tauri v2 desktop application
│   ├── src/                # Frontend bootstrap (hosts/, window/, workspace/)
│   ├── src-tauri/          # Rust IPC commands & desktop state
│   └── tests/              # Desktop host & window unit tests
└── web-ui/                 # Workspace UI (pure DOM + atomic stores)
    ├── src/
    │   ├── cockpit/        # Shell, grid panels, inspector & integrated terminal
    │   ├── agent/          # Agent panel (views/, tools/, diff/, transcript/)
    │   ├── judge/          # Change review diff & accept/reject controller
    │   ├── stores/         # Atomic stores, session state & preferences/
    │   ├── settings/       # Settings shell (agents/, panels/)
    │   ├── explorer/       # Workspace file tree
    │   ├── sidebar/        # Sessions & project navigation sidebar
    │   ├── onboarding/     # IDE config & extension migration
    │   ├── ui/             # Shared markdown, composer, scroll & virtualizer
    │   └── theme/          # CSS tokens, component stylesheets & SVG icons
    └── tests/              # UI, store, agent & performance test suites

packages/
├── editor-cm6/             # Isolated CodeMirror 6 editor (core/, bridge/, features/, theme/)
└── protocol-types/         # Shared Rust <-> TypeScript IPC types (ts-rs)

crates/
├── host-core/              # Authoritative Rope buffers, WAL, Git checkpoints, LSP/DAP & PTY terminals
├── judge-orchestrator/     # PolicyEngine, ACP sessions, task journal & Judge verification
├── context-engine/         # SQLite FTS5, Tree-sitter indexing, secret scanner & local MCP server
├── sandbox-runner/         # Fail-closed OS sandboxes (Seatbelt, bwrap/Landlock, AppContainer)
├── sandbox-windows/        # Windows Job Object & AppContainer primitives
├── hilo-netguard/          # Network policy proxy & Windows WFP service
├── agent-registry/         # Verified ACP agent catalog, profiles & isolated homes
├── agent-gateway/          # Cloud LLM provider adapters
├── model-gateway/          # Local model adapters (Ollama, llama.cpp, OpenAI-compatible HTTP)
├── local-acp-adapter/      # Local ACP bridge binary
├── cloud-service/          # Multi-tenant SSE & static publish service
└── path-util/              # Cross-platform canonical path utilities
```

## License

Hilo is licensed under the [Apache License, Version 2.0](./LICENSE).
