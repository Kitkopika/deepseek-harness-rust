# DeepSeek Harness Rust Rewrite — Discovery Notes

Upstream: `deepseek-ai/deepseek-harness`, branch `master`, commit `9e7a095561` (version `0.3.0-rc.4`).
Authorized fork: `Kitkopika/deepseek-harness-rust` (origin). Branch: `rust-rewrite`.

## Runtime architecture (original)

- Everything-is-a-plugin Cordis TypeScript runtime. Host and browser halves are separate Cordis trees.
- Browser shell: `apps/web` Vite build. `window.__DSH_BOOT__` + `window.__ModuleLoader__` boot graph loads lazy client plugin bundles from `/plugins`.
- Host transport: HTTP on loopback + token cookie. Unary RPC: `POST /api/<namespace>/<method>` with `{type:"client-request",rpcId,method,payload:{args}}`; response `{type:"server-response",rpcId,result:{ok:true,value}|{ok:false,error}}`.
- Streams: WebSocket `/api/remote.mux`, frames `open/item/end/cancel`; host `item/error/end`. Forwarded events use logical stream `$events` with `ready`, `emit`, `waterfall`, `cancel`.
- DeepSeek adapter speaks Anthropic Messages-compatible protocol at `https://api.deepseek.com/anthropic` (`/v1/messages`), SSE streaming, `output_config.effort`, `x-api-key` or `x-dsh-auth-token`.
- Session persistence: JSONL v4 under `<DSH_HOME>/sessions/<encoded-cwd>/<session-id>/session.v4.jsonl[.zstd]`, append-only, header record `{type:"session",version:4,...}`, events with `seq`, `time`, `type`, `data`.
- Credentials: `<DSH_HOME>/.credentials.yaml`; profile config `<DSH_HOME>/profiles/<profile>/cordis.patch.yml`; workspaces `<DSH_HOME>/storages/workspace.json`.
- 111 client bundles in shipped install (~13.8 MB) and web shell dist (~0.82 MB).

## Rewrite decisions

- Rust workspace owns core, storage, provider, tools, agent, MCP, extensions, compatibility server, CLI and Tauri v2 desktop app.
- Original web frontend and client plugin bundles are preserved as prebuilt artifacts for runtime; Rust server supplies boot graph, `/plugins`, `/api` RPC/streams and static shell.
- No Node.js runtime is required to run the Rust application. A lazy optional compatibility host is only for legacy JS/TS plugins when present.
