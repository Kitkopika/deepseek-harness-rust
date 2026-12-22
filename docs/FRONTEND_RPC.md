# Frontend RPC compatibility map

Read-only analysis of the preserved upstream frontend (`0.3.0-rc.4`, graph rev `715c79c68c82`) against the original Host at `http://127.0.0.1:3999` (temp `DSH_HOME=.local/original-home`) and repository source. Everything here is for the Rust compatibility server.

Conventions: **[C]** = captured live from the reference Host (files under `.local/rpc-samples/`); **[S]** = derived from source or the test-runtime default-response table. No mutation was issued to the reference Host. Samples are sanitized (`<HOME>`, `<WORKSPACE>`, `<USER>`); the launch token and auth cookie are never recorded.

Primary evidence files:

- `.local/rpc-samples/endpoint-table.tsv` and `endpoint-descriptors.json` — 172 endpoints + wire-arg names extracted from the shipped `dsh-api-remotes/client.js` descriptors (authoritative bundle, not hand-written).
- `.local/rpc-samples/unary/*.response.json` — 24 curl captures (requests alongside).
- `.local/rpc-samples/ws-frames.ndjson`, `ws-boot-extra.ndjson` — raw WebSocket frame captures.
- `.local/rpc-samples/root.from-server.html` — `GET /` (SHA-256 `C3AE9CE1…E360`, byte-identical to `.local/original-index.html`).
- `packages/test-support/client-runtime/src/assembly/remote-default-responses.ts` — source list of every endpoint the web assembly calls to boot/render with no sessions, no workspaces, default settings; it names the caller plugin.
- `packages/api/gateway/src/stream-protocol.ts`, `packages/api/session-controller/src/types.ts`, `packages/api/workspace-controller/src/types.ts`, `packages/api/settings-controller/src/types.ts`, `packages/api/remotes/src/remote-events.ts`.

## 1. Transport and auth

### Unary RPC

`POST /api/<namespace>/<method>`, `Content-Type: application/json`, session cookie attached. Body:

```json
{"type":"client-request","rpcId":"<uuid>","method":"session/list","payload":{"args":{"_request":{}}}}
```

Known endpoint always answers HTTP 200, including business failures:

```json
{"type":"server-response","rpcId":"<same rpcId>","result":{"ok":true,"value":{}}}
{"type":"server-response","rpcId":"<same rpcId>","result":{"ok":false,"error":{"code":"session/not-found","message":"session \"missing-sample-session\" not found","details":{"sessionId":"missing-sample-session"}}}}
```

- `rpcId` is client-minted and echoed unchanged. `payload` is exactly `{"args":{...}}`; `args` keys are the descriptor's **wire field names**, not positional arrays. **[C]** missing field: `{"ok":false,"error":{"code":"gateway/arguments-invalid","message":"typert gateway: session/list: args fields do not match the descriptor: missing \"_request\"","details":{"endpoint":"session/list"}}}`. Unexpected extra keys fail the same way. Optional args are omitted by the generated client when `undefined` (`packages/api/gateway/src/client/index.ts` L534-541).
- **Void results carry no `value` key**: return `{"type":"server-response","rpcId":"...","result":{"ok":true}}` (for example `deviceHub/reportBrowserDetails`; the test table writes this as `ok(undefined)`). Do not send `"value":null` for void unless its type says `null`.
- Unauthenticated request (**[C]**, `curl` without `-b .local/cookies.txt`): HTTP **401**, header `cache-control: no-store`, body text `unauthorized` (only 12 bytes). Auth applies before routing, so an unknown path without a cookie is also 401.
- Authenticated unknown endpoint (**[C]**): HTTP **404**, body text `not found` (9 bytes). It is not an RPC envelope.
- Other non-2xx (**[S]**): the client carrier throws `transport failure for /api/<endpoint>: HTTP <status>`; the generated Remote method catches it and resolves `{ok:false,error:{code:'gateway/internal',message:'client api: <endpoint> failed: transport failure for /api/<endpoint>: HTTP <status>',details:{}}}`. No call rejects to UI code for an HTTP-layer failure.
- Missing session behavior differs by method: `session/state`, `session/events`, `skills/list`, `commands/list` answer `session/not-found`; `session/projections` answers `{"ok":true,"value":null}` (**[C]**).

### Cookie and origin checks

- `.local/cookies.txt` is a Netscape cookie jar. Auth cookie name is randomized (`dsh-auth-…`) and `HttpOnly`; in the file the domain line starts `#HttpOnly_127.0.0.1` and must be parsed with that prefix stripped, then split on tabs: `name = cols[5]`, `value = cols[6]`.
- Browser `fetch`/`WebSocket` sends the cookie automatically. A non-browser WS client passes it explicitly. Working Node 26 code:

```js
const ws = new WebSocket('ws://127.0.0.1:3999/api/remote.mux', {
  headers: { Cookie: '<name>=<value>', Origin: 'http://127.0.0.1:3999' },
})
```

- The Host trust check (`packages/client/connection/src/api-request-trust.ts`) requires a loopback/trusted `Host`; if `Origin` is present it must have the same authority as `Host`; `sec-fetch-site: cross-site` is refused; absent `Origin` is accepted (that is why plain `curl` works). Rust should enforce loopback + same-origin if Origin is supplied, and require the session cookie on `/api/*`, WS upgrade, and `/` (the dist root).
- The original launch log contains `?token=…`; that token is a credential and is not reproduced here. It sets the cookie; the cookie is sufficient for both HTTP and WS.

## 2. WebSocket `/api/remote.mux`

One WS carries all Remote streams for a page. Text frames are JSON. **[C]** working sequence:

Client → Host:

```json
{"type":"open","streamId":"control-1","endpoint":"session/control","payload":{"args":{}}}
{"type":"cancel","streamId":"control-1"}
```

Host → Client:

```json
{"type":"item","streamId":"control-1","value":{"type":"baseline","value":{"projections":{}}}}
{"type":"end","streamId":"control-1"}
{"type":"error","streamId":"unknown-1","error":{"code":"gateway/invocation-unavailable","message":"typert gateway: nope/nope: no active Remote method exports this endpoint","details":{"endpoint":"nope/nope"}}}
```

