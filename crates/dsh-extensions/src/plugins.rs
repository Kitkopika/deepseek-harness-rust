//! Plugin manifest discovery, persisted enable/disable state and the optional legacy Node host.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dsh_core::{DshError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Largest line accepted from the legacy Node host.
const MAX_LEGACY_HOST_LINE: usize = 8 * 1024 * 1024;

fn default_true() -> bool {
    true
}

/// How a discovered plugin is meant to be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginKind {
    /// JavaScript/TypeScript Cordis plugin (not runnable without [`LegacyNodeHost`]).
    CordisJs,
    /// Skill directory containing `SKILL.md`.
    Skill,
    /// Prompt Markdown file (`PROMPT.md` or similar).
    Prompt,
    /// MCP server configuration (`mcp.json`, `mcp-config.json`, or inline `dsh.mcpServers`).
    McpConfig,
    /// Native or script executable.
    Executable,
}

/// One discovered plugin. `path` is the plugin directory or file; discovery never modifies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: PluginKind,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Default, Clone)]
struct Overrides {
    id: Option<String>,
    name: Option<String>,
    kind: Option<PluginKind>,
    entry: Option<String>,
    permissions: Option<Vec<String>>,
}

fn parse_kind(raw: &str) -> Option<PluginKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cordis-js" | "cordis" | "js" | "javascript" | "node" => Some(PluginKind::CordisJs),
        "skill" => Some(PluginKind::Skill),
        "prompt" => Some(PluginKind::Prompt),
        "mcp-config" | "mcp" | "mcp_config" => Some(PluginKind::McpConfig),
        "executable" | "bin" | "binary" => Some(PluginKind::Executable),
        _ => None,
    }
}

enum ExplicitKind {
    None,
    Kind(PluginKind),
    Unknown(String),
}

fn explicit_kind_from_dsh(dsh: &Value) -> ExplicitKind {
    let raw = match dsh {
        Value::String(raw) => Some(raw.as_str()),
        Value::Object(map) => map
            .get("type")
            .or_else(|| map.get("kind"))
            .and_then(Value::as_str),
        _ => None,
    };
    match raw {
        Some(raw) => match parse_kind(raw) {
            Some(kind) => ExplicitKind::Kind(kind),
            None => ExplicitKind::Unknown(raw.to_string()),
        },
        None => ExplicitKind::None,
    }
}

fn permissions_from(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::Object(map)) => map
            .iter()
            .filter(|(_, value)| !matches!(value, Value::Bool(false) | Value::Null))
            .map(|(key, _)| key.clone())
            .collect(),
        Some(Value::String(value)) => vec![value.clone()],
        _ => Vec::new(),
    }
}

fn read_json_file(path: &Path) -> Option<Value> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(file = %path.display(), "cannot read plugin manifest: {error}");
            return None;
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(file = %path.display(), "ignoring invalid JSON manifest: {error}");
            None
        }
    }
}

/// Accept only plain relative entry paths (no absolute paths, drive prefixes or `..`).
fn safe_entry(entry: &str) -> Option<String> {
    if entry.is_empty() {
        return None;
    }
    let path = Path::new(entry);
    if path.is_absolute() {
        return None;
    }
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            _ => return None,
        }
    }
    has_normal.then(|| entry.to_string())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        if matches!(
            extension.to_ascii_lowercase().as_str(),
            "exe" | "bat" | "cmd" | "ps1" | "com" | "scr"
        ) {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 {
            return true;
        }
    }
    false
}

fn find_executable(dir: &Path) -> Option<String> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| is_executable_file(path))
        .collect();
    files.sort();
    files
        .first()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_string)
}

