use include_dir::{include_dir, Dir};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

static FRONTEND: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../frontend-dist");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootEntry {
    pub id: String,
    pub url: String,
    pub rev: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inject: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immediately: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootBatch {
    pub phase: String,
    pub url: String,
    pub rev: String,
    pub entries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootRelease {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootGraph {
    pub rev: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<BootRelease>,
    pub entries: Vec<BootEntry>,
    pub batches: Vec<BootBatch>,
}

pub fn graph() -> &'static BootGraph {
    static GRAPH: OnceLock<BootGraph> = OnceLock::new();
    GRAPH.get_or_init(|| {
        serde_json::from_str(include_str!("../../../frontend-dist/boot.json"))
            .expect("embedded frontend boot.json is valid")
    })
}

pub fn graph_json() -> String {
    serde_json::to_string(graph()).expect("boot graph serializes")
}

fn html_escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

const QUEUE_SCRIPT: &str = r#"(()=>{
const pendingQueue=[]
window.__ModuleLoader__={
  mode:"queue",
  pendingQueue,
  load(registration){pendingQueue.push(registration)},
  create(options){
    if(this.mode!=="queue")throw new Error("client-modules: window.__ModuleLoader__.create called after module-system boot")
    const index=pendingQueue.findIndex(registration=>registration.id==="@deepseek-ai/dsh-client-modules")
    const registration=pendingQueue[index]
    if(registration===undefined)throw new Error("client-modules: HTML did not preload @deepseek-ai/dsh-client-modules/client.js")
    pendingQueue.splice(index,1)
    const exports=registration.factory(specifier=>{
      throw new Error('client-modules: @deepseek-ai/dsh-client-modules/client.js requested external "'+specifier+'" before the module system existed')
    })
    if(typeof exports!=="object"||exports===null||typeof exports.createClientModuleSystem!=="function"||typeof exports.apply!=="function"){
      throw new Error("client-modules: @deepseek-ai/dsh-client-modules/client.js did not export the bootstrap module face")
    }
    return exports.createClientModuleSystem(this,{id:registration.id,exports},options)
  }
}
})()"#;

/// Render the preserved upstream shell with the same boot rows the original host injects.
pub fn render_index() -> String {
    let raw = FRONTEND
        .get_file("shell/index.html")
        .and_then(|f| f.contents_utf8())
        .expect("embedded shell index exists");
    let graph = graph();
    let mut head = String::new();
    head.push_str(r#"<style>:root{color-scheme:light}body{background-color:#fff;--dsh-boot-bg:#fff}@media(prefers-color-scheme:dark){:root{color-scheme:dark}body{background-color:#151517;--dsh-boot-bg:#151517}}</style>"#);
    head.push_str(r#"<script>globalThis["__DSH_REMOTE_ACCESS__"] = {"type":"baseline","owner":true}</script>"#);
    head.push_str(
        r#"<script>globalThis["__DSH_DIRECTORY_PICKER_BACKEND__"] = {"kind":"browse"}</script>"#,
    );
    head.push_str("<script>");
    head.push_str(QUEUE_SCRIPT);
    head.push_str("</script>");
    for batch in graph.batches.iter().filter(|b| b.phase == "application") {
        head.push_str(&format!(
            r#"<link rel="preload" as="script" href="{}">"#,
            html_escape_attr(&batch.url)
        ));
    }
    for batch in graph.batches.iter().filter(|b| b.phase == "bootstrap") {
        head.push_str(&format!(
            r#"<script src="{}"></script>"#,
            html_escape_attr(&batch.url)
        ));
    }
    let graph_json = graph_json().replace('<', "\\u003c");
    head.push_str(r#"<script>globalThis["__DSH_BOOT__"] = "#);
    head.push_str(&graph_json);
    head.push_str("</script>");
    head.push_str(
        r#"<script>(globalThis.__DSH_BOOT_READY__ ??= Promise.withResolvers()).resolve()</script>"#,
    );

    let body_script = r#"<script>(()=>{const p="system";const d=p==="dark"||(p==="system"&&typeof matchMedia!=="undefined"&&matchMedia("(prefers-color-scheme: dark)").matches);document.documentElement.dataset.dsThemeSource=p;document.body.toggleAttribute("data-ds-dark-theme",d);document.body.style.setProperty("--dsh-content-font-size","14px");document.body.style.setProperty("--dsh-code-font-size","11px");document.body.style.setProperty("--dsh-terminal-font-size","13px");})()</script>"#;

    let mut out = raw.replacen("<head>", &format!(r#"<head><base href="./">{head}"#), 1);
    out = out.replacen("<body>", &format!("<body>{body_script}"), 1);
    out
}

pub fn embedded_file(path: &str) -> Option<&'static [u8]> {
    let path = path.trim_start_matches('/');
    FRONTEND.get_file(path).map(|f| f.contents())
}

pub fn mime_for(path: &str) -> &'static str {
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Decode percent-escapes in a URL path for embedded asset lookup.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Resolve a combo or single plugin resource to embedded bytes.
pub fn plugin_resource(path: &str) -> Option<Vec<u8>> {
    let path = path.trim_start_matches('/');
    if let Some(rest) = path.strip_prefix("plugins/") {
        if rest.is_empty() || rest.starts_with('?') {
            let query = rest.trim_start_matches('?');
            let resources = query.split("&rev=").next()?;
            let mut out = Vec::new();
            for resource in resources.split(',') {
                if resource.is_empty() || resource.contains("..") {
                    return None;
                }
                let bytes = embedded_file(&format!("plugins/{resource}"))?;
                out.extend_from_slice(bytes);
                if !out.ends_with(b"\n") {
                    out.push(b'\n');
                }
            }
            return Some(out);
        }
    }
    embedded_file(path).map(|b| b.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_graph_and_index_are_consistent() {
        let g = graph();
        assert_eq!(g.entries.len(), 97);
        assert!(g.batches.iter().any(|b| b.phase == "bootstrap"));
        let html = render_index();
        assert!(html.contains("<base href=\"./\">"));
        assert!(html.contains("__DSH_BOOT__"));
        assert!(html.contains("__ModuleLoader__"));
        assert!(html.contains("__DSH_BOOT_READY__"));
    }

    #[test]
    fn combo_plugin_resource_concatenates_scripts() {
        let first = graph()
            .batches
            .iter()
            .find(|b| b.phase == "bootstrap")
            .unwrap();
        let rest = first.url.strip_prefix("plugins/").unwrap();
        let bytes = plugin_resource(&format!("plugins/{rest}")).unwrap();
        assert!(bytes.len() > 1000);
    }
}