- `streamId` is minted by the client; echo it. Up to 7 streams were opened concurrently on one capture socket and all worked.
- `payload` is `{"args":{…}}` for Remote streams; an endpoint with no parameters takes `{"args":{}}` (captured for all P0 streams).
- Client can also send `{"type":"item","streamId":"…","value":…}` (uplink) and `{"type":"end","streamId":"…"}` (half-close). Not needed for read boot.
- **Keep stream open after the baseline.** The client never closes an SSR snapshot stream. Client dispose sends `cancel` (captured code path; `stream-client.ts`). If the socket drops the client retries streams periodically. A server `{"type":"error"}` or a normal `{"type":"end"}` is terminal (no reconnect) (`remote-stream.ts`): all P0 stream endpoints should keep emitting or stay quiet after the baseline, never `end`.
- Reference answers chunked WS frames in one WS message per logical item. JSON only.

### `$events` and forwarded events

Open: `{"type":"open","streamId":"events-1","endpoint":"$events","payload":{"args":{}}}`. **[C]** first frame (redacted):

```json
{"type":"item","streamId":"events-1","value":{"type":"ready","clientId":"de8c697e-618f-4b06-a17c-ed889fa2e5af","host":{"home":"<HOME>"}}}
```

After `ready`, Host items are `{"type":"emit","event":"<name>","args":[…]}` or `{"type":"waterfall","event":"<name>","eventId":"…","agentId":"…","request":{…}}`, and `{"type":"cancel","eventId":"…"}` cancels a pending waterfall (`stream-protocol.ts`). The client answers a waterfall with a unary POST:

```
POST /api/$events/result
{"type":"client-request","rpcId":"…","method":"$events/result","payload":{"args":{"clientId":"…","eventId":"…","outcome":{"kind":"next"}}}}
```

`outcome` is `{kind:'result', value?}` (value omitted for undefined), `{kind:'next'}`, or `{kind:'rejected', error:{name,message,code?,details?}}`. This endpoint returns a normal RPC envelope (void success). Source: `packages/api/gateway/src/client/remote-events.ts` L207-233. `$events` args must be exactly `{}`; any other field fails with `gateway/arguments-invalid`.

Forwarded names (`packages/api/remotes/src/remote-events.ts`): `agent-preset/selected`, `approval/request` (waterfall), `api-session/added|removed|status|activity|error`, `commands/change`, `deepseek-account/session-expired|model-sign-in-required`, `credentials/record-updated|reference-updated`, `goal/activation-changed`, `cordis/request-run|request-run-resolved|dynamic-package|dynamic-retract|inspect-query|inspect-query-resolved`, `llm/adapters-updated|models-updated`, `permission-presets/catalog-changed`, `plugin-manager/changed|install-log|install-state|update-state`, `plugin-market/changed`, `settings/document-updated`, `schedule/changed`, `user-questions/request` (waterfall), `web/providers-changed`. No live emit was observed on the empty temp home; only `ready` is captured.

Minimal Rust for live sidebar updates: emit `api-session/added` with a `SessionSummary` on create, `api-session/removed` with the id on delete, `api-session/status` with `(sessionId, running:boolean)`, `api-session/activity` with `(sessionId, updatedAt)`. `settings/document-updated` args are `(ns, revision)`.

## 3. Boot HTML and static routes

`GET /` with the auth cookie returns exactly `.local/original-index.html` (**[C]**, 51,442 bytes, SHA-256 above). `frontend-dist/shell/index.html` is the raw 855-byte Vite shell; injections are added at the start of `<head>` and `<body>` by `renderIndexInjections`, and `frontend-static` then prepends `<base href="./">` immediately after `<head>`.

Order in the served index (**[C]**, byte offsets in `.local/original-index.html`):

1. `<base href="./">` (offset 41) — required so `assets/...`, `plugins/...`, `./manifest.webmanifest` resolve.
2. Inline boot style `<style>:root{color-scheme:light}body{…--dsh-boot-bg…}</style>` (offset 57; avoids white flash; optional functionally).
3. `globalThis["__DSH_CONTACT_CONFIG__"] = {…}` (offset 274; optional).
4. Queue script (offset 512) defining `window.__ModuleLoader__ = { mode:"queue", pendingQueue, load(registration), create(options) }`. It queues every plugin `load()` until `@deepseek-ai/dsh-client-modules/client.js` registration is present; `create()` throws `client-modules: HTML did not preload @deepseek-ai/dsh-client-modules/client.js` if the bootstrap bundle is missing. Must appear before any plugin script.
5. Two `<link rel="preload" as="script" href="plugins/??…&rev=…">` rows for the two application batches (optional hints; failing preloads are non-fatal).
6. Bootstrap script: `<script src="plugins/??@deepseek-ai/dsh-client-modules/client.js&rev=8bd93b35c061"></script>` (offset 6452).
7. Inline `globalThis["__DSH_BOOT__"] = <graph JSON>` (offset 6556; 43,215 chars). **Required.**
8. `globalThis["__DSH_DIRECTORY_PICKER_BACKEND__"]` (offset 49810; captured value `{"kind":"native"}`; tells the browser which picker backend exists). The Rust server may emit `{"kind":"browse"}` only if it implements the browse picker methods.
9. `globalThis["__DSH_REMOTE_ACCESS__"]` (offset 49893; captured value `{"type":"baseline","owner":true}`). This is the owner access baseline before `remoteAccess/follow` connects; emit it for the authenticated owner.
10. Original shell `<meta charset…>`, title, `<script type="module" crossorigin src="./assets/index-DhwETCdw.js"></script>`, stylesheet `./assets/index-B-Ft6Qw2.css`.
11. `<body>` then theme boot script (offset 50748) then `<script>(globalThis.__DSH_BOOT_READY__ ??= Promise.withResolvers()).resolve()</script>` (offset 51331), then original `<div id="root"></div>`.

