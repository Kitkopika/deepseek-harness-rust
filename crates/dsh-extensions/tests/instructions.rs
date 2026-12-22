use std::fs;
use std::path::{Path, PathBuf};

use dsh_extensions::{compose_instructions, compose_instructions_with_limit, discover_agents_md};
use tempfile::TempDir;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn ours<'a>(paths: &'a [PathBuf], root: &Path) -> Vec<&'a PathBuf> {
    paths.iter().filter(|path| path.starts_with(root)).collect()
}

#[test]
fn discover_agents_md_orders_from_filesystem_root_down_to_cwd() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let nested = root.join("a").join("b");
    fs::create_dir_all(&nested).unwrap();
    write(&root.join("AGENTS.md"), "root rules");
    write(&root.join("a").join("AGENTS.md"), "a rules");
    write(&nested.join("AGENTS.md"), "b rules");
    write(&root.join("a").join("not-agents.md"), "ignored");

    let discovered = discover_agents_md(&nested).unwrap();
    assert_eq!(
        ours(&discovered, root),
        vec![
            &root.join("AGENTS.md"),
            &root.join("a").join("AGENTS.md"),
            &nested.join("AGENTS.md")
        ]
    );
    assert_eq!(
        ours(&discover_agents_md(root).unwrap(), root),
        vec![&root.join("AGENTS.md")]
    );

    let no_files = TempDir::new().unwrap();
    let empty = discover_agents_md(no_files.path()).unwrap();
    assert!(ours(&empty, no_files.path()).is_empty());
}

#[test]
fn compose_instructions_puts_home_first_then_project_root_to_cwd() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    let nested = project.join("src");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&nested).unwrap();
    write(&home.join("AGENTS.md"), "home rules");
    write(&project.join("AGENTS.md"), "project rules");
    write(&nested.join("AGENTS.md"), "src rules");

    let text = compose_instructions(&nested, &home).unwrap();
    let home_at = text
        .find("home rules")
        .unwrap_or_else(|| panic!("missing home rules: {text}"));
    let project_at = text
        .find("project rules")
        .unwrap_or_else(|| panic!("missing project rules: {text}"));
    let src_at = text
        .find("src rules")
        .unwrap_or_else(|| panic!("missing src rules: {text}"));
    assert!(home_at < project_at, "{text}");
    assert!(project_at < src_at, "{text}");
    assert!(text.contains(&format!(
        "Instructions from: {}",
        home.join("AGENTS.md").display()
    )));
    assert!(text.contains(&format!(
        "Instructions from: {}",
        project.join("AGENTS.md").display()
    )));
    assert_eq!(text, compose_instructions(&nested, &home).unwrap());
}

#[test]
fn compose_instructions_deduplicates_home_and_ancestor_files() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let nested = project.join("src");
    fs::create_dir_all(&nested).unwrap();
    write(&project.join("AGENTS.md"), "only once");
    let text = compose_instructions(&nested, &project).unwrap();
    assert_eq!(text.matches("only once").count(), 1, "{text}");
}

#[test]
fn compose_instructions_truncates_to_limit_on_a_char_boundary() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();
    write(&project.join("AGENTS.md"), &"é".repeat(5000));

    let limit = 512;
    let text = compose_instructions_with_limit(&project, &home, limit).unwrap();
    assert!(text.len() <= limit, "len={} limit={limit}", text.len());
    assert!(text.ends_with("[truncated]"), "{text}");
    assert!(std::str::from_utf8(text.as_bytes()).is_ok());

    let tiny = compose_instructions_with_limit(&project, &home, 8).unwrap();
    assert!(tiny.len() <= 8);
    assert!(tiny.is_empty(), "{tiny}");
}