fn infer_kind(dir: &Path, package: &Value, is_package_json: bool) -> Option<PluginKind> {
    if dir.join("SKILL.md").is_file() {
        return Some(PluginKind::Skill);
    }
    if dir.join("mcp.json").is_file() || dir.join("mcp-config.json").is_file() {
        return Some(PluginKind::McpConfig);
    }
    if dir.join("PROMPT.md").is_file() || dir.join("prompt.md").is_file() {
        return Some(PluginKind::Prompt);
    }
    let has_js_manifest = is_package_json
        && (package.get("main").is_some_and(Value::is_string)
            || package.get("module").is_some_and(Value::is_string)
            || package.get("exports").is_some());
    if has_js_manifest {
        return Some(PluginKind::CordisJs);
    }
    if is_package_json && package.get("bin").is_some() {
        return Some(PluginKind::Executable);
    }
    if ["index.js", "index.mjs", "index.cjs", "index.ts"]
        .iter()
        .any(|name| dir.join(name).is_file())
    {
        return Some(PluginKind::CordisJs);
    }
    if find_executable(dir).is_some() {
        return Some(PluginKind::Executable);
    }
    None
}

fn infer_entry(
    dir: &Path,
    package: &Value,
    is_package_json: bool,
    kind: PluginKind,
    manifest_path: Option<&Path>,
) -> Option<String> {
    match kind {
        PluginKind::CordisJs => {
            if is_package_json {
                for key in ["main", "module"] {
                    if let Some(entry) = package
                        .get(key)
                        .and_then(Value::as_str)
                        .and_then(safe_entry)
                    {
                        return Some(entry);
                    }
                }
            }
            ["index.js", "index.mjs", "index.cjs", "index.ts"]
                .iter()
                .find(|name| dir.join(name).is_file())
                .map(|name| (*name).to_string())
        }
        PluginKind::Skill => dir
            .join("SKILL.md")
            .is_file()
            .then(|| "SKILL.md".to_string()),
        PluginKind::Prompt => ["PROMPT.md", "prompt.md"]
            .iter()
            .find(|name| dir.join(name).is_file())
            .map(|name| (*name).to_string()),
        PluginKind::McpConfig => ["mcp.json", "mcp-config.json"]
            .iter()
            .find(|name| dir.join(name).is_file())
            .map(|name| (*name).to_string())
            .or_else(|| {
                manifest_path
                    .and_then(|path| path.file_name())
                    .and_then(|name| name.to_str())
                    .map(str::to_string)
            }),
        PluginKind::Executable => {
            if is_package_json {
                match package.get("bin") {
                    Some(Value::String(entry)) => {
                        if let Some(entry) = safe_entry(entry) {
                            return Some(entry);
                        }
                    }
                    Some(Value::Object(map)) => {
                        if let Some(entry) =
                            map.values().filter_map(Value::as_str).find_map(safe_entry)
                        {
                            return Some(entry);
                        }
                    }
                    _ => {}
                }
            }
            find_executable(dir)
        }
    }
}