`__DSH_BOOT_READY__` is the gate: the entry (`apps/web/src/main.ts`, desktop path) awaits the deferred before reading injected state; servers that render rows synchronously resolve it after the body rows, before the client entry runs. In the web page it is created and resolved by the same tail statement. Escape `<` as `\u003c` inside inline JSON (`packages/host/webserver/src/injections.ts`). The queue script exists only to buffer `window.__ModuleLoader__.load()` calls from plugin scripts loaded before the module system starts.

Boot graph:

- What the reference serves is `.local/original-boot.json` (inline in the index; also captured in `pluginEvents/follow`), **not** `frontend-dist/boot.json`. Top-level keys: `rev`, `release:{version,commit}`, `entries:97`, `batches:3`.
- Entry: `{id:"@deepseek-ai/dsh-client-…", url:"plugins/??@deepseek-ai/…/client.js&rev=<rev>", rev:"<rev>", inject?:["<plugin id>",…], immediately?:true, config?:{…}}`. `immediately` marks the 14 stage-one modules; `inject` is informational for client-modules ordering.
- Batch: `{phase:"bootstrap"|"application", url:"plugins/??<comma-separated client.js specifiers>&rev=<rev>", rev, entries:["<ids>"]}`. There is 1 bootstrap batch (`dsh-client-modules`) and 2 application batches (58 and 38 entries). The head carries two preload links in total (one per application batch).
- `frontend-dist/boot.json` keeps the same batches but rewrites `entries[].url` to individual files `plugins/@deepseek-ai/<pkg>/client.js?rev=<rev>`; that is why it is smaller/different. The reference returns 404 for those individual URLs, `/boot.json`, and `/plugins/boot.json` (**[C]**); only `/plugins/??…` works.

Recommended Rust static routes:

- `GET /plugins/??<ids>&rev=<rev>` → split the `??` list on `,`, read `frontend-dist/plugins/<specifier>` (e.g. `@deepseek-ai/dsh-client-modules/client.js`), join in order (optionally with `;\n`); respond `200 text/javascript; charset=utf-8`, `cache-control: public, max-age=31536000, immutable`. This is how the original serves it: the captured bootstrap combo (40,867 bytes) equals the local `frontend-dist/plugins/@deepseek-ai/dsh-client-modules/client.js` with only `//# sourceMappingURL=client.js.map` rewritten to `//# sourceMappingURL=??@deepseek-ai/dsh-client-modules/client.js.map&rev=…` plus a trailing newline. Each file is a self-registering `window.__ModuleLoader__.load({id, factory})` call, so concatenation registers all plugins. Source-map rewriting is optional for the rewrite.
- Alternative: serve `frontend-dist/boot.json` and rewrite the bootstrap `<script src>` to `plugins/@deepseek-ai/dsh-client-modules/client.js?rev=8bd93b35c061`; the module loader tries `batch.url` (combo) first and falls back to `entry.url`, so per-entry files work after a failed combo attempt. This is noisier; implementing the combo route is simpler and matches the original.
- `GET /assets/*` → `frontend-dist/shell/assets/*` (`content-type` by extension; original returned `cache-control: no-cache` + weak etag for `/assets/index-DhwETCdw.js`). `GET /` (authenticated) → index HTML. `GET /plugins/...` without `??` → 404 is acceptable.
- Request order matters: `<base>`, queue script, bootstrap `<script src>`, `__DSH_BOOT__` inline, then module entry. The original has one bootstrap script tag before the big inline boot graph script.

## 4. P0 — boot-critical calls (no sessions, empty workspaces)

Source of truth for "what is called on boot": `remote-default-responses.ts` (comment above each row names the plugin). Live captures confirm the subset exercised against the empty reference home. For all of these an HTTP 404/401 becomes a `gateway/internal` failure; for the stream endpoints a WS `error` frame is terminal and a socket failure is retried.

