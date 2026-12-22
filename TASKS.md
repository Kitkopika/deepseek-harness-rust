# Tasks

Status legend: `[x]` done with evidence, `[~]` partial/in progress, `[ ]` not done.

## Discovery and baseline

- [x] Read repository instructions, architecture, package map and desktop/web entry points.
- [x] Inspect original RPC, WebSocket stream, session v4, credentials, workspace and boot-injection contracts.
- [x] Capture original unary responses and WebSocket baseline frames in a disposable DSH home.
- [x] Measure original web host startup, idle memory, process count and installed size ([docs/BASELINE.md](docs/BASELINE.md)).
- [x] Capture original boot graph and extract preserved frontend artifacts (`frontend-dist/`).

## Rust core and backend

- [x] Cargo workspace and shared core types/errors/paths/config.
- [x] JSONL v4 session store (read raw/zstd, write zstd frames, append-only, atomic metadata).
- [x] Settings, credentials and workspace stores.
- [x] DeepSeek Messages provider with SSE, tool calls, reasoning, usage/cache and retries.
- [x] Native tool registry and built-in file/search/shell/web/todo tools.
- [x] Agent loop with streaming frames, tools, compaction, cancellation and persistence.
- [x] MCP client (stdio, streamable HTTP, legacy SSE) and model tool bridge.
- [x] Skills/AGENTS/plugin manifest discovery and plugin state persistence.
- [x] Headless CLI `dsh-rs run`.
- [~] Legacy Node host runtime for host-side Cordis plugins (contract only).
- [~] Approval UI/waterfall integration (permission preset RPC exists; shell approval gate not wired).

## Desktop and frontend

- [x] Embedded preserved web shell and 97 upstream client plugin bundles.
- [x] Boot injection, combo plugin serving, asset percent-decoding, token/cookie auth.
- [x] P0 unary RPCs and WS streams for shell boot, workspace, session, chat, settings, models, permissions.
- [x] Tauri v2 desktop crate with native Rust backend thread and dynamic loopback window.
- [x] Tauri icon generation and bundle configuration.
- [x] Local Windows installer build (NSIS + MSI) and desktop launch smoke test (WebView2 rendered preserved UI; CDP DOM/screenshot verified).
- [~] Remaining optional plugin RPCs (terminal, jobs, schedule, plugin market, account, remote connection, computer-use).

## Verification and delivery

- [x] Provider, tools, MCP/extensions, storage and agent unit/integration tests.
- [x] Workspace `cargo fmt` and `cargo clippy` pass at last run.
- [x] Full `cargo test --workspace --offline --locked` after final edits: 104 passed.
- [x] `cargo build --workspace --release --offline --locked`; local Tauri release NSIS/MSI build verified.
- [x] Headless Edge boot/chat verification with zero console errors.
- [x] Cross-platform GitHub Actions runs succeeded (CI `51148157278`, Desktop Builds `51148157196`); artifacts uploaded with checksums; Windows and both macOS artifacts downloaded and inspected. Linux artifact inspection found `linuxdeploy*` helper AppImages leaking into upload; collector fixed and follow-up run pending.
- [ ] Final security review and remaining parity audit.
- [~] Documentation final pass and commit/push (initial implementation pushed; CI-evidence follow-up pending).
