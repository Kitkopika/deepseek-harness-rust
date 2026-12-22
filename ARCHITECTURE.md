# Architecture

## Overview

The Rust rewrite keeps the original browser application as the UI and replaces the host process, agent engine, model transport, tools, storage, MCP client and extension management with native Rust. The core is UI-independent: the CLI and Tauri desktop app embed the same `dsh-server` and `dsh-agent` crates.

```text
┌───────────────────────────── Tauri v2 window / browser ─────────────────────────────┐
│  Preserved upstream web shell + 97 client plugin bundles (frontend-dist/, embedded) │
└───────────────────────────────┬──────────────────────────────────────────────────────┘
                                │ loopback HTTP + WebSocket (token cookie)
┌───────────────────────────────▼──────────────────────────────────────────────────────┐
│ crates/dsh-server                                                                     │
│  auth · embedded assets/boot injection · unary RPC · /api/remote.mux stream mux       │
└───────┬───────────────────────┬──────────────────────────┬────────────────────────────┘
        │ TurnRunner            │                         │
┌───────▼──────────┐   ┌────────▼─────────┐      ┌────────▼────────────────────────────┐
│ dsh-agent        │   │ dsh-storage      │      │ dsh-extensions / dsh-mcp            │
│ loop, context,   │   │ sessions v4 JSONL│      │ skills, AGENTS.md, plugins, MCP     │
│ compaction, tools│   │ settings, creds  │      │ stdio / HTTP / legacy SSE           │
└───┬──────────┬───┘   │ workspaces       │      └─────────────────────────────────────┘
    │          │       └──────────────────┘
┌───▼──────┐ ┌─▼──────────┐
│ provider │ │ dsh-tools  │
│ DeepSeek │ │ fs, search,│
│ Messages │ │ shell, web │
└──────────┘ └────────────┘
```

## Cargo workspace

| Crate / app | Responsibility |
|---|---|
| `crates/dsh-core` | Shared types, content blocks, usage/pricing, stream events, config, paths, error vocabulary, event bus. |
| `crates/dsh-storage` | Upstream-compatible JSONL v4 sessions (raw/zstd), settings, `.credentials.yaml` refs, workspace registry, atomic writes. |
| `crates/dsh-provider` | `LanguageModel` trait and native DeepSeek Messages API adapter: SSE decoder, request translation, retries, usage/cache, cancellation. |
| `crates/dsh-tools` | `Tool`/`ToolRegistry`, guarded built-ins for files, patch, search, shell, web fetch/search and todos. |
| `crates/dsh-agent` | Agent loop, system prompt assembly, history reconstruction, streaming frames, tool loop, compaction, MCP tool registration, cancellation. |
| `crates/dsh-mcp` | JSON-RPC MCP client with stdio, streamable HTTP and legacy SSE transports; MCP tool conversion; config loader. |
| `crates/dsh-extensions` | Skill discovery/loading, AGENTS.md composition, plugin manifest discovery and persisted enablement, lazy legacy Node host contract. |
| `crates/dsh-server` | Axum host: embedded frontend, boot HTML injection, auth, `/api` RPC, WebSocket stream mux, workspace/session/settings/plugin endpoints. |
| `crates/dsh-cli` | `dsh-rs web`, `run`, `doctor`. |
| `apps/desktop/src-tauri` | Tauri v2 shell; starts the same Rust backend and opens a loopback webview window. |
| `frontend-dist/` | Preserved upstream frontend: shell + 97 client bundles + boot manifest. Embedded into binaries via `include_dir!`. |

## Frontend integration

The original browser application expects a host-injected boot graph:

1. `GET /` with a valid session cookie returns the preserved `shell/index.html` with `<base href="./">`, theme/style rows, the `__ModuleLoader__` queue facade, preloads for application batches, the bootstrap `client-modules` script, `__DSH_BOOT__`, `__DSH_DIRECTORY_PICKER_BACKEND__` (`browse`), `__DSH_REMOTE_ACCESS__` (owner baseline) and the boot-ready resolver.
2. `GET /plugins/??<pkg>/client.js,...&rev=...` concatenates the requested embedded client bundles; individual `/plugins/<pkg>/client.js` and chunk/asset paths are also served. Percent-encoded asset paths are decoded before embedded lookup.
3. The browser kernel creates the original Cordis client plugin tree. All 97 shipped plugins are loaded unchanged; no React or UI code was rewritten.

Authentication uses a per-process random token printed in the launch URL. `GET /?token=...` sets an HttpOnly, SameSite=Strict cookie and redirects to `./`. `/api/*` and `/open-in-app/*` require the cookie or a Bearer/`x-dsh-token` header. Static shell/plugin assets are anonymous, matching upstream.

## Wire protocol