| Endpoint | Wire args | Minimal success value | Caller / live evidence |
|---|---|---|---|
| `session/list` | `{"_request":{}}` (`_request.cursor?:string`) | `{"items":[]}` then `SessionSummary[]` | session-controller `handleConnected()`; **[C]** `unary/session-list.response.json` |
| `session/control` (WS stream) | `{}` | `{"type":"baseline","value":{"projections":{}}}` then open | session-controller client `apply`; **[C]** |
| `workspace/follow` (WS stream) | `{}` | `{"type":"baseline","value":{"items":[],"archivedSessionIds":[],"pinnedSessionIds":[]}}` then open | workspace-controller client `apply`; **[C]** |
| `workspace/initializeDefault` | `{}` | `{"ok":true}` (no value/undefined) or value `{"workspace":WorkspaceView}` | ui-workspace `restoreSelection` when no workspaces+sessions; **[S]** (mutating; not called) |
| `remoteAccess/follow` (WS stream) | `{}` | `{"type":"baseline","owner":true}` then open | api-remote-access `mountAccess`; **[C]** |
| `sessionStatus/follow` (WS stream) | `{}` | `{"type":"baseline","items":[]}` then open | ui-session-status `installReading`; **[C]** |
| `$events` (WS stream) | `{}` | `{"type":"ready","clientId":"<uuid>","host":{"home":"<string>"}}` then open | api-gateway client; **[C]** |
| `settings/describe` | `{}` | captured full value (33 namespaces); minimal accepted `{"writable":true,"hasDocument":false,"namespaces":[]}` | ui-settings mirror at apply + `connection/reset` (2 calls); **[C]** full body in `unary/settings-describe.response.json` |
| `models/catalog` | `{}` | `{"default":{"provider":"deepseek-official","model":"deepseek-flash"},"routableProviders":[],"groups":[],"failures":[]}` | ui-model-selection resolver; **[C]** |
| `agentPresets/list` | `{}` | `{"presets":[{"id":"standard","order":1,"isDefault":true},…]}` (empty list accepted) | ui-agent-preset; **[C]** |
| `permissionPresets/catalog` | `{}` | `{"options":[{"value":"read-only","name":"read-only"},…],"defaultOptions":[…],"defaultPreset":"workspace-write"}` (minimal `{"options":[]}` accepted) | ui-permission-presets directory; **[C]** |
| `credentials/describe` | `{"refs":["DEEPSEEK_API_KEY",…]}` | `{"DEEPSEEK_API_KEY":{"configured":false,"writable":true},…}`; `{}` for `refs:[]` | ui-settings-web-search at boot; **[C]** |
| `web/listProviders` | `{}` | `{"search":[{"id":…,"description":{…}}, …],"fetch":[…]}`; minimal `{"search":[],"fetch":[]}` accepted | ui-settings-web-search pages; **[C]** (5 KB) |
| `remoteConnection/status` | `{"id":null}` | `{"url":"http://127.0.0.1:3999","availability":"unreachable-host","loginUrlAllowed":true,"ticket":"none","pollIntervalMs":1000}` | client-remote-connection settings section; **[C]** |
| `remoteConnection/loginUrl` | `{}` | string URL (owner-only token link) or error `remote-connection/token-unavailable`; don't log the URL | settings panel only; **[S]** |
| `deviceHub/presence` (WS stream) | `{}` | `{"hostId":"<uuid>","recognition":"browser-profile"}` (first item; stays open) | device-hub client; **[C]** |
| `deviceHub/reportBrowserDetails` | `{"details":{"platform"?:string,"platformVersion"?:string,"model"?:string,"desktopModeIPad"?:true,"browser"?:{"name":string,"version"?:string}}}` | `{"ok":true}` (void; no `value`) | device-hub presence; **[S]**; failure only logs a warning |
| `pluginEvents/follow` (WS stream) | `{}` | `{"type":"baseline","graph":<same graph as __DSH_BOOT__>}` then open | client-hmr; **[C]** (`ws-boot-extra.ndjson`) |
| `account/watch` (WS stream) | `{}` | `{"type":"snapshot","state":{"status":"signed-out","attempt":null,"links":{"usageUrl":"https://platform.deepseek.com/usage","topUpUrl":"https://platform.deepseek.com/top_up"}}}` | ui-settings-account; **[C]** |
| `connectorAccounts/watch` (WS stream) | `{}` | `{"accounts":[]}` | ui-connector-account; **[C]** |
| `pluginInventory/list` | `{}` | real captured list of 445 KB; minimal `{"entries":[]}` accepted | cua plugin; **[C]** |
| `dynamicCordisRunner/inventory` | `{}` | `[]` | ui-cordis; **[C]** |
| `dynamicCordisRunner/syncInspectManifest` | `{"providers":[…]}` | `null` (value) | cordis-client-runner; **[S]**, default table says `ok(null)`; shape of providers not needed by Rust |

`productAnalytics/*` appears in the test-runtime table but its plugin is absent from the preserved 97-entry graph; live `productAnalytics/watchPolicy` returned `gateway/invocation-unavailable`, so ignore it. `account/getProfile|getBalance|getNotifications|getNotificationContent` (`ok(null)`) and `account/reportNotificationEvent` (`ok(true)`) are only called after a stored account grant (signed-in), so signed-out boot does not need them. `terminal/watch` and `connectorAccounts/watch` are in the full roster table; `connectorAccounts/watch` is in this graph, `terminal/watch` is only opened when a terminal UI is displayed for a Session.

### Captured boot-stream baselines (verbatim, `ws-frames.ndjson` / `ws-boot-extra.ndjson`)

```json
{"type":"item","streamId":"events-1","value":{"type":"ready","clientId":"de8c697e-618f-4b06-a17c-ed889fa2e5af","host":{"home":"<HOME>"}}}
{"type":"item","streamId":"control-1","value":{"type":"baseline","value":{"projections":{}}}}
{"type":"item","streamId":"access-1","value":{"type":"baseline","owner":true}}
{"type":"item","streamId":"workspace-1","value":{"type":"baseline","value":{"items":[],"archivedSessionIds":[],"pinnedSessionIds":[]}}}
{"type":"item","streamId":"status-1","value":{"type":"baseline","items":[]}}
{"type":"item","streamId":"account-watch","value":{"type":"snapshot","state":{"status":"signed-out","attempt":null,"links":{"usageUrl":"https://platform.deepseek.com/usage","topUpUrl":"https://platform.deepseek.com/top_up"}}}}
{"type":"item","streamId":"connector-watch","value":{"accounts":[]}}
{"type":"item","streamId":"device-presence","value":{"hostId":"3959033c-22a2-47bd-89a7-a19375e8e88e","recognition":"browser-profile"}}
```

Error/404 effects for boot calls:

- `session/list` error (or HTTP failure) leaves the Session list in error (`manager` listError); sidebar shows its list failure, boot still renders and retries on a later Host generation.
- Stream endpoint missing/business error → WS `error` frame → UI logs and drops that feature (for example `[session-controller] control stream failed`); no baseline, no automatic reconnect. Socket failure instead retries automatically with backoff.
- `settings/describe` failure leaves the settings mirror error; `models/catalog` failure leaves model selectors in error; `agentPresets/list` failure leaves the preset chip empty; `credentials/describe` failure leaves credential cards in error. None blocks shell render.
- HTTP 404 for a unary call becomes `gateway/internal` as above; HTTP 404 for the WS route itself causes endless retry by the stream clients.

## 5. P0 — opening/rendering a Session, chat and workspace mutations

All shapes below are **[S]** from the TypeScript wire types (`packages/api/session-controller/src/types.ts`, `workspace-controller/src/types.ts`) unless marked **[C]**; none of these mutating/needs-session calls was issued live.

### Core shared types