fn manifest_from_dir(
    dir: &Path,
    overrides: &Overrides,
    require_package_json: bool,
) -> Option<PluginManifest> {
    let package_path = dir.join("package.json");
    let plugin_json_path = dir.join("plugin.json");
    if require_package_json && !package_path.is_file() {
        return None;
    }
    let manifest_path = if package_path.is_file() {
        Some(package_path)
    } else if plugin_json_path.is_file() {
        Some(plugin_json_path)
    } else {
        None
    };
    let package = match &manifest_path {
        Some(path) => read_json_file(path)?,
        None => json!({}),
    };
    let is_package_json = manifest_path
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        == Some("package.json");
    let dir_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("plugin")
        .to_string();
    let package_name = package
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_string);
    let name = overrides
        .name
        .clone()
        .or_else(|| package_name.clone())
        .unwrap_or_else(|| dir_name.clone());
    let id = overrides
        .id
        .clone()
        .or(package_name)
        .unwrap_or_else(|| dir_name.clone());
    let version = package
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let description = package
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let dsh = if is_package_json {
        package.get("dsh").cloned()
    } else if manifest_path.is_some() {
        // plugin.json carries declaration fields (type, permissions, entry, mcpServers) at top level.
        Some(package.clone())
    } else {
        None
    };
    let dsh = dsh.as_ref();
    let mut kind = overrides.kind;
    if kind.is_none() {
        if let Some(dsh) = dsh {
            match explicit_kind_from_dsh(dsh) {
                ExplicitKind::Kind(explicit) => kind = Some(explicit),
                ExplicitKind::Unknown(raw) => {
                    tracing::warn!(plugin = %dir.display(), "ignoring plugin with unknown dsh type '{raw}'");
                    return None;
                }
                ExplicitKind::None => {
                    if dsh.get("mcpServers").is_some() {
                        kind = Some(PluginKind::McpConfig);
                    }
                }
            }
        }
    }
    let kind = kind.or_else(|| infer_kind(dir, &package, is_package_json))?;
    let permissions = if let Some(permissions) = &overrides.permissions {
        permissions.clone()
    } else if dsh.and_then(|value| value.get("permissions")).is_some() {
        permissions_from(dsh.and_then(|value| value.get("permissions")))
    } else {
        permissions_from(package.get("permissions"))
    };
    let entry = overrides
        .entry
        .clone()
        .and_then(|entry| safe_entry(&entry))
        .or_else(|| {
            dsh.and_then(|value| value.get("entry"))
                .and_then(Value::as_str)
                .and_then(safe_entry)
        })
        .or_else(|| {
            infer_entry(
                dir,
                &package,
                is_package_json,
                kind,
                manifest_path.as_deref(),
            )
        });
    Some(PluginManifest {
        id,
        name,
        version,
        description,
        kind,
        path: dir.to_path_buf(),
        entry,
        permissions,
        enabled: true,
    })
}

fn infer_file_kind(file: &Path) -> Option<PluginKind> {
    let name = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.ends_with(".md") {
        if name == "readme.md" {
            return None;
        }
        return Some(if name == "skill.md" {
            PluginKind::Skill
        } else {
            PluginKind::Prompt
        });
    }
    if name.ends_with(".json") || name.ends_with(".yaml") || name.ends_with(".yml") {
        if name.contains("mcp") {
            return Some(PluginKind::McpConfig);
        }
        if name.ends_with(".json") {
            if let Some(value) = read_json_file(file) {
                if value.get("mcpServers").is_some() {
                    return Some(PluginKind::McpConfig);
                }
            }
        }
        return None;
    }
    is_executable_file(file).then_some(PluginKind::Executable)
}

fn manifest_from_file(file: &Path, overrides: &Overrides) -> Option<PluginManifest> {
    let file_name = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("plugin");
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(file_name)
        .to_string();
    let kind = match overrides.kind {
        Some(kind) => kind,
        None => infer_file_kind(file)?,
    };
    Some(PluginManifest {
        id: overrides.id.clone().unwrap_or_else(|| stem.clone()),
        name: overrides.name.clone().unwrap_or(stem),
        version: None,
        description: None,
        kind,
        path: file.to_path_buf(),
        entry: overrides.entry.clone().and_then(|entry| safe_entry(&entry)),
        permissions: overrides.permissions.clone().unwrap_or_default(),
        enabled: true,
    })
}

fn push_manifest(
    out: &mut Vec<PluginManifest>,
    seen: &mut HashSet<String>,
    manifest: Option<PluginManifest>,
) {
    let Some(manifest) = manifest else {
        return;
    };
    if manifest.id.trim().is_empty() {
        return;
    }
    if seen.insert(manifest.id.clone()) {
        out.push(manifest);
    } else {
        tracing::debug!(id = %manifest.id, path = %manifest.path.display(), "skipping duplicate plugin id");
    }
}

