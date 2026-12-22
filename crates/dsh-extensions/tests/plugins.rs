use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use dsh_core::DshError;
use dsh_extensions::{PluginKind, PluginManager};
use serde_json::json;
use tempfile::TempDir;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn collect(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.is_file() {
                out.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    collect(root, &mut out);
    out
}

fn fixture() -> (TempDir, PathBuf, PathBuf) {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");

    write(
        &home.join("plugins/skill-notes/SKILL.md"),
        "---\nname: notes\ndescription: Notes skill\n---\n\nBody\n",
    );
    write(
        &home.join("plugins/prompt-dir/PROMPT.md"),
        "You are a helpful prompt.\n",
    );
    write(
        &home.join("plugins/config-dir/mcp.json"),
        r#"{"mcpServers":{}}"#,
    );
    write(
        &home.join("plugins/launcher.exe"),
        "not really an executable",
    );
    write(
        &home.join("plugins/README.md"),
        "documentation, not a plugin",
    );
    write(
        &home.join("plugins/cordis-demo/package.json"),
        &json!({
            "name": "cordis-demo",
            "version": "1.2.3",
            "description": "A Cordis plugin",
            "main": "index.js",
            "dsh": { "type": "cordis-js", "permissions": ["network", "fs:read"] }
        })
        .to_string(),
    );
    write(
        &home.join("plugins/cordis-demo/index.js"),
        "export default {};\n",
    );
    write(
        &home.join("plugins/broken-json/package.json"),
        "{ this is not json",
    );
    write(
        &home.join("plugins/broken-json/index.js"),
        "export default {};\n",
    );

    let node_modules = home.join("profiles/desktop/node_modules");
    write(
        &node_modules.join("plain-js/package.json"),
        &json!({ "name": "plain-js", "version": "0.1.0", "main": "index.js" }).to_string(),
    );
    write(
        &node_modules.join("plain-js/index.js"),
        "export default {};\n",
    );
    write(
        &node_modules.join("not-a-plugin/package.json"),
        &json!({ "name": "not-a-plugin", "version": "0.1.0" }).to_string(),
    );
    write(
        &node_modules.join("@scope/remote-mcp/package.json"),
        &json!({
            "name": "@scope/remote-mcp",
            "version": "2.0.0",
            "dsh": { "type": "mcp-config", "permissions": ["network"] }
        })
        .to_string(),
    );
    write(
        &node_modules.join("@scope/remote-mcp/mcp.json"),
        r#"{"mcpServers":{}}"#,
    );

    write(
        &workspace.join("package.json"),
        &json!({
            "name": "workspace-root",
            "version": "1.0.0",
            "dsh": {
                "type": "prompt",
                "plugins": [
                    { "path": "local/local-skill", "id": "workspace-skill" },
                    { "path": "../outside-skill" }
                ]
            }
        })
        .to_string(),
    );
    write(&workspace.join("PROMPT.md"), "workspace prompt\n");
    write(
        &workspace.join("local/local-skill/SKILL.md"),
        "---\nname: local\ndescription: Local skill\n---\n\nLocal body\n",
    );
    write(
        &temp.path().join("outside-skill/SKILL.md"),
        "---\nname: outside\ndescription: Must not load\n---\n\nOutside\n",
    );

    (temp, home, workspace)
}

#[test]
fn discovers_plugins_from_home_profile_node_modules_and_workspace() {
    let (temp, home, workspace) = fixture();
    let manager = PluginManager::new(&home, "desktop").with_workspace(&workspace);
    let manifests = manager.list().unwrap();
    let ids: Vec<&str> = manifests
        .iter()
        .map(|manifest| manifest.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "@scope/remote-mcp",
            "config-dir",
            "cordis-demo",
            "launcher",
            "plain-js",
            "prompt-dir",
            "skill-notes",
            "workspace-root",
            "workspace-skill"
        ]
    );

    let find = |id: &str| {
        manifests
            .iter()
            .find(|manifest| manifest.id == id)
            .unwrap_or_else(|| panic!("missing {id}"))
    };

    let cordis = find("cordis-demo");
    assert_eq!(cordis.kind, PluginKind::CordisJs);
    assert_eq!(cordis.name, "cordis-demo");
    assert_eq!(cordis.version.as_deref(), Some("1.2.3"));
    assert_eq!(cordis.description.as_deref(), Some("A Cordis plugin"));
    assert_eq!(cordis.entry.as_deref(), Some("index.js"));
    assert_eq!(cordis.permissions, ["network", "fs:read"]);
    assert!(cordis.enabled);
    assert!(cordis.path.starts_with(&home));

    let remote = find("@scope/remote-mcp");
    assert_eq!(remote.kind, PluginKind::McpConfig);
    assert_eq!(remote.permissions, ["network"]);
    assert_eq!(remote.entry.as_deref(), Some("mcp.json"));

    let plain = find("plain-js");
    assert_eq!(plain.kind, PluginKind::CordisJs);
    assert_eq!(plain.entry.as_deref(), Some("index.js"));
    assert!(plain.permissions.is_empty());

    assert_eq!(find("config-dir").kind, PluginKind::McpConfig);
    assert_eq!(find("config-dir").entry.as_deref(), Some("mcp.json"));
    assert_eq!(find("prompt-dir").kind, PluginKind::Prompt);
    assert_eq!(find("prompt-dir").entry.as_deref(), Some("PROMPT.md"));
    assert_eq!(find("skill-notes").kind, PluginKind::Skill);
    assert_eq!(find("skill-notes").entry.as_deref(), Some("SKILL.md"));
    assert_eq!(find("launcher").kind, PluginKind::Executable);
    assert_eq!(find("launcher").entry, None);

    let root = find("workspace-root");
    assert_eq!(root.kind, PluginKind::Prompt);
    assert_eq!(root.entry.as_deref(), Some("PROMPT.md"));
    assert!(root.path.ends_with("workspace"));

    let workspace_skill = find("workspace-skill");
    assert_eq!(workspace_skill.kind, PluginKind::Skill);
    assert_eq!(workspace_skill.name, "local-skill");
    assert!(workspace_skill
        .path
        .ends_with(Path::new("local").join("local-skill")));
    // README.md, broken JSON and path-escaping workspace entries are not discovered.
    assert!(manifests
        .iter()
        .all(|manifest| manifest.id != "README" && manifest.id != "broken-json"));
    assert!(temp.path().join("outside-skill").exists());
}

