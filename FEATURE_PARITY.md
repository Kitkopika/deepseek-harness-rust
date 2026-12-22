# Feature Parity

Status vocabulary: **Discovered**, **In progress**, **Implemented**, **Verified**, **Blocked**, **Regression**. “Verified” requires executed evidence recorded in this repository or in the final report. Mock-server verification is marked separately from live-provider verification.

| Feature | Original implementation | Rust implementation | Test / evidence | Status |
|---|---|---|---|---|
| Preserved browser shell and visual design | React/Vite shell in `apps/web` | Embedded prebuilt upstream shell, unchanged | Headless Edge against Rust server: 0 console/network errors; [screenshot](docs/assets/rust-ui-home.png) | Verified |
| Shipped browser plugin roster | 97 `dsh.client` bundles from Cordis boot graph | Same 97 bundles, boot manifest and combo serving | `scripts/verify-frontend.mjs`; headless Edge boot; `boot` unit tests | Verified |
| Token/cookie auth and loopback fence | `dsh-host-authentication-token` + connection auth | Per-process token, HttpOnly cookie, Bearer/`x-dsh-token`; `/api` and `/open-in-app` gated | Server auth test; manual token/cookie flow in Edge | Verified |
| Unary RPC envelope | `/api/<ns>/<method>` Typert gateway | Same envelope and argument extraction for P0/P1 endpoints | Server RPC test; preserved UI boot and session flow | Verified |
| WebSocket stream mux | `/api/remote.mux` multiplexed logical streams | Axum WebSocket mux with `open/item/end/cancel` and host `item/error/end` | Captured baseline frames; UI `$events`, `session/control`, `workspace/follow`, `session/follow` live in Edge | Verified |
| Workspace registry and default workspace | `dsh-workspace`, workspace controller | `dsh-storage::WorkspaceStore` + Rust RPCs | Rust home workspace doc inspected; Edge shows default workspace | Verified |
| Session list, create, state, events, follow | `dsh-api-session-controller` | Rust session controller over JSONL v4 store | Edge created session; `session/list` shows it; agent tests verify event log | Verified |
| Prompt submission and failure presentation | Session prompt + agent loop | Rust `session/prompt` → `TurnRunner` → `AgentEngine` | Edge prompt without key shows `MISSING_CREDENTIAL`; agent tests cover tool loop and errors | Verified |
| Session rename, model selection, fork | Session commands | Implemented RPCs and event append/fork | Unit/build checks only | Implemented |
| Session search | Session query SQLite FTS | Simple literal scan of session events (bounded) | Not exercised in UI | In progress |
| Session v4 JSONL read (raw/zstd) | `dsh-session-persistence-jsonl` | `SessionStore` reader, highest generation, torn-tail tolerance | Storage round-trip test; original session directory structure inspected | Verified |
| Session v4 zstd write | Checksummed zstd frames | Header + per-event checksummed zstd frames, fsync append | Storage test reloads; original-app cross-read not tested | Implemented |
| Session format v0–v3 migration | Upstream migration chain | Not implemented | — | Blocked |
| Projection values | Host session projections | Required UI projection fields computed from log | Edge renders session list, title, permissions, token usage shape; fields with defaults | Implemented |
| DeepSeek Messages API request/translation | `dsh-llm-deepseek` | Native Rust translation for system, messages, images, tools, tool results, reasoning | 29 provider tests (mock server) | Verified (mock) |
| DeepSeek streaming SSE | Upstream SSE parser/transport | Incremental Rust SSE decoder and event translation | Fragmented SSE/UTF-8 tests; mock streaming tests | Verified (mock) |
| DeepSeek reasoning + signature replay | Thinking blocks/signature | Reasoning delta + signature carrier; stored and replayed when signed | Provider mock tests; agent reasoning-signature test | Verified (mock) |
| DeepSeek tool calling (parallel) | Tool call assembly | Indexed tool calls with argument fragments, validation | Provider mock tests; agent write-tool loop test | Verified (mock) |
| DeepSeek live API calls | Paid DeepSeek endpoint | Same request path | **Not run** — no key configured in verification home | Blocked (credentials) |
| Retry/backoff/cancellation | Upstream retry transport | Pre-header retries, Retry-After, jitter, idle timeout, drop cancellation | Provider mock tests; agent cancellation test | Verified (mock) |
| Usage/cache/cost accounting | Token meter and cache accounting | `Usage` (inclusive input, cache read/write, reasoning), pricing and hit-rate functions | Core unit tests; provider usage mock tests | Verified |
| Prefix-cache-friendly prompt assembly | Deterministic prompt/prefix strategy | Stable system sections, deterministic tool order, append-only history | Code review; not measured against provider cache | Implemented |
| Context budgeting and compaction | Compaction subsystem | Deterministic whole-turn trimming with explicit summary marker | Agent compaction test | Implemented |
| Other providers (`pi-ai`, account, OpenCode routes) | Multiple provider packages | Only native DeepSeek Messages adapter | — | Blocked |
| Agent loop | `dsh-agent-loop` | Rust event-sourced loop, streaming frames, tool loop, cancellation | 4 agent tests; Edge prompt error path | Verified (core loop, mock model) |
| Live assistant stream to UI | Assistant stream accumulator/frames | Revisioned start/chunk/end frames from Rust agent | Agent test checks revisions/chunks; not yet observed with live API in Edge | Implemented |
| Subagent orchestration | Subagent service/tools | Not implemented | — | Blocked |
| Native file tools (read/write/edit/apply_patch) | `dsh-tool-fs`, `tool-str-replace-editor` | Rust tools with path confinement, atomic writes, patch validation/rollback | 17 tool tests incl. traversal, rollback | Verified |
| Glob/grep/list_dir | Filesystem search tools | `ignore` + `globset` + `regex`, bounded results | Tool tests | Verified |
| Shell tools (pwsh/bash) | `dsh-shell`, local/sandbox providers | Tokio process, timeout, cancellation, secret scrub, process-tree kill | Tool tests (timeout/cancel/scrub) | Verified |
| OS-level shell sandbox | Landlock/seccomp/Windows sandbox | Not implemented; path checks only for file tools | — | Blocked |
| Web fetch | `dsh-web` fetch providers | Reqwest GET with scheme/size/timeout checks | Tool tests with local server | Verified |
| Web search | Search provider plugins | DuckDuckGo HTML parser/request | Parser unit test; live search not tested | In progress |
| Todos / plan UI | Todo/plan packages | `todo_write` tool; projection fields present | Tool tests; plan UI not exercised | In progress |
| Permission presets | Permission presets plugin | Catalog, set RPC, event append, settings mode | Edge shows “Workspace Write”; set RPC not UI-tested | Implemented |
| Approval prompts/waterfall | `approval/request` waterfall | Not wired to tool execution; shell runs under policy without UI ask | — | Blocked |
| Settings UI/forms | `dsh-settings` with schema forms | 4 core namespaces embedded (general/account/models/theme), read/write RPCs | Edge onboarding suppressed and no settings errors; full settings pages not tested | In progress |
| Credentials management | Credentials store/UI | `.credentials.yaml` refs read/write, masked describe, records listing | Provider missing-key path; credentials RPC not UI-tested | Implemented |
| PTY terminal | `dsh-terminal`, local PTY | Not implemented | — | Blocked |
| MCP client | `dsh-mcp-client` | Rust stdio, streamable HTTP, legacy SSE client | 28 MCP tests incl. mock stdio and HTTP/SSE servers | Verified (mock servers) |
| MCP → model tools | MCP tool bridge | `mcp__<server>__<tool>` registration from config | Build/unit checks; not yet exercised with live external MCP server in Edge | Implemented |
| Skills | Skill catalog/loaders | `SkillCatalog` discovery/loading, system prompt listing, `skills/list` | Extensions tests | Verified (discovery/prompt); UI not exercised |
| AGENTS.md instructions | Instruction loader | Home + ancestor discovery and stable composition | Extensions tests | Verified |
| Browser/UI plugin compatibility | 97 client bundles | Served unchanged | Headless Edge boot, 0 errors | Verified |
| Legacy host-side Cordis JS/TS plugins | Node Cordis loader/plugin manager | Manifest discovery + enable state + lazy Node-host client contract only; no Cordis runtime | Extensions plugin/legacy-node tests; no real plugin execution | Blocked |
| Plugin manager UI/install/update | `dsh-plugin-manager`, market | Read/list/toggle RPCs over discovered manifests; install/update/market not implemented | Plugin tests for state persistence | In progress |
| Scheduled automation | Schedule subsystem | RPC catalog empty; no scheduler | — | Blocked |
| Jobs/background processes | Job controller | Empty stream/read-only endpoint; no job runtime | — | Blocked |
| Workspace file browser | Workspace files controller | list/read/stat/search RPCs over session workspace root | Build checks; not exercised in UI | In progress |
| Directory picker | Native/browse picker plugins | Browse backend: list with home/crumbs/hidden + create directory; advertised `browse` | Directory list/create code; not yet exercised in Edge picker | Implemented |
| Open-in-app integration | Host open-in-app route | `/open-in-app/apps` returns empty list (no OS app launching) | Edge boot has no error | In progress |
| Computer use / CUA | CUA plugins and helper | Not implemented | — | Blocked |
| Remote connection / account sign-in | Remote connection and DeepSeek account plugins | Signed-out stubs; no pairing/account sign-in | UI boot no errors | Blocked |
| Automatic updates | Electron updater | Not implemented; release workflow publishes artifacts | — | Blocked |
| Tauri desktop shell | Electron main process | Tauri v2 app starts Rust backend and opens loopback window | `cargo check -p dsh-desktop`; local NSIS/MSI build; launched `dsh-desktop.exe`, backend listened on loopback and WebView2 rendered the preserved UI (CDP DOM + [screenshot](docs/assets/tauri-desktop.png)) | Verified (Windows x64 local) |
| Cross-platform CI packaging | Electron builder workflows | `.github/workflows/{ci,build,release}.yml` for Windows/Linux/macOS | CI run `51148157278` success; Desktop Builds run `51148157196` success on all four targets; artifacts uploaded with checksums | Verified (builds); release tag workflow not run |
| Data migration / backup docs | Upgrade guides/migrations | [MIGRATION.md](MIGRATION.md), backup/rollback procedure | Documentation review | Implemented |