fn sorted_entries(dir: &Path) -> Result<Option<Vec<PathBuf>>> {
    match fs::read_dir(dir) {
        Ok(read_dir) => {
            let mut paths: Vec<PathBuf> = read_dir
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .collect();
            paths.sort();
            Ok(Some(paths))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(DshError::Plugin(format!(
            "cannot read plugin directory {}: {error}",
            dir.display()
        ))),
    }
}

fn scan_plugins_dir(
    dir: &Path,
    out: &mut Vec<PluginManifest>,
    seen: &mut HashSet<String>,
) -> Result<()> {
    let Some(entries) = sorted_entries(dir)? else {
        return Ok(());
    };
    for path in entries {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let manifest = if path.is_dir() {
            manifest_from_dir(&path, &Overrides::default(), false)
        } else if path.is_file() {
            manifest_from_file(&path, &Overrides::default())
        } else {
            None
        };
        push_manifest(out, seen, manifest);
    }
    Ok(())
}

fn scan_node_modules(
    node_modules: &Path,
    out: &mut Vec<PluginManifest>,
    seen: &mut HashSet<String>,
) -> Result<()> {
    let Some(entries) = sorted_entries(node_modules)? else {
        return Ok(());
    };
    for path in entries {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if name.starts_with('@') {
            let Some(scoped) = sorted_entries(&path)? else {
                continue;
            };
            for package in scoped {
                let manifest = manifest_from_dir(&package, &Overrides::default(), true);
                push_manifest(out, seen, manifest);
            }
        } else if path.is_dir() {
            let manifest = manifest_from_dir(&path, &Overrides::default(), true);
            push_manifest(out, seen, manifest);
        }
    }
    Ok(())
}

fn scan_workspace(
    workspace: &Path,
    out: &mut Vec<PluginManifest>,
    seen: &mut HashSet<String>,
) -> Result<()> {
    let workspace = crate::util::absolute(workspace)?;
    let package_path = workspace.join("package.json");
    if !package_path.is_file() {
        return Ok(());
    }
    let Some(package) = read_json_file(&package_path) else {
        return Ok(());
    };
    let Some(dsh) = package.get("dsh") else {
        return Ok(());
    };
    let declares_self = match dsh {
        Value::String(raw) => parse_kind(raw).is_some(),
        Value::Object(map) => {
            map.get("type")
                .or_else(|| map.get("kind"))
                .and_then(Value::as_str)
                .and_then(parse_kind)
                .is_some()
                || map.get("mcpServers").is_some()
        }
        _ => false,
    };
    if declares_self {
        let manifest = manifest_from_dir(&workspace, &Overrides::default(), false);
        push_manifest(out, seen, manifest);
    }
    let plugins = dsh
        .get("plugins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let canonical_workspace = fs::canonicalize(&workspace).unwrap_or_else(|_| workspace.clone());
    for entry in plugins {
        let mut valid = true;
        let (raw_path, overrides) = match &entry {
            Value::String(path) => (Some(path.clone()), Overrides::default()),
            Value::Object(map) => {
                let kind = match map
                    .get("type")
                    .or_else(|| map.get("kind"))
                    .and_then(Value::as_str)
                {
                    Some(raw) => match parse_kind(raw) {
                        Some(kind) => Some(kind),
                        None => {
                            tracing::warn!("ignoring workspace plugin with unknown type '{raw}'");
                            valid = false;
                            None
                        }
                    },
                    None => None,
                };
                let overrides = Overrides {
                    id: map.get("id").and_then(Value::as_str).map(str::to_string),
                    name: map.get("name").and_then(Value::as_str).map(str::to_string),
                    kind,
                    entry: map.get("entry").and_then(Value::as_str).map(str::to_string),
                    permissions: map
                        .get("permissions")
                        .map(|value| permissions_from(Some(value))),
                };
                (
                    map.get("path").and_then(Value::as_str).map(str::to_string),
                    overrides,
                )
            }
            _ => {
                tracing::warn!(
                    "ignoring workspace plugin entry that is not a path string or object"
                );
                continue;
            }
        };
        if !valid {
            continue;
        }
        let Some(raw_path) = raw_path else {
            tracing::warn!("ignoring workspace plugin entry without a path");
            continue;
        };
        let relative = Path::new(&raw_path);
        if raw_path.is_empty()
            || relative.is_absolute()
            || relative.components().any(|component| {
                matches!(
                    component,
                    Component::Prefix(_) | Component::RootDir | Component::ParentDir
                )
            })
        {
            tracing::warn!(path = %raw_path, "ignoring workspace plugin path outside the workspace");
            continue;
        }
        let mut candidate = workspace.join(relative);
        if !candidate.exists() {
            let installed = workspace.join("node_modules").join(relative);
            if installed.exists() {
                candidate = installed;
            }
        }
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            tracing::warn!(path = %raw_path, "workspace plugin path not found");
            continue;
        };
        if !canonical.starts_with(&canonical_workspace) {
            tracing::warn!(path = %raw_path, "ignoring workspace plugin outside the workspace");
            continue;
        }
        let manifest = if canonical.is_dir() {
            manifest_from_dir(&canonical, &overrides, false)
        } else {
            manifest_from_file(&canonical, &overrides)
        };
        push_manifest(out, seen, manifest);
    }
    Ok(())
}

/// Discovers plugins and persists enable/disable choices in `$DSH_HOME/storages/rust-plugins.json`.
/// Plugin files are only read, never modified or deleted.
#[derive(Debug, Clone)]
pub struct PluginManager {
    home: PathBuf,
    profile: String,
    workspace: Option<PathBuf>,
}

impl PluginManager {
    pub fn new(home: impl Into<PathBuf>, profile: impl Into<String>) -> Self {
        Self {
            home: home.into(),
            profile: profile.into(),
            workspace: None,
        }
    }

    /// Also read plugin declarations from `<workspace>/package.json` `dsh` fields.
    pub fn with_workspace(mut self, workspace: impl Into<PathBuf>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// Persisted state file: `$DSH_HOME/storages/rust-plugins.json` (JSON object `id -> enabled`).
    pub fn state_file(&self) -> PathBuf {
        self.home.join("storages").join("rust-plugins.json")
    }

    /// Pure discovery: priority workspace > `$DSH_HOME/plugins` > profile `node_modules`; `enabled` is always true.
    pub fn scan(&self) -> Result<Vec<PluginManifest>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        if let Some(workspace) = &self.workspace {
            scan_workspace(workspace, &mut out, &mut seen)?;
        }
        let home = crate::util::absolute(&self.home)?;
        scan_plugins_dir(&home.join("plugins"), &mut out, &mut seen)?;
        scan_node_modules(
            &home
                .join("profiles")
                .join(&self.profile)
                .join("node_modules"),
            &mut out,
            &mut seen,
        )?;
        out.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(out)
    }

    /// Discovered plugins with persisted enable/disable state applied.
    pub fn list(&self) -> Result<Vec<PluginManifest>> {
        let mut manifests = self.scan()?;
        let state = self.load_state()?;
        for manifest in &mut manifests {
            if let Some(enabled) = state.get(&manifest.id) {
                manifest.enabled = *enabled;
            }
        }
        Ok(manifests)
    }

    pub fn is_enabled(&self, id: &str) -> Result<bool> {
        Ok(self.load_state()?.get(id).copied().unwrap_or(true))
    }

    /// Persist an enabled/disabled choice. Fails with `NotFound` when no discovered plugin has `id`.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let manifests = self.scan()?;
        if !manifests.iter().any(|manifest| manifest.id == id) {
            return Err(DshError::NotFound(format!("plugin '{id}'")));
        }
        let mut state = self.load_state()?;
        state.insert(id.to_string(), enabled);
        self.save_state(&state)
    }

    pub fn enable(&self, id: &str) -> Result<()> {
        self.set_enabled(id, true)
    }

    pub fn disable(&self, id: &str) -> Result<()> {
        self.set_enabled(id, false)
    }

    fn load_state(&self) -> Result<BTreeMap<String, bool>> {
        let path = self.state_file();
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                DshError::Storage(format!(
                    "invalid plugin state file {}: {error}",
                    path.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(DshError::Storage(format!(
                "cannot read plugin state file {}: {error}",
                path.display()
            ))),
        }
    }

    fn save_state(&self, state: &BTreeMap<String, bool>) -> Result<()> {
        let path = self.state_file();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                DshError::Storage(format!("cannot create {}: {error}", parent.display()))
            })?;
        }
        let bytes = serde_json::to_vec_pretty(state)?;
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, &bytes).map_err(|error| {
            DshError::Storage(format!("cannot write {}: {error}", temporary.display()))
        })?;
        fs::rename(&temporary, &path).map_err(|error| {
            DshError::Storage(format!("cannot replace {}: {error}", path.display()))
        })?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Legacy Node host (optional compatibility path)
