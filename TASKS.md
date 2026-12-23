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
- [x] Rust Edition app icon: orange background, white whale, no label; regenerated ICO/ICNS/PNG and forced rebuild verification in app, NSIS setup and MSI payload.
- [x] Local Windows installer build (NSIS + MSI) and desktop launch smoke test (WebView2 rendered preserved UI; CDP DOM/screenshot verified).
- [x] End-to-end NSIS silent install → launch installed app → WebView2 render check → silent uninstall; MSI administrative extraction verified.
- [~] Remaining optional plugin RPCs (terminal, jobs, schedule, plugin market, account, remote connection, computer-use).

## Verification and delivery

- [x] Provider, tools, MCP/extensions, storage and agent unit/integration tests.
- [x] Workspace `cargo fmt` and `cargo clippy` pass at last run.
- [x] Full `cargo test --workspace --offline --locked` after final edits: 104 passed.
- [x] `cargo build --workspace --release --offline --locked`; local Tauri release NSIS/MSI build verified.
- [x] Headless Edge boot/chat verification with zero console errors.
- [x] Extended benchmark pass: RPC/WS vs original, Edge boot vs original, installed Tauri desktop startup/memory; documented in [BENCHMARKS.md](BENCHMARKS.md).
- [x] Cross-platform GitHub Actions runs succeeded (CI `51148157278`, Desktop Builds `51148157196`); artifacts uploaded with checksums; Windows and both macOS artifacts downloaded and inspected. Linux artifact inspection found `linuxdeploy*` helper AppImages leaking into upload; collector fixed; follow-up runs `51154515152` (CI) and `51154515295` (Desktop Builds, attempt 2) succeeded, and the corrected Linux artifact was inspected (AppImage + DEB + CLI only).
- [ ] Final security review and remaining parity audit.
- [~] Documentation final pass and commit/push (initial implementation and CI evidence pushed; Rust Edition icon + benchmark follow-up pending).
