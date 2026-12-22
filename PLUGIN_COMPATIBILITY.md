# Plugin Compatibility

## Summary

The Rust rewrite preserves the **browser-side plugin ecosystem** by serving the original 97 shipped client bundles unchanged through the upstream `__DSH_BOOT__` / `__ModuleLoader__` contract. It adds native Rust discovery for skills, AGENTS.md instructions, MCP servers and manifest-based plugins. It does **not** yet run arbitrary host-side Cordis JavaScript/TypeScript plugins: that requires a bundled Node compatibility host and a faithful Cordis loader/runtime, which remains the largest compatibility gap.

## Compatibility matrix

| Plugin type | Original behavior | Rust behavior | Evidence | Status |
|---|---|---|---|---|
| Shipped browser client plugins (97) | Loaded from `/plugins` into Cordis client tree | Same bundles embedded and served at combo/single URLs; original boot graph | Headless Edge boot: 0 console/network errors; `scripts/verify-frontend.mjs` | Verified |
| Third-party browser plugins declaring `dsh.client` | Added to profile composition and boot graph | Can be added by extending `frontend-dist/boot.json` and serving their `client.js`; no automatic profile scanner yet | Boot manifest parser/render tests | In progress |
| Markdown skills (`SKILL.md`) | Skill catalog, slash commands, model exposure | `SkillCatalog` scans `$DSH_HOME/skills`, project `.dsh/skills`, `.agents/skills`; loaded skills added to system prompt and `skills/list` RPC | 9 skill tests; prompt injection code | Verified (backend); UI slash flow not exercised |
| AGENTS.md instructions | Home + ancestor instructions | Home first, then ancestors root→cwd, bounded UTF-8 truncation | 4 instruction tests | Verified |
| MCP servers (stdio) | Managed client instances | `McpClient` stdio JSON-RPC handshake, tools/resources/prompts, cancellation, process cleanup | 4 mock stdio integration tests + protocol tests | Verified (mock) |
| MCP servers (streamable HTTP) | HTTP client | POST JSON-RPC, JSON or SSE responses, session header, DELETE shutdown | 2 mock HTTP tests | Verified (mock) |
| MCP servers (legacy SSE) | Legacy SSE compatibility | GET event stream, endpoint event, same-origin POST, response correlation | 2 mock SSE tests | Verified (mock) |
| MCP → model tools | Registered in tool registry | `AgentEngine::register_mcp_server` registers `mcp__<server>__<tool>` and calls remote tools | Build + unit checks; no live external MCP server run in UI | Implemented |
| MCP resources/prompts in UI | Host/UI surfaces | Client methods exist; no UI RPCs or model-facing prompt/resource injection yet | MCP tests | In progress |
| Prompt-only extensions | Prompt contributions | Not implemented | — | Blocked |
| Executable plugins | Subprocess plugin contract | Manifest discovery only; not launched | Plugin discovery tests | Blocked |
| Host-side Cordis JS/TS plugins (CJS/ESM, Node APIs) | Full Cordis loader and Node runtime | Manifest discovery, enable/disable state, lazy `LegacyNodeHost` line-JSON-RPC contract. No Cordis runtime, SDK host, module resolution or sandbox | 3 plugin tests, 2 legacy-host tests (real Node ping/error/timeout) | Blocked |
| Plugin installation / update / market | `dsh-plugin-manager`, plugin market | List/toggle discovered plugins only; install/remove/update/market not implemented | UI boot has no errors; manager RPCs return empty catalogs | Blocked |
| UI extensions from host plugins | Host contributes slots/services to browser | Original bundled UI plugins work; arbitrary host plugin UI contributions cannot load without the Cordis host runtime | — | Blocked |
| WebAssembly / Rust extensions | Not part of upstream | No stable interface implemented yet | — | Discovered |

## Original browser plugin verification