```ts
SessionSummary = { sessionId: string, updatedAt: number, running: boolean, blank: boolean, agentAvailable: boolean,
  parentSessionId?: string, origin?: JsonValue, cwd?: string, formatStatus?: 'current'|'migration-required',
  projections?: { kind: 'cached'|'sequenced', asOfSeq: number, values: Record<string, JsonValue> } }
WorkspaceView = { workspaceId: string, path: string, title: string, sessionIds: string[], createdAt: string /* ISO */, updatedAt: string /* ISO */ }
SessionWireEvent = { type: string, seq: number, time: number, data: JsonValue, ignorable?: true, sourceEventSeqs?: JsonValue, surfaceOp?: JsonValue }
SessionWireHeader = { version: number, id: string, createdAt: number, cwd?: string, parentSession?: string, isSeeded: boolean, origin?: JsonValue, delegationDepth?: number, agentPreset?: string }
SessionAddress = { kind:'session', sessionId: string } | { kind:'subagent', parentSessionId: string, childSessionId: string, mode:'one-shot'|'continuable'|'unknown' }
```

### `session/follow` (WS stream) — first stream opened when a Session is displayed

Args (from `transport.ts` L213):

```json
{"request":{"address":{"kind":"session","sessionId":"<id>"},"activate":true,"assistantStream":true,"maxMessages":120,"turnWindow":{"minMessages":1,"minTurns":1}}}
```

`maxMessages` / `turnWindow` are the repair/page request; the client normally sends only `address`, `activate:true`, `assistantStream:true` at open. `activate:true` permits background Agent resume; a passive reader omits it.

First item (**required when `assistantStream:true`**):

```json
{"type":"snapshot","header":{…SessionWireHeader…},"cursor":17,"records":[{"type":"event","event":{…SessionWireEvent…}}],"hasMore":false,"projections":{"asOfSeq":17,"values":{}},"assistantStream":{"revision":0}}
```

Then zero or more items:

```json
{"type":"event","event":{"type":"user/message","seq":18,"time":1766000000000,"data":{…}}}
{"type":"assistant-stream","frame":{"type":"start","attemptId":"…","revision":1,"startedAfterSeq":18,"turn":1,"step":1}}
```

`assistantStream` baseline is `{revision:number, activeAttempt?:{attemptId,startedAfterSeq,turn,step,nextIndex,stream:JsonValue[]}}`. Frame types are `start` / `chunk` / `end`; `revision` increments by exactly 1 per frame (client checks `expected = previous + 1`), and `end.outcome` is `{kind:'committed',eventType:'assistant/message'|'assistant/attempt',seq}` or `{kind:'abandoned'}`. Omitting `assistantStream` from the snapshot while it was requested throws `gateway/internal` in the client (`transport.ts` L218-225). If Rust does not stream live assistant chunks, still send `"assistantStream":{"revision":0}` and never emit `assistant-stream` frames.

Minimal working Rust implementation: snapshot `records` = stored wire events; `cursor` = last seq; `hasMore:false`; `header` = Session header; `projections:{asOfSeq:cursor, values:{}}`; `assistantStream:{revision:0}`. Append later events as `event` frames. Literal request example was captured only in the missing-session case; missing session replies on the same stream with a **terminal** error frame:

```json
{"type":"error","streamId":"follow-missing","error":{"code":"session/not-found","message":"session \"missing-sample-session\" not found","details":{"sessionId":"missing-sample-session"}}}
```

### `session/events` (unary page)

Args `{"request":{"address":SessionAddress,"throughSeq"?:number,"beforeSeq"?:number,"maxMessages"?:number,"turnWindow"?:{"minMessages":number,"minTurns":number}}}`. Result `{"records":[{"type":"event","event":SessionWireEvent}],"hasMore":boolean,"cursor":number}`. Missing session → `session/not-found` (**[C]**). Used for backwards history pages/gap repair.

### `session/projections` (unary)

Args `{"request":{"sessionId":"<id>"}}`. Result `{"kind":"sequenced","asOfSeq":number,"values":Record<string,JsonValue>}` or `{"kind":"migration-required","values":{…}}` or `null`. Missing session returns `{"ok":true,"value":null}` (**[C]**); `session/list` summary projections are optional.

### Chat / session mutations

| Endpoint | args (`payload.args`) | success value |
|---|---|---|
| `session/create` | `{"request":{"workspaceId"?:string,"cwd"?:string,"sessionId"?:string,"agentPreset"?:string}}` (`workspaceId` exclusive with `cwd`; all optional) | `{"sessionId":"<id>","agentPreset"?:string}` |
| `session/prompt` | `{"request":{"requestId":"<client-minted>","sessionId":"<id>","mode":"queue"\|"steer","content":[{"type":"text","text":"…"}\|{"type":"image","mediaType":"image/png"\|"image/jpeg"\|"image/webp"\|"image/gif","data":"<base64>","name"?:string}\|{"type":"file","receiptId":"…"}],"clientTimeZone"?:string}}` | `{"accepted":true}`; bad whitespace-only content → `gateway/bad-request`; bad time zone → `session/invalid-time-zone` |
| `session/cancel` | `{"request":{"sessionId":"<id>"}}` | `{"accepted":true}` |
| `session/rename` | `{"request":{"sessionId":"<id>","title":"…"}}` | `{"title":"…","seq":number}` |
| `session/updateQueue` | `{"request":{"sessionId":"<id>","itemId":"<messageId>","action":{"kind":"edit","content":TextBlock[]}\|{"kind":"remove"}\|{"kind":"steer"}}}` | `{"accepted":true}` |
| `session/selectModel` | `{"request":{"sessionId":"<id>","provider":"…","model":"…","reasoningEffort"?:string}}` | `{"selected":{"provider":"…","model":"…","reasoningEffort"?:string}}` |
| `session/fork` | `{"request":{"sessionId":"<id>","atSeq"?:number,"allowMigration"?:boolean}}` | `{"sessionId":"<new-id>"}` |
| `session/search` | `{"request":{"query":"…"}}` | `{"items":[{"sessionId":"…","snippet":"…"}],"hasMore":boolean}` (limit 20; snippet ≤240 code points) |
| `session/wait` | `{"request":{"sessionId":"<id>","timeoutMs"?:number,"afterSeq"?:number,"maxMessages"?:number}}` | `{"reason":"idle"\|"input-required"\|"timeout","state":SessionState,"output":{"records":…,"truncated":boolean}}` |
| `session/state` | `{"request":{"sessionId":"<id>"}}` | `{"cursor":number,"active":boolean,"running":boolean,"queue":QueuedItem[]\|null,"pendingInput":("approval"\|"question"\|"other")[]}`; missing session `session/not-found` **[C]** |
| `session/attachment` | `{"request":{"sessionId":"<id>","attachment":ImageAttachmentRef}}` | `{"attachment":ImageAttachmentRef,"data":"<base64>"}` |

