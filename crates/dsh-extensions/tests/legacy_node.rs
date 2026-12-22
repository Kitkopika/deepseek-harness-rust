use std::fs;
use std::path::Path;
use std::time::Duration;

use dsh_extensions::LegacyNodeHost;
use serde_json::json;
use tempfile::TempDir;

#[tokio::test]
async fn unavailable_host_reports_missing_node_or_script_without_spawning() {
    let host = LegacyNodeHost::new(None, None, Duration::from_millis(200));
    assert!(!host.is_available());
    assert!(host.node_path().is_none());
    let error = host.request("ping", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("no node executable"), "{error}");

    let temp = TempDir::new().unwrap();
    let script = temp.path().join("host.mjs");
    fs::write(&script, "").unwrap();
    let host = LegacyNodeHost::new(None, Some(script), Duration::from_millis(200));
    assert!(!host.is_available());
    let error = host.request("ping", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("no node executable"), "{error}");

    if let Some(node) = LegacyNodeHost::locate_node(None) {
        let host = LegacyNodeHost::new(Some(node), None, Duration::from_millis(200));
        let error = host.request("ping", json!({})).await.unwrap_err();
        assert!(error.to_string().contains("host script"), "{error}");
    }

    assert!(LegacyNodeHost::locate_node(Some(Path::new("definitely-missing-node-xyz"))).is_none());
    let missing = temp.path().join("missing.mjs");
    let host = LegacyNodeHost::new(
        LegacyNodeHost::locate_node(None),
        Some(missing),
        Duration::from_millis(200),
    );
    if host.node_path().is_some() {
        let error = host.request("ping", json!({})).await.unwrap_err();
        assert!(error.to_string().contains("not found"), "{error}");
    }
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn lazily_spawns_node_json_rpc_host_with_timeouts() {
    let Some(node) = LegacyNodeHost::locate_node(None) else {
        eprintln!("skipping legacy Node host test: node executable not found");
        return;
    };
    let temp = TempDir::new().unwrap();
    let script = temp.path().join("host.mjs");
    fs::write(
        &script,
        [
            "import readline from 'node:readline';",
            "const rl = readline.createInterface({ input: process.stdin });",
            "rl.on('line', (line) => {",
            "  let msg; try { msg = JSON.parse(line); } catch { return; }",
            "  if (msg.method === 'ping') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { pong: true } }) + '\\n');",
            "  if (msg.method === 'fail') process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, error: { code: -32000, message: 'nope' } }) + '\\n');",
            "});",
        ]
        .join("\n"),
    )
    .unwrap();
    let host = LegacyNodeHost::new(Some(node), Some(script), Duration::from_millis(800));
    assert!(host.is_available());

    let pong = host.request("ping", json!({})).await.unwrap();
    assert_eq!(pong, json!({ "pong": true }));

    let error = host.request("fail", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("nope"), "{error}");

    // No reply: the request times out, the host is killed, and the next request respawns it.
    let timed_out = host.request("slow", json!({})).await.unwrap_err();
    assert!(timed_out.to_string().contains("timed out"), "{timed_out}");
    let pong = host.request("ping", json!({})).await.unwrap();
    assert_eq!(pong, json!({ "pong": true }));

    host.shutdown().await.unwrap();
    // A shut-down host is respawned lazily by the next request.
    let pong = host.request("ping", json!({})).await.unwrap();
    assert_eq!(pong, json!({ "pong": true }));
    host.shutdown().await.unwrap();
}