- Boot graph: 97 entries, 3 batches (1 bootstrap + 2 application combos), release `0.3.0-rc.4` / commit `63fc956` from the upstream installation.
- Artifacts: `frontend-dist/shell` (14 files) + `frontend-dist/plugins` (97 packages, JS chunks and package assets). `frontend-dist/UPSTREAM_FRONTEND.txt` records origin.
- The Rust server injects the same global boot rows and serves combo URLs by concatenating the original per-package `client.js` files. Chunks such as `client.react.js` are served from the same embedded package directory; package assets are percent-decoded before lookup.
- Headless Edge test (1440×900): title `DeepSeek Harness`, default workspace, composer, sidebar and preview notice state all rendered; **0 errors / 0 failed requests**. A prompt was submitted through the preserved composer; the Rust backend created the session and displayed the structured `MISSING_CREDENTIAL` error.
- Screenshots: [home](docs/assets/rust-ui-home.png), [session with missing-key error](docs/assets/rust-ui-session-error.png).

## Native extensions in Rust

### Skills

- Discovery order: project `.dsh/skills` → `.agents/skills` → `$DSH_HOME/skills`.
- Each skill is a directory containing `SKILL.md` with YAML frontmatter (`name` kebab-case, `description`, optional `when_to_use`/`whenToUse`).
- `skills/list` returns name, description, when-to-use, absolute path and `modelInvocable: true`.
- The agent appends an `## Available skills` section with names and descriptions to its system prompt.

### AGENTS.md

`compose_instructions(cwd, home)` loads `$DSH_HOME/AGENTS.md` first and then `AGENTS.md` files from filesystem root to `cwd`, with a 64 KiB default cap and explicit truncation marker. The agent includes this in its stable system sections.

### Plugin manifests and state

`PluginManager` scans `$DSH_HOME/plugins` and `$DSH_HOME/profiles/<profile>/node_modules`, plus workspace `package.json` `dsh.plugins` entries. It infers kind from `dsh.type`/`dsh.kind` or file layout: `CordisJs`, `Skill`, `Prompt`, `McpConfig`, `Executable`. Enable/disable state is persisted atomically in `$DSH_HOME/storages/rust-plugins.json`; original plugin files are never modified.

### MCP configuration

- Rust-native `$DSH_HOME/mcp.json`: `{ "servers": { "name": { "transport": "stdio", "command": "...", "args": [], "env": {}, "cwd": "..." } } }` (also accepts `mcpServers`; HTTP/SSE use `url` and `headers`).
- Upstream profile `cordis.yml` / `cordis.patch.yml`: `id: mcp-manager` with `config.servers`, or a direct server row with `config.serverName`. `enabled: false` and `disabled: true` are honored.
- `${credential:REF}` placeholders are expanded from `$DSH_HOME/.credentials.yaml` refs or environment variables.
- Model-visible tool names are `mcp__<sanitized-server>__<sanitized-tool>`.

### Legacy Node host contract

`LegacyNodeHost` locates Node from an explicit path, `DSH_NODE_EXECUTABLE`, or `PATH`, and lazily spawns `node <host_script>` speaking line-delimited JSON-RPC with per-request timeout, respawn after timeout and shutdown cleanup. It is **not** a Cordis runtime and does not implement module resolution, SDK compatibility, lifecycle events or sandboxing. No Node.js is launched during normal Rust application operation.

## Known gaps and next steps

1. Implement a bundled Node compatibility host (single-purpose process, structured IPC, crash isolation) that can load upstream Cordis host plugins and preserve plugin lifecycle/effects. Until then, host-side JS plugins are release-blocking for full ecosystem parity.
2. Add profile/plugin scanning for third-party browser plugins so they are added to the boot graph without hand-editing `boot.json`.
3. Implement plugin installation/removal/update and market index handling through the Rust plugin manager.
4. Add MCP resource/prompt exposure and live verification against representative external servers.
5. Add WebAssembly/Rust extension interfaces once the legacy compatibility baseline is stable.