Stream variants under the same namespace (not needed for the first render but referenced by client types): `session/observeEvent`, `session/observeState`, `session/observeProjections`, `session/page` (alias of events paging in the bundle table). Keep them unimplemented until needed (`gateway/invocation-unavailable` / 404 is acceptable for unused ones).

### Workspace / sidebar mutations

| Endpoint | args | success value |
|---|---|---|
| `workspace/create` | `{"request":{"path":"/abs/dir"}}` | `{"workspace":WorkspaceView,"created":boolean}` |
| `workspace/rename` | `{"request":{"workspaceId":"…","title":"…"}}` | `{"workspace":WorkspaceView}` |
| `workspace/delete` | `{"request":{"workspaceId":"…"}}` | `{"deleted":true}` |
| `workspace/insertBefore` | `{"request":{"workspaceId":"…","beforeWorkspaceId"?:string}}` | `{"workspaceIds":string[]}` |
| `workspace/insertSessionBefore` | `{"request":{"workspaceId":"…","sessionId":"…","beforeSessionId"?:string}}` | `{"workspace":WorkspaceView}` |
| `workspace/archiveSession` | `{"request":{"sessionId":"…","stopActivity"?:boolean}}` | `{"archivedSessionIds":string[]}` (active work without `stopActivity` → `workspace/session-active`) |
| `workspace/unarchiveSession` | `{"request":{"sessionId":"…"}}` | `{"archivedSessionIds":string[]}` |
| `workspace/archiveAllSessions` | `{"request":{"workspaceId":"…"}}` | `{"archivedSessionIds":string[],"newlyArchivedSessionIds":string[]}` |
| `workspace/pinSession` / `workspace/unpinSession` | `{"request":{"sessionId":"…"}}` | `{"pinnedSessionIds":string[]}` |
| `workspace/follow` increments | stream items after baseline | `{"type":"replace","value":WorkspaceBaseline}`, `{"type":"upsert","workspace":WorkspaceView}`, `{"type":"remove","workspaceId":"…"}`, `{"type":"order","workspaceIds":string[]}`, `{"type":"archived","archivedSessionIds":string[]}`, `{"type":"pinned","pinnedSessionIds":string[]}` |

Directory picker (workspace chooser; P0 only if Rust wants the in-app chooser instead of native): `directoryPicker/list` args `{"path":string}` (source accepts `path: string | undefined`; captured with a path on the reference and native backend gave `{"ok":false,"error":{"code":"directory-picker/unavailable","message":"directoryPicker.list needs the browse capability; the composed picker serves \"native\"","details":{"capability":"native"}}}`), `directoryPicker/pick` args `{}` → `string|null`, `directoryPicker/createDirectory` args `{"path":string,"name":string}` → `string`. If Rust advertises `{"kind":"native"}` in `__DSH_DIRECTORY_PICKER_BACKEND__`, the chooser button calls `directoryPicker/pick`; without OS dialog support either return `null` (treated as cancel) or advertise browse and implement list/createDirectory.

### How sidebar/workspace selection starts

`ui-workspace` reconciles `workspaces.list` and `sessions.list`, then when both are empty it calls `workspace/initializeDefault`. Returning no value → selection stays empty → the UI shows the "Choose workspace" chooser. Returning a `WorkspaceView` (and emitting it in `workspace/follow`, or letting the client upsert it from the response) makes `ui-workspace` connect the workspace and call `session/create` for a blank session. That is why an empty-home reference needs `workspace/follow` baseline plus `workspace/initializeDefault` to reach chat. No live capture exists for `initializeDefault` because it writes state.

The "new chat" button also calls `session/create` with `{workspaceId}`; after create the client merges the blank row optimistically and subscribes `session/follow` when the session is selected.

## 6. P1 — settings, models, approvals and account

Unary reads/writes all share the envelope above.

Settings (namespace `settings`):

| Endpoint | args | result |
|---|---|---|
| `settings/describe` | `{}` | `{"writable":boolean,"hasDocument":boolean,"namespaces":[{"ns","autoGenerate","schema":JsonValue,"value":JsonValue,"base"?:JsonValue,"user"?:JsonValue,"applies":"live","secrets":[{"path":string[],"set":boolean}],"revision":number}]}` — **[C]** full 48 KB body in `unary/settings-describe.response.json` (33 namespaces; e.g. `ui-theme` has `schema:{uid,refs}`, `value:{preference:"system",fontSize:14,…}`, `revision:0`; `web-search-deepseek` has `secrets:[{"path":["apiKey"],"set":false}]`). For boot only, the empty-namespaces fallback in §4 is accepted. |
| `settings/update` | `{"ns":string,"patch":JsonValue,"expectedRevision"?:number}` (client omits `expectedRevision` when undefined) | updated `SettingsNamespaceView` |
| `settings/replace` | `{"ns":string,"section":JsonValue,"expectedRevision"?:number}` | updated `SettingsNamespaceView` |
| `settings/mutate` | `{"ns":string,"ops":[{"op":"set","path":string[],"value":JsonValue}\|{"op":"unset","path":string[]}],"expectedRevision"?:number}` | updated `SettingsNamespaceView` |

Write failures: `settings/conflict` (stale revision), `settings/rejected` (unregistered/invalid/read-only/storage), `gateway/bad-request`. `settings/openSettingsDocument` args `{}` → `{"opened":true}` or error. Forward `settings/document-updated` with `[ns, revision]` args so open forms refresh.

Models (namespace `models`):

