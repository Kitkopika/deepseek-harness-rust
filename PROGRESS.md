# Progress

Last updated: 2026-12-23 (Asia/Bangkok), branch `rust-rewrite`.

## Current phase

Phase 13–18: verification, CI/packaging, documentation and final acceptance review. Core rewrite is implemented and boot-verified; several advanced subsystems remain incomplete and are tracked in [FEATURE_PARITY.md](FEATURE_PARITY.md).

## Completed work

- Repository, protocol, session-format and baseline discovery ([docs/DISCOVERY.md](docs/DISCOVERY.md), [docs/FRONTEND_RPC.md](docs/FRONTEND_RPC.md), [docs/BASELINE.md](docs/BASELINE.md)).
- Rust Cargo workspace: `dsh-core`, `dsh-storage`, `dsh-provider`, `dsh-tools`, `dsh-agent`, `dsh-mcp`, `dsh-extensions`, `dsh-server`, `dsh-cli`, Tauri v2 `dsh-desktop`.
- Native DeepSeek Messages provider with SSE, reasoning, tool calls, usage/cache accounting, retries, timeouts and cancellation.
- Native tool runtime: read/write/edit/apply_patch/glob/grep/list_dir/pwsh/bash/web_fetch/web_search/todo_write with workspace confinement.
- Agent loop with streaming assistant frames, tool execution, persistence, compaction, cancellation and cost/cache-ready usage events.
- Upstream JSONL v4 session reading (raw and zstd), Rust v4 zstd writing, settings/credentials/workspace stores.
- Preserved original web shell and 97 client plugin bundles; Rust boot injection, combo plugin route, token/cookie auth, unary RPC and WebSocket mux.
- Verified in headless Edge: clean UI boot (0 console/network errors), default workspace, session creation, prompt submission and error presentation for missing API key.
- MCP client (stdio, streamable HTTP, legacy SSE) and extension discovery (skills, AGENTS.md, plugin manifests, legacy Node host contract).
- GitHub Actions CI, desktop build matrix and release workflow definitions.
- Pushed `rust-rewrite` at `ee49e309d2`; remote **CI** run `51148157278` succeeded (fmt, dependency metadata, clippy, 104 tests, release workspace build) and **Desktop Builds** run `51148157196` succeeded for all four targets (Windows x64 NSIS+MSI+CLI, Linux x64 AppImage+DEB+CLI, macOS arm64 DMG+CLI, macOS x64 DMG+CLI). Artifacts uploaded for all four targets.
- Downloaded and inspected the Windows and macOS artifacts and checksums. The Linux artifact revealed that Tauri's downloaded `linuxdeploy` helper AppImages were being swept into the uploaded files; `scripts/collect-artifacts.mjs` now excludes `linuxdeploy*`/`appimagetool*`. A follow-up push regenerates the Linux artifact.
- Local Tauri v2 Windows release build produced NSIS (12.61 MiB) and MSI (16.18 MiB) installers; launched `target/release/dsh-desktop.exe`, verified the embedded Rust backend listened on loopback and the WebView2 window rendered the preserved UI (DOM inspected and screenshot captured over WebView2 CDP).
- Rebranded the desktop icon to an orange rounded square with a white whale and no label (SVG + 1024 PNG + generated ICO/ICNS/PNG set); rebuilt NSIS/MSI and verified the embedded icon in the app exe, NSIS setup exe and MSI payload.
- End-to-end installer test: NSIS silent install exit 0 in 1.48 s, installed app launched and rendered the preserved UI over WebView2, NSIS silent uninstall exit 0 in 0.08 s with install dir removed; MSI administrative extraction exit 0 in 1.07 s with payload icon verified. Original Electron installation untouched.

## Remaining work

- Implement or explicitly track remaining parity gaps: legacy host-side Cordis JS plugin runtime, approval waterfall, PTY terminals, subagent orchestration, OS-level shell sandbox, v0–v3 session migrations, other LLM providers, automation/scheduling, computer-use features, and full settings schemas.

## Important architectural decisions

