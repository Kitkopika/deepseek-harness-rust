# Migration Guide

## Principles

1. **Do not destroy original data.** The Rust host reads existing `$DSH_HOME` data in place and creates its own settings overlay without rewriting the original profile patch.
2. **Back up before switching.** Copy the entire harness home (`%USERPROFILE%\.dsh` on Windows, `~/.dsh` on Linux/macOS, or `$DSH_HOME`) while the original app is closed.
3. **Keep rollback possible.** The original DeepSeek Harness installation is untouched. To roll back, close the Rust app and reopen the original app against the same harness home.

## Back up

PowerShell:

```powershell
Copy-Item "$env:USERPROFILE\.dsh" "$env:USERPROFILE\.dsh.backup-$(Get-Date -Format yyyyMMdd-HHmmss)" -Recurse
```

POSIX:

```sh
cp -a ~/.dsh ~/.dsh.backup-$(date +%Y%m%d-%H%M%S)
```

The backup contains credentials and session logs; protect it like the original home.

## Existing user data

| Data | Location | Rust behavior |
|---|---|---|
| Sessions | `$DSH_HOME/sessions/<encoded-cwd>/<session-id>/session.v4.jsonl[.zstd]` | Read-only compatibility for v4 logs, raw or zstd. Listed and opened in the preserved UI. Rust-created sessions append `session.v4.jsonl.zstd` with checksummed zstd frames. |
| Workspaces | `$DSH_HOME/storages/workspace.json` | Read and updated in the upstream version-2 document structure. Existing workspaces and session membership are shown; Rust adds default workspace only when none exists. |
| Profile config | `$DSH_HOME/profiles/<profile>/cordis.patch.yml` | Read for `agent-default-model`, `llm-deepseek-api-key`, `mcp-manager` rows and theme defaults. Never rewritten by the Rust host. |
| Settings | `$DSH_HOME/storages/settings.json` | Rust-native overlay for UI/settings and provider defaults. Upstream `settings.yaml` import is not implemented. |
| Credentials | `$DSH_HOME/.credentials.yaml` | `refs` are read for provider/MCP secrets and can be set/unset through the credentials RPC. `records` are preserved when refs are modified. |
| Plugins | `$DSH_HOME/plugins`, profile `node_modules` | Discovered and listed; enable/disable state stored in `$DSH_HOME/storages/rust-plugins.json`. Original plugin files are not modified or deleted. |

### Session compatibility details

- Format v4 header and event envelopes are preserved (`type`, `seq`, `time`, `data`, optional `surfaceOp`, `sourceEventSeqs`, `ignorable`).
- The reader accepts raw `session.v4.jsonl` and compressed `session.v4.jsonl.zstd`; older `session.vN` files are selected by highest version, but **v0–v3 migration is not implemented** and such logs are not guaranteed to render correctly.
- A malformed trailing line is treated as a recoverable torn tail and ignored; a future format version fails closed rather than being silently misread.
- Rust emits the common UI event types: `permission/preset`, `sandbox/mode`, `approval/policy`, `turn/start`, `step/start`, `user/message`, `assistant/message`, `tool/call`, `tool/result`, `session/title`, `model/selection`, `step/end`, `turn/end`.
- **Rollback caveat:** Rust-created sessions use upstream layout and framing, and the framing round-trips through this implementation's tests, but opening a Rust-created session in the original Node app was not verified live. Before rollback, keep the backup; if the original app rejects mixed logs, remove only Rust-created session directories from a copy of the home.

## Configuration compatibility

- Provider selection in an upstream profile patch is read when the provider is DeepSeek Messages-compatible. Routes such as `opencode-go`/`pi-ai` are not implemented; the Rust host defaults to `deepseek-official` and the DeepSeek Messages endpoint unless environment/settings override them.
- Upstream `.credentials.yaml` `refs` values (plain string or `{value: ...}`) are resolved before environment variables.
- Upstream `cordis.patch.yml` rows are parsed as YAML without evaluating `!!js` expressions. Unknown rows are ignored.
- MCP configuration is read from `$DSH_HOME/mcp.json` (`servers` or `mcpServers`) and from profile Cordis rows with `id: mcp-manager` (`config.servers`) or a row carrying `config.serverName`. Supported transports: `stdio`, `streamable-http`/`http`, `sse`. `${credential:REF}` templates in commands, arguments, environment, URLs and headers are expanded from the credential store.
- Settings writes from the preserved UI are stored in `$DSH_HOME/storages/settings.json` under `namespaces`; they do not modify the upstream patch. A future release should optionally mirror validated volatile settings back into the profile patch.

## Plugin compatibility and migration

- Browser plugins are not migrated: the 97 upstream client bundles are preserved and loaded unchanged from `frontend-dist/`.
- Skills, AGENTS.md instructions, MCP servers and manifest-discoverable plugins work as described in [PLUGIN_COMPATIBILITY.md](PLUGIN_COMPATIBILITY.md).
- Host-side Cordis JavaScript/TypeScript plugins are **not yet executable**. Do not remove them from the original home; they remain untouched for a future compatibility host or for rollback to the original app.

## Switching back and forth

- Use separate harness homes for experiments if possible: set `DSH_HOME` to a copied directory before launching `dsh-rs`.
- The original app and Rust app should not write the same home concurrently.
- To roll back: close the Rust app, restore the backup if any Rust writes are unwanted, and launch the original app. No system-level changes are made by the Rust CLI; the Tauri installer can be uninstalled independently.

## Rollback procedure

1. Close the Rust desktop app or stop `dsh-rs web`.
2. If needed, restore the harness-home backup created before migration.
3. Launch the original DeepSeek Harness installation.
4. Verify sessions and workspaces; do not delete the original app or its profile files during evaluation.
