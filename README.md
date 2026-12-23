# DeepSeek Harness — Rust Backend

<img src="docs/assets/icon-rust-edition.png" width="180" alt="DeepSeek Harness: Rust Edition icon — white whale on orange">

DeepSeek Harness is an open-source coding agent and desktop harness originally built on an all-plugin TypeScript/Cordis runtime. This repository is the **Rust rewrite branch**: the desktop runtime, HTTP/WebSocket host, agent loop, DeepSeek provider, native tools, storage, MCP client and extension management are implemented in Rust, while the original web frontend and its 97 shipped browser plugins are preserved as prebuilt upstream artifacts.

> **Status:** active migration, not a complete production release. The original UI boots cleanly against the Rust host, sessions and prompts work, and the core crates are tested. Several advanced subsystems and legacy host-side JavaScript plugin execution remain incomplete. See [FEATURE_PARITY.md](FEATURE_PARITY.md) and [PROGRESS.md](PROGRESS.md) for the exact state.

![Preserved DeepSeek Harness UI served by the Rust backend](docs/assets/rust-ui-home.png)

The Tauri v2 desktop build starts the same Rust backend and renders the same preserved UI in a native WebView2 window (Windows x64, verified locally):

![Tauri desktop window rendering the preserved UI](docs/assets/tauri-desktop.png)

## What is implemented

- **Rust host and desktop runtime**: Axum HTTP server, token/cookie auth, unary RPC, multiplexed WebSocket streams, embedded frontend assets, Tauri v2 desktop shell.
- **Rust Edition app icon**: orange rounded background with a white whale, no label; generated for Windows ICO, macOS ICNS and Linux PNG from the SVG source in `apps/desktop/src-tauri/icons/`.
- **Preserved original frontend**: upstream web shell and all 97 shipped client plugin bundles, unchanged, served from `frontend-dist/`. No Node.js is required at runtime.
- **DeepSeek provider**: native Messages API client with incremental SSE parsing, reasoning deltas/signatures, parallel tool calls, usage and cache accounting, cost calculation, retries and cancellation.
- **Agent engine**: streaming assistant frames, tool loop, session persistence, context compaction, cancellation and multi-turn history reconstruction.
- **Native tools**: `read`, `write`, `edit`, `apply_patch`, `glob`, `grep`, `list_dir`, `pwsh`, `bash`, `web_fetch`, `web_search`, `todo_write`, plus MCP tools.
- **Storage**: upstream JSONL v4 session reading (raw and zstd), Rust v4 zstd writing, settings, credential references and workspace registry.
- **Extensions**: MCP client (stdio, streamable HTTP, legacy SSE), skills discovery, AGENTS.md composition, plugin manifest discovery and enable/disable state.
- **CLI**: `dsh-rs web`, `dsh-rs run "<prompt>"`, `dsh-rs doctor`.

## Supported platforms

| Platform | Architecture | Output |
|---|---|---|
| Windows | x86_64 | NSIS EXE, MSI, `dsh-rs.exe` |
| Linux | x86_64 | AppImage, DEB, `dsh-rs` |
| macOS | ARM64 | DMG, `dsh-rs` |
| macOS | x86_64 | DMG, `dsh-rs` |

Builds are produced by GitHub Actions on native runners. Artifacts are unsigned unless signing credentials are configured; treat them as development builds.

## Quick start

### Run the web host from a release build

```sh
cargo build --release -p dsh-cli
./target/release/dsh-rs web --no-open --port 3080
```

On Windows use `target\release\dsh-rs.exe`. The command prints a tokenized loopback URL. Open it once in a browser to receive the HttpOnly session cookie. The token is never logged by the server beyond this printed entry URL.

### Run the desktop app

```sh
cd apps/desktop/src-tauri
npx --yes @tauri-apps/cli@2 build --bundles nsis,msi   # Windows
npx --yes @tauri-apps/cli@2 build --bundles dmg       # macOS
npx --yes @tauri-apps/cli@2 build --bundles appimage,deb  # Linux
```

The desktop process starts the Rust backend on an ephemeral loopback port, creates the preserved web UI window, and shuts down with the process. A WebView2 runtime is required on Windows; the NSIS installer bootstraps it when missing.

### Headless prompt

```sh
DEEPSEEK_API_KEY=... ./target/release/dsh-rs run "Summarize this repository"
```

Optional flags: `--cwd <path>`, `--profile <name>`, `--home <path>`.

## DeepSeek API configuration

The native provider defaults to:

- Base URL: `https://api.deepseek.com/anthropic` (override with `DEEPSEEK_BASE_URL`)
- API key reference: `DEEPSEEK_API_KEY` (override with `apiKeyEnv` in settings or the profile's `llm-deepseek-api-key` row)
- Model: `deepseek-flash` (override with `DEEPSEEK_MODEL`)
- Reasoning effort: `high` (override with `DEEPSEEK_REASONING_EFFORT`; use `off` to disable thinking)

Key resolution order is the upstream-compatible `$DSH_HOME/.credentials.yaml` `refs` map first, then the process environment. You can set a key through the UI's credential RPC or by editing the credentials file; secrets are never returned by the server.

Check the effective configuration without printing secrets:

```sh
./target/release/dsh-rs doctor
```

Upstream profile `cordis.patch.yml` rows for `agent-default-model` and `llm-deepseek-api-key` are read for model, base URL, reasoning effort, API-key reference and max tokens. The Rust rewrite does **not** overwrite the original profile patch; UI settings writes go to `$DSH_HOME/storages/settings.json`.

## Plugin compatibility

- **Original browser plugins**: all 97 shipped client bundles are served unchanged and boot through the upstream `__DSH_BOOT__` / `__ModuleLoader__` contract. Verified in headless Edge with zero console or network errors.
- **Skills**: `SKILL.md` bundles under `$DSH_HOME/skills`, `.dsh/skills`, and `.agents/skills` are discovered and exposed to the agent's system prompt and `skills/list`.
- **AGENTS.md**: discovered from the harness home and ancestor directories and composed into the system prompt.
- **MCP servers**: configured in `$DSH_HOME/mcp.json` or the profile's `cordis.yml` / `cordis.patch.yml` (`mcp-manager.config.servers`). Tools appear to the model as `mcp__<server>__<tool>`.
- **Legacy host-side Cordis JS/TS plugins**: manifest discovery, enable/disable state and a lazy Node-host client contract exist, but the original Cordis host runtime is **not** embedded or emulated. Such plugins are not yet executable under the Rust host. See [PLUGIN_COMPATIBILITY.md](PLUGIN_COMPATIBILITY.md).

## Development

Prerequisites: Rust stable (1.85+; current toolchain tested with 1.100.1), Node.js 24+ only for the Tauri CLI and artifact validation, and the platform Tauri dependencies. On Linux:

```sh
sudo apt-get install -y libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libgtk-3-dev libsoup-3.0-dev
```

Checks:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
node scripts/verify-frontend.mjs
```

The original upstream TypeScript workspace remains in the repository for reference, but the Rust application does not build or run it. The preserved frontend artifacts are verified by `scripts/verify-frontend.mjs`; their upstream origin and release are recorded in `frontend-dist/UPSTREAM_FRONTEND.txt`.

## Troubleshooting

- **Windows: `cl.exe` / `c1.dll` error D8050 during local Cargo builds** — build from a Visual Studio Developer Command Prompt, or ensure `[profile.dev] debug = 0` (already set in the workspace). Release builds are unaffected.
- **Port already in use** — pass `--port 0` to let the OS choose a free port; the printed URL contains the actual port.
- **401 on the UI or API** — open the tokenized URL printed by `dsh-rs web` again. Cookies are bound to the loopback authority.
- **`MISSING_CREDENTIAL` in a session** — configure a DeepSeek API key as described above, then retry the turn.
- **Missing native folder picker** — the Rust host advertises the in-page browse picker; folder listing and creation are served by the host, so no OS dialog bridge is needed.

## Known limitations

- Live DeepSeek API calls were not exercised in this environment (no key configured); provider tests use local mock servers.
- Other original providers (`opencode-go` / `pi-ai` routes, account sign-in) are not ported.
- Legacy host-side Cordis JS/TS plugins are not yet executable; only browser plugins, skills, MCP servers and manifest-managed extensions work.
- Approval waterfall UI, PTY terminals, subagent orchestration, schedules/automation, computer-use, session v0–v3 migrations and full settings schemas are incomplete.
- Shell tools are confined by path checks and an optional read-only mode, but are not OS-sandboxed in workspace-write mode.
- Upstream workspace `pnpm install` failed on the measurement host with a pnpm symlink stack overflow; upstream TypeScript checks were not run.

## License and attribution

MIT License. Original DeepSeek Harness © DeepSeek AI and contributors. The preserved frontend artifacts originate from the upstream 0.3.0-rc.4 installation (commit `63fc956` per the boot manifest; repository base `9e7a095561`). Third-party notices remain in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). See [MIGRATION.md](MIGRATION.md), [ARCHITECTURE.md](ARCHITECTURE.md) and [BENCHMARKS.md](BENCHMARKS.md).