- Original browser UI is preserved as prebuilt upstream artifacts (`frontend-dist/`, 97 plugins) and served by the Rust host; no Node.js is needed at runtime.
- Rust server is transport-compatible with the original `/api` RPC envelope and `/api/remote.mux` WebSocket frames; core UI workflows use the original generated client bindings unchanged.
- Session logs remain in upstream-readable `session.v4.jsonl.zstd` layout; Rust writes concatenated checksummed zstd frames.
- Agent core is independent of Tauri. The server owns a `TurnRunner` seam; CLI and desktop wire `AgentEngine` into it.
- Settings writes go to `$DSH_HOME/storages/settings.json`; upstream profile patches are read, not overwritten.

## Current blockers

- No DeepSeek API key is configured for the rewrite verification home; live API streaming/tool-calling was therefore not tested against the paid endpoint. Provider behavior is verified against local mock servers only.
- Full upstream `pnpm install` failed on this Windows host with `ERR_PNPM_SYMLINK_FAILED` (`Maximum call stack size exceeded`), so the preserved frontend is the upstream prebuilt artifact and its integrity is verified by `scripts/verify-frontend.mjs`; upstream workspace checks were not run.
- Legacy host-side Cordis plugins require a Node compatibility runtime, which is not yet bundled/implemented beyond the lazy host contract.

## Latest successful build

- Local release CLI: `cargo build --release -p dsh-cli --offline` succeeded; `target/release/dsh-rs.exe` = 39.6 MB (41.5 MB decimal).
- Local Tauri desktop build: `npx --yes @tauri-apps/cli@latest build --bundles nsis,msi` succeeded from `apps/desktop/src-tauri`; NSIS 13,218,679 B (12.61 MiB), MSI 16,969,728 B (16.18 MiB). Launch smoke: `dsh-desktop.exe` created its harness home, listened on `127.0.0.1`, spawned WebView2, and rendered the preserved UI; verified over CDP (`docs/assets/tauri-desktop.png`).
- Local `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed before the final small edits.

## Latest successful tests

- `cargo test --workspace --offline --locked`: **104 passed, 0 failed** (agent 4, core 3, extensions 18, MCP 28, provider 29, server 4, storage 1, tools 17).
- `cargo test -p dsh-agent`: 4 passed.
- `cargo test -p dsh-provider`: 29 passed (11 unit + 18 mock-server) per provider module report.
- `cargo test -p dsh-tools`: 17 passed (6 unit + 11 integration) per tools module report.
- `cargo test -p dsh-mcp -p dsh-extensions`: 46 passed per MCP/extensions module report.
- `cargo test -p dsh-core -p dsh-storage`: 4 passed.
- Headless Edge UI verification against Rust server: 0 errors on boot; session prompt path showed expected `MISSING_CREDENTIAL` error and persisted session.
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --offline --locked -- -D warnings` passed after final edits.
- `cargo build --workspace --release --offline --locked` passed; local Windows artifacts collected with SHA-256 checksums.
- Tauri desktop launch verified: `dsh-desktop.exe` rendered preserved UI in WebView2, backend listened on loopback; CDP DOM inspection and screenshot succeeded (`docs/assets/tauri-desktop.png`).
- Extended benchmarks recorded in [BENCHMARKS.md](BENCHMARKS.md): unary RPC + WebSocket latency vs original, Edge boot to composer vs original (Rust 1,291.8 ms median vs 1,358.5 ms), installed Tauri desktop startup 1,983.3 ms cold / 1,715.3 ms warm and 526.8 MiB cold full process-tree working set.
- GitHub Actions: CI run `51148157278` = `success`; Desktop Builds run `51148157196` = `success` (all four matrix jobs). See https://github.com/Kitkopika/deepseek-harness-rust/actions/runs/51148157278 and https://github.com/Kitkopika/deepseek-harness-rust/actions/runs/51148157196.
- Follow-up push (docs + Linux artifact filter + settings namespace guard) is verified by its own CI/Desktop Builds runs recorded in the final report.

## Current Git state

- Branch: `rust-rewrite` (created from upstream master at `9e7a095561`).
- Latest pushed baseline before this pass: `2e11df5a8f` (`fix: exclude Linux bundle helper tools from artifacts; record verified CI and desktop results`). The Rust Edition icon, installer verification and extended benchmark documentation are in the follow-up commit recorded in the final report.

## Exact next implementation task

Push the documentation/CI-evidence follow-up commit, verify its workflow runs, and hand off with the remaining parity gaps and risks listed in FEATURE_PARITY.md.