#[test]
fn enable_disable_state_persists_without_touching_plugin_files() {
    let (_temp, home, workspace) = fixture();
    let before = snapshot(&home.join("plugins"));
    let before_profile = snapshot(&home.join("profiles"));
    let before_workspace = snapshot(&workspace);

    let manager = PluginManager::new(&home, "desktop").with_workspace(&workspace);
    assert_eq!(
        manager.state_file(),
        home.join("storages").join("rust-plugins.json")
    );
    assert!(manager
        .list()
        .unwrap()
        .iter()
        .all(|manifest| manifest.enabled));
    assert!(manager.is_enabled("cordis-demo").unwrap());

    manager.disable("cordis-demo").unwrap();
    assert!(!manager.is_enabled("cordis-demo").unwrap());
    let state: BTreeMap<String, bool> =
        serde_json::from_str(&fs::read_to_string(manager.state_file()).unwrap()).unwrap();
    assert_eq!(state.get("cordis-demo"), Some(&false));

    // A fresh manager sees the persisted state.
    let reloaded = PluginManager::new(&home, "desktop")
        .with_workspace(&workspace)
        .list()
        .unwrap();
    let cordis = reloaded
        .iter()
        .find(|manifest| manifest.id == "cordis-demo")
        .unwrap();
    assert!(!cordis.enabled);
    assert!(reloaded
        .iter()
        .filter(|manifest| manifest.id != "cordis-demo")
        .all(|manifest| manifest.enabled));

    manager.enable("cordis-demo").unwrap();
    assert!(manager.is_enabled("cordis-demo").unwrap());
    manager.disable("workspace-skill").unwrap();
    let listed = manager.list().unwrap();
    assert!(
        listed
            .iter()
            .find(|manifest| manifest.id == "cordis-demo")
            .unwrap()
            .enabled
    );
    assert!(
        !listed
            .iter()
            .find(|manifest| manifest.id == "workspace-skill")
            .unwrap()
            .enabled
    );

    let unknown = manager.disable("does-not-exist").unwrap_err();
    assert!(
        matches!(unknown, DshError::NotFound(_)),
        "unexpected error: {unknown:?}"
    );

    assert_eq!(snapshot(&home.join("plugins")), before);
    assert_eq!(snapshot(&home.join("profiles")), before_profile);
    assert_eq!(snapshot(&workspace), before_workspace);
}

#[test]
fn plugin_json_manifest_and_invalid_state_file_are_handled() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    write(
        &home.join("plugins/custom/plugin.json"),
        &json!({
            "name": "custom-plugin",
            "type": "executable",
            "permissions": ["process"],
            "entry": "bin/run.exe"
        })
        .to_string(),
    );
    write(&home.join("plugins/custom/bin/run.exe"), "binary");
    write(
        &home.join("plugins/unsafe/plugin.json"),
        &json!({ "name": "unsafe", "type": "skill", "entry": "../../etc/passwd" }).to_string(),
    );
    write(
        &home.join("plugins/unsafe/SKILL.md"),
        "---\nname: unsafe\ndescription: x\n---\nbody",
    );

    let manager = PluginManager::new(&home, "desktop");
    let manifests = manager.list().unwrap();
    let custom = manifests
        .iter()
        .find(|manifest| manifest.id == "custom-plugin")
        .unwrap();
    assert_eq!(custom.kind, PluginKind::Executable);
    assert_eq!(custom.entry.as_deref(), Some("bin/run.exe"));
    assert_eq!(custom.permissions, ["process"]);
    let unsafe_entry = manifests
        .iter()
        .find(|manifest| manifest.id == "unsafe")
        .unwrap();
    assert_eq!(
        unsafe_entry.entry.as_deref(),
        Some("SKILL.md"),
        "escaping entry paths must be dropped"
    );

    fs::create_dir_all(home.join("storages")).unwrap();
    fs::write(manager.state_file(), "{ not json").unwrap();
    let error = manager.list().unwrap_err();
    assert!(
        error.to_string().contains("invalid plugin state file"),
        "{error}"
    );
}
