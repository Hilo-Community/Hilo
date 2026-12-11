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

## Architecture

[Tauri and Rust](./apps/desktop-tauri) provide the desktop shell and host.
[CodeMirror 6](./packages/editor-cm6) powers the editor, and the
[local context engine](./crates/context-engine) provides workspace search and
code navigation. The [agent orchestrator](./crates/judge-orchestrator) manages
agent sessions and authorizes tool calls.

## License

Hilo is licensed under the [Apache License, Version 2.0](./LICENSE).