// ---------------------------------------------------------------------------

struct LegacyNodeProcess {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
}

/// Optional compatibility launcher for legacy JS/TS plugin hosts.
///
/// It locates a Node executable and, on first [`LegacyNodeHost::request`], lazily spawns
/// `node <host_script>` and speaks newline-delimited JSON-RPC (`initialize`, `ping`, `shutdown`, ...)
/// with a per-request timeout. No Cordis runtime, plugin loading or sandbox is implemented here:
/// the host script must provide those. Without a Node executable or host script, requests fail with
/// a `Plugin` error and nothing is spawned.
pub struct LegacyNodeHost {
    node: Option<PathBuf>,
    host_script: Option<PathBuf>,
    timeout: Duration,
    process: tokio::sync::Mutex<Option<LegacyNodeProcess>>,
    next_id: AtomicU64,
}

impl LegacyNodeHost {
    /// Locate Node: explicit path (used only if it exists), `DSH_NODE_PATH`, bundled locations next to
    /// the current executable (`node[.exe]`, `node/`, `resources/node/`, `resources/nodejs/`), then `PATH`.
    pub fn locate_node(configured: Option<&Path>) -> Option<PathBuf> {
        if let Some(path) = configured {
            return path.is_file().then(|| path.to_path_buf());
        }
        if let Some(path) = std::env::var_os("DSH_NODE_PATH").map(PathBuf::from) {
            if path.is_file() {
                return Some(path);
            }
        }
        let executable_name = if cfg!(windows) { "node.exe" } else { "node" };
        if let Ok(current) = std::env::current_exe() {
            if let Some(dir) = current.parent() {
                let candidates = [
                    dir.join(executable_name),
                    dir.join("node").join(executable_name),
                    dir.join("resources").join("node").join(executable_name),
                    dir.join("resources").join("nodejs").join(executable_name),
                ];
                for candidate in candidates {
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        let path_var = std::env::var_os("PATH")?;
        std::env::split_paths(&path_var)
            .map(|dir| dir.join(executable_name))
            .find(|candidate| candidate.is_file())
    }

    /// Use an explicit Node executable and host script (either may be `None` to report unavailability).
    pub fn new(node: Option<PathBuf>, host_script: Option<PathBuf>, timeout: Duration) -> Self {
        Self {
            node,
            host_script,
            timeout,
            process: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    /// Locate Node automatically and use `host_script` when one is configured.
    pub fn auto(host_script: Option<PathBuf>, timeout: Duration) -> Self {
        Self::new(Self::locate_node(None), host_script, timeout)
    }

    pub fn node_path(&self) -> Option<&Path> {
        self.node.as_deref()
    }

    pub fn host_script(&self) -> Option<&Path> {
        self.host_script.as_deref()
    }

    /// Whether the host can attempt to spawn (both Node and host script are configured/present).
    pub fn is_available(&self) -> bool {
        self.node.as_ref().is_some_and(|path| path.is_file())
            && self.host_script.as_ref().is_some_and(|path| path.is_file())
    }

    fn spawn(&self) -> Result<LegacyNodeProcess> {
        let node = self.node.as_ref().ok_or_else(|| {
            DshError::Plugin(
                "legacy Node host unavailable: no node executable found (configure one, set DSH_NODE_PATH, bundle it beside the app, or add node to PATH)"
                    .to_string(),
            )
        })?;
        let script = self.host_script.as_ref().ok_or_else(|| {
            DshError::Plugin(
                "legacy Node host unavailable: no host script configured; full Cordis JS plugin loading is not implemented"
                    .to_string(),
            )
        })?;
        if !script.is_file() {
            return Err(DshError::Plugin(format!(
                "legacy Node host script not found: {}",
                script.display()
            )));
        }
        let mut child = Command::new(node)
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                DshError::Plugin(format!(
                    "failed to spawn legacy Node host ({}): {error}",
                    node.display()
                ))
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DshError::Plugin("legacy Node host stdin was not piped".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DshError::Plugin("legacy Node host stdout was not piped".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| DshError::Plugin("legacy Node host stderr was not piped".to_string()))?;
        tokio::spawn(async move {
            let mut stderr = stderr;
            let mut buf = [0u8; 2048];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buf[..n]);
                        for line in text.lines().filter(|line| !line.trim().is_empty()) {
                            tracing::debug!(target: "dsh_extensions::legacy_node", "{line}");
                        }
                    }
                }
            }
        });
        Ok(LegacyNodeProcess {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    async fn exchange(process: &mut LegacyNodeProcess, message: &Value, id: u64) -> Result<Value> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        process.stdin.write_all(&line).await.map_err(|error| {
            DshError::Plugin(format!("failed to write to legacy Node host: {error}"))
        })?;
        process.stdin.flush().await.map_err(|error| {
            DshError::Plugin(format!("failed to flush legacy Node host stdin: {error}"))
        })?;
        loop {
            let mut response = String::new();
            let read = process
                .stdout
                .read_line(&mut response)
                .await
                .map_err(|error| {
                    DshError::Plugin(format!("failed to read from legacy Node host: {error}"))
                })?;
            if read == 0 {
                return Err(DshError::Plugin(
                    "legacy Node host closed stdout".to_string(),
                ));
            }
            if response.len() > MAX_LEGACY_HOST_LINE {
                return Err(DshError::Plugin(format!(
                    "legacy Node host message exceeds {MAX_LEGACY_HOST_LINE} bytes"
                )));
            }
            let Ok(value) = serde_json::from_str::<Value>(&response) else {
                tracing::debug!("ignoring non-JSON line from legacy Node host");
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                return Err(DshError::Mcp(format!(
                    "legacy Node host error ({code}): {message}"
                )));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Send a JSON-RPC request to the host, spawning it on first use. On timeout the host is killed
    /// and respawned on the next request.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let mut guard = self.process.lock().await;
        if guard.is_none() {
            *guard = Some(self.spawn()?);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let outcome = {
            let process = guard
                .as_mut()
                .expect("legacy Node host process was just spawned");
            tokio::time::timeout(self.timeout, Self::exchange(process, &message, id)).await
        };
        match outcome {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                if !matches!(error, DshError::Mcp(_)) {
                    if let Some(mut process) = guard.take() {
                        let _ = process.child.kill().await;
                        let _ = process.child.wait().await;
                    }
                }
                Err(error)
            }
            Err(_) => {
                if let Some(mut process) = guard.take() {
                    let _ = process.child.kill().await;
                    let _ = process.child.wait().await;
                }
                Err(DshError::Plugin(format!(
                    "legacy Node host request '{method}' timed out after {} ms",
                    self.timeout.as_millis()
                )))
            }
        }
    }

    /// Close stdin and wait briefly for exit, then kill the host.
    pub async fn shutdown(&self) -> Result<()> {
        let mut guard = self.process.lock().await;
        if let Some(process) = guard.take() {
            let LegacyNodeProcess {
                mut child,
                stdin,
                stdout,
            } = process;
            drop(stdin);
            drop(stdout);
            let grace = self.timeout.min(Duration::from_secs(2));
            if tokio::time::timeout(grace, child.wait()).await.is_err() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        Ok(())
    }
}