- `models/catalog` args `{}` → captured `{"default":{"provider":"deepseek-official","model":"deepseek-flash"},"routableProviders":[],"groups":[],"failures":[]}`. `groups` = `[{id,name,models:[{id,name,description?,reasoning?:{efforts:[{id,name,description?}],defaultEffort?},badge?}]}]`; `failures` = `[{id,name,message}]`; `routableProviders` = provider ids with ≥1 model. `default` is `{provider,model,reasoningEffort?}`. For a usable model picker the Rust server should populate `groups`/`routableProviders`; an empty catalog still lets the shell boot (reference temp home showed empty because no API key).
- `models/initializeDefaultModel` args `{}` → void success (may error `models/provider-models-unavailable`).
- `llm/listProviders` args `{}` → **[C]** `[{"id":"deepseek-official","name":"DeepSeek API"},{"id":"deepseek-account","name":"DeepSeek Account"}]`.
- `llm/listConfigurableProviders` args `{}` → **[C]** 11 KB list of configurable provider descriptors (`unary/llm-listConfigurableProviders.response.json`).
- `llm/discoverModels` args `{"settingsNs":string,"request":JsonValue}` → discovery result; only settings-models UI.
- `credentials/describe` args `{"refs":string[]}` → `{[ref]:{configured:boolean,writable:boolean, …}}`; **[C]** `{}` and `{"DEEPSEEK_API_KEY":{"configured":false,"writable":true}}`. `credentials/set` args `{"ref":string,"value":string}` → void; `credentials/unset` args `{"ref":string}` → void. Never return secret values.

Permissions/presets:

- `permissionPresets/catalog` args `{}` → captured value in §4. `permissionPresets/set` args `{"request":{"sessionId":string,"preset":string}}` → `PermissionSelection`; unknown preset is refused. `permission-presets/catalog-changed` forwarded event invalidates UI.

Approvals and questions (P1):

- Approval is a Host→Client **waterfall** on `$events`: `{"type":"waterfall","event":"approval/request","eventId":"…","agentId":"<sessionId>","request":{"toolName":string,"callId"?:string,"reason"?:string,"displayReason"?:Record<string,string>}}` (the Host removes `agent` and `signal` before transport; see `stream-protocol.ts` `projectRemoteEventRequest`). The approval UI answers via `/api/$events/result` args `{clientId,eventId,outcome:{kind:'result',value:'allowed-once'|'rejected'|'cancelled'|'unavailable'}}`; `{kind:'next'}` delegates. The Host's `approval/request` waterfall returns `ApprovalOutcome` (`packages/interaction/user-approval/src/types.ts`). The Client UI matches the event by `agentId` and displays `request`.
- User questions: same waterfall transport on `user-questions/request`; the answer may come through the waterfall result or the unary `userQuestions/answer` (`{agentId,callId,answer}`); related `userQuestions/attachWait` (stream `{agentId,callId}`), `userQuestions/holdTimeout` (`{agentId,id}`), `userQuestions/watchTimeout` (stream `{agentId,id}`). See `packages/interaction/user-questions/src/types.ts`.
- Account (P1 settings/sidebar): `account/watch` stream already captured; `account/getState` args `{}`; `account/getProfile|getBalance|getNotifications` args `{"client":…}`; `account/getNotificationContent` args `{"id":…,"client":…}`; `account/reportNotificationEvent` args `{"id":…,"event":…,"client":…}`; `account/startSignIn` args `{"client":…,"callbackOrigin":…,"loginSource":…}`; `account/cancelSignIn` args `{"attemptId":…}`; `account/signOut` args `{"client":…}`; `account/watchExpiry` is a stream. For a signed-out minimal server, the `account/watch` snapshot is enough; the others can return `gateway/invocation-unavailable`/404 without blocking boot (the default-response table also accepts `ok(null)` for the read rows and `ok(true)` for `reportNotificationEvent`).

## 7. P2 — remaining namespaces (inventory)

All 172 descriptor endpoints are in `.local/rpc-samples/endpoint-table.tsv` with exact wire args and result type symbol. Grouped from that table:

- `commands`: `execute` (`agentId,line,submittedAttachments`), `list` (`agentId`; **[C]** missing session → `session/not-found`).
- `skills`: `list` (`request:{sessionId}`; **[C]** missing → `session/not-found`).
- `jobs`: `follow` (stream `request`), `list` (stream `request`), `kill` (`request`).
- `subagents`: `interruptByUser` (`childSessionId`), `prompt` (`request`), `selectModelByUser` (`request`); `session/attachment` etc. above.
- `terminal`: `attach` (stream `agentId,id`), `watch` (stream `sessionId`), `retain` (stream `sessionId,id`), `create` (`agentId,request`), `environment`/`shells`/`list`/`close`/`rename`/`handBack`.
- `workspaceFiles`: `list` (`workspaceFileScopeId,path`), `read` (`…,range`), `readBytes` (`…,options`), `stat` (`…,path`), `search` (`…,request`), `changes` (stream `workspaceFileScopeId,path`); `desktopFiles`: `applications` (`request`), `canOpen` (`{}`), `open` (`request`).
- `fileUploads/upload` (`agentId,request`), `fileReferences/list` (`agentId,query`), `sessionReferenceResolver/candidates` (`agentId,query`), `messageFeedback` (`list|put|delete`, `request`), `sessionFeedback/record` (`request`), `toolResults/watch` (stream `request`), `actionCards/act` (`agentId,cardId,verb,payload`), `pluginRecommendations/describe` (`agentId,cardId`).
- `goals`: `get` (`agentId`), `create|edit|pause|resume|complete|clear` (`agentId`, `request`/`ref`); `schedule`: `catalog` (`{}`), `list|view|history|run|create|edit` (`request`), `deliveryLimits` (`{}`), `deleteInactive` (`{}`); `agentTeams/setEnabled` (`agentId,enabled`); `sessionStatus/mark` (`sessionId,action`).
- `agentPresets`: `list`, `composed` (`agentId`), `read` (`agentPreset`), `select` (`agentId,agentPreset`).
- `pluginManager`: `listPlugins` (`{}`; **[C]** 326 KB), `listBundles` (`options`; **[C]** 612 KB), `listVersionExemptions` (`{}`), `listVersions` (`name,options`), `inspect` (`spec,options`), `readBundleDetail` (`name,language,options`), `registries` (`{}`), `installBundle` (`spec,options`), `updateBundle` (`name,version,options`), `removeBundle` (`name`), `setBundleEnabled` (`name,enabled`), `setPluginEnabled` (`id,enabled`), `setVersionExemption` (`packageVersion,runtimeVersion,enabled,acceptRisk`), `cancelInstall`/`waitForInstall` (`requestId`), `pluginRegistryProbe/fastest` (`{}`); `pluginInventory/list` already covered; `pluginMarket`: `listIndexes`, `search`, `readEntryDetail`, `setIndexes`; `pluginRecommendations/describe`.
- `dynamicCordisRunner`: `getClientCode`, `inventory`, `invoke`, `reportClientGuardFailure`, `reportRenderFailure`, `resolveInspectQuery`, `resolveRequestRun`, `runHostHalf`, `settleUserRun`, `stopFromPanel`, `syncInspectManifest`, `undefineFromPanel` (exact args in TSV).
- `officeKit`: `generation` (`{}`), `render` (`workspaceFileScopeId,path,priority`); `schedule`: see above; `mcpManager`: `probe` (`name`), `restart` (`name`), `watch` (stream `{}`); `connectorAccounts`: `start` (`key,operation`), `cancel` (`key,id`), `watch` (stream).
- `llm`: listed in P1; `web/listProviders` in P0; `productAnalytics/enabled|report|watchPolicy` (not mounted in this graph); `userQuestions/*` in P1.