- **Unary RPC**: `POST /api/<namespace>/<method>` with `{ "type":"client-request", "rpcId", "method", "payload":{"args":{...}} }`. Successful calls return HTTP 200 with `{ "type":"server-response", "rpcId", "result":{"ok":true,"value":...} }`; business failures also return HTTP 200 with `{ "ok":false, "error":{"code","message","details"} }`. Unknown endpoints return HTTP 404; missing auth returns 401.
- **Streams**: WebSocket `/api/remote.mux`. Client frames are `open`/`item`/`end`/`cancel`; host frames are `item`/`error`/`end`. Implemented streams include `$events`, `session/control`, `workspace/follow`, `session/follow`, `session/observeEvent`, `session/observeState`, `session/observeProjections`, `remoteAccess/follow`, `sessionStatus/follow`, `account/watch`, `connectorAccounts/watch`, `deviceHub/presence`, `pluginEvents/follow` and `job/list`.
- **Forwarded events**: `$events` sends `ready` with a client id and host home, then `emit` frames for `api-session/added/status/activity/error` and other allowlisted events.
- **Assistant streaming**: `session/follow` starts with a snapshot containing `header`, `projections`, `cursor`, `records`, `hasMore` and `assistantStream:{revision}`. Live attempts send revisioned `assistant-stream` frames (`start`, dense `chunk` sequence, `end` with committed event type/seq or abandoned).

Captured original wire examples and the full endpoint map are in [docs/FRONTEND_RPC.md](docs/FRONTEND_RPC.md).

## Agent engine

`dsh-agent::AgentEngine` executes a turn as an event-sourced loop:

1. Register cancellation, append `turn/start`, append `user/message`, and create a fallback `session/title` for new sessions.
2. For each step: append `step/start`, compose system sections (persona, AGENTS.md, skills), reconstruct messages from durable session events, compact old groups if over budget, and call the provider with deterministic tool definitions.
3. Stream reasoning/text/tool-call deltas as live assistant frames and collect the final blocks.
4. Append `assistant/message` with content blocks and usage, emit the committed `end` frame, then append `tool/call` and `tool/result` events while executing tools under the configured policy and cancellation token.
5. Continue until no tool calls, or terminate with `turn/end` reason `completed`, `max-tokens`, `aborted` (cancellation) or `error` with a stable provider/tool code.

History reconstruction reads only durable events. Provider-side tool pairing is preserved; consecutive tool results are merged by the provider translation layer. Compaction drops whole oldest user-turn groups and inserts an explicit summary marker, preserving the current prompt and all tool pairing. Reasoning blocks store and replay provider signatures when supplied.

## Provider

`dsh-provider::DeepSeekProvider` speaks the Anthropic-Messages-compatible DeepSeek endpoint. It translates system sections, merged same-role messages, tool results as `tool_result` blocks, tool definitions and reasoning effort (`off` disables thinking; `low`/`high`/`max` map to `output_config.effort`). Streaming SSE events are decoded incrementally across arbitrary byte chunks and partial UTF-8. The adapter retries only before a 2xx response header (429/5xx/connect/timeouts with backoff and jitter, `Retry-After`), never after streaming has begun. Missing credentials fail before network I/O. Errors are structured `DshError::Provider { code, message }` values and never include keys or headers.

Usage keeps provider-reported input (inclusive of cache read/write), output, cache-read, cache-write and reasoning tokens. `Pricing::cost_usd` computes fresh/cache-read/cache-write/output components; `Usage::cache_hit_rate` uses `cache_read / input * 100` and returns `None` for zero input. These are local calculations over provider-reported counts, not provider billing statements.

## Tools and permissions

`ToolPolicy` carries permission mode (`read-only`, `workspace-write`, `danger-full-access`), approval policy, read/output limits, command timeout and network permission. File tools resolve paths against the session `cwd`, canonicalize the deepest existing ancestor, and reject traversal or symlink escapes outside workspace roots in read-only/workspace-write modes. Writes are atomic; `apply_patch` validates all hunks before staging and supports rollback. Shell tools strip secret environment variables, enforce timeouts/cancellation and kill process trees.

Known boundary: shell commands in `workspace-write` are not OS-sandboxed (no Landlock/seccomp/Windows job-object confinement yet). Approval-required UI prompts are not wired; permission preset selection is persisted and exposed through the API. See [FEATURE_PARITY.md](FEATURE_PARITY.md).

## Storage and migration

Sessions live under `$DSH_HOME/sessions/<encoded-cwd>/<session-id>/session.v4.jsonl.zstd`, matching upstream. The reader accepts raw or zstd JSONL and ignores a malformed torn tail with a warning; future versions fail closed. Rust writes a header frame and one checksummed zstd frame per appended event, fsyncing each append. Settings live in `$DSH_HOME/storages/settings.json`; upstream `.credentials.yaml` and `storages/workspace.json` are read and written in compatible structures. Atomic replacement uses a sibling temp file, fsync and rename.

## Extensions and MCP

`dsh-mcp::McpClient` supports newline-delimited stdio JSON-RPC, streamable HTTP (JSON or SSE responses with session headers) and legacy SSE. `AgentEngine::register_configured_mcp` reads `$DSH_HOME/mcp.json` and profile Cordis rows, expands `${credential:REF}` values, connects servers, and registers discovered tools as `mcp__<server>__<tool>`. Extension discovery covers skills, AGENTS.md, plugin manifests and persisted enablement. Host-side legacy Cordis JavaScript execution remains a documented gap.

## Security boundaries

- Loopback bind by default; token/cookie authentication on `/api`, `/open-in-app` and the index; HttpOnly/SameSite cookie.
- No API key is included in wire DTOs, logs, errors, session events or frontend state.
- Model output and tool arguments are untrusted JSON validated by the tool layer; filesystem mutations are confined by path checks in workspace modes.
- Tauri capabilities are minimal (`core:default`, single `main` window); the window loads only the loopback backend URL.
- Remaining risks and missing controls are tracked in [FEATURE_PARITY.md](FEATURE_PARITY.md) and the final report.