Non-`api-remotes` namespaces present in the preserved graph and reached over the same `/api` + mux transport (their descriptors live in the owning client bundles): `$events`, `$events/result`, `remoteAccess/follow`, `remoteConnection/status|loginUrl|create|cancel|pairingRequests|decidePairing` (only first two needed), `deviceHub/presence|reportBrowserDetails|list|reportRecognition|registerSource|…` (see `packages/host/device-hub/src/index.ts`), `pluginEvents/follow`, and `account/*`/`productAnalytics/*` from their own packages. For the boot minimum, only the rows in §4 matter; return HTTP 404 for the rest (client turns it into `gateway/internal` or a terminal stream error without crashing the shell).

## 8. Error / 404 behavior quick reference

| Situation | Server result | Client effect |
|---|---|---|
| Unknown unary endpoint | HTTP 404 `not found` | generated method → `{ok:false,error:{code:'gateway/internal',message:'client api: <ep> failed: transport failure for /api/<ep>: HTTP 404'}}` |
| Missing/expired cookie | HTTP 401 `unauthorized`, `cache-control:no-store` | same transport failure on every call; SSE/WS also 401/not upgraded |
| Known unary business error | HTTP 200 `{ok:false,error:{code,message,details}}` | caller receives `{ok:false,error}`; most boot callers render an error/absent feature and continue |
| Missing required/extra args | HTTP 200 `{ok:false,error:{code:'gateway/arguments-invalid',message:'typert gateway: <ep>: args fields do not match the descriptor: missing "…"',details:{endpoint:'<ep>'}}}` | caller receives `{ok:false,error}` |
| WS unknown endpoint | `{"type":"error","streamId":…,"error":{"code":"gateway/invocation-unavailable","message":"typert gateway: <ep>: no active Remote method exports this endpoint","details":{"endpoint":"<ep>"}}}` | stream iterator throws `RemoteError` → terminal for that stream (no reconnect) |
| WS business error (e.g. missing session on `session/follow`) | WS `error` frame `{code:'session/not-found',message:'session "<id>" not found',details:{sessionId}}` | terminal for that stream; UI shows session load failure |
| WS stream sends `end` | `{"type":"end","streamId":…}` | snapshot stream treats as terminal failure; do not end long-lived P0 streams after baseline |
| WS socket closes/fails/never upgrades | TCP/WS failure | `gateway/carrier-lost`; stream clients reconnect with backoff (endless if route missing) |

## 9. Suggested Rust implementation order

1. Auth loopback server + `/`, `/assets/*`, `/plugins/??…` combo route, boot HTML from `.local/original-index.html` (or reproduce rows with `.local/original-boot.json`); set `__DSH_BOOT_READY__`; accept cookie + Origin rules.
2. `/api/remote.mux` with `open`/`cancel` frame parsing and per-stream task; `$events` ready frame; keep streams open. Handle `session/list` and workspace data from one in-memory store.
3. Baseline P0 streams (`session/control`, `workspace/follow`, `remoteAccess/follow`, `sessionStatus/follow`, `account/watch`, `connectorAccounts/watch`, `deviceHub/presence`, `pluginEvents/follow`) and unary P0 reads (`settings/describe`, `models/catalog`, `agentPresets/list`, `permissionPresets/catalog`, `credentials/describe`, `web/listProviders`, `remoteConnection/status`, `pluginInventory/list`, `dynamicCordisRunner/inventory`, `dynamicCordisRunner/syncInspectManifest`, `workspace/initializeDefault`).
4. Session creation flow: `workspace/create`, `session/create`, `session/follow`, `session/events`, `session/prompt`, `session/cancel`, `session/rename`, workspace mutations; emit `$events` `api-session/added|status|activity|error|removed` and append `session/follow` events. `session/follow` snapshot must include `assistantStream:{revision:0}`.
5. P1 settings writes/models/credentials, then approvals (`$events` waterfall + `$events/result`). Add remaining endpoints only as UI needs them; reference `endpoint-table.tsv` for exact args.

Checks for the Rust implementation: load `/` in a browser with the cookie; expect zero 404 responses for `/api/*` boot calls, baseline frames for all P0 streams, the workspace chooser (empty baseline) or a default workspace, then create/prompt and confirm `session/follow` snapshot fields and `session/list` summary update. Full expected boot call set can be re-derived from `remote-default-responses.ts`.
