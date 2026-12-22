use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dsh_core::{DshError, PermissionMode, Result, ToolDefinition, ToolPolicy};
use dsh_tools::{Tool, ToolContext, ToolRegistry};
use serde_json::{json, Value};
use tempfile::tempdir;

fn policy(mode: PermissionMode) -> ToolPolicy {
    ToolPolicy {
        mode,
        ..ToolPolicy::default()
    }
}

fn ctx_in(dir: &Path) -> ToolContext {
    ToolContext::new(dir, ToolPolicy::default())
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn read_file(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn has_temp_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if has_temp_files(&path) {
                return true;
            }
        } else if path
            .file_name()
            .map(|name| name.to_string_lossy().ends_with(".tmp"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

struct EchoTool(&'static str);

#[async_trait]
impl Tool for EchoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.0.into(),
            description: "test echo".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<String> {
        Ok(format!("echo:{}", self.0))
    }
}

#[tokio::test]
async fn registry_has_all_builtin_tools_in_deterministic_order() {
    let registry = ToolRegistry::builtin();
    let names: Vec<String> = registry
        .definitions()
        .into_iter()
        .map(|def| def.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "read",
            "write",
            "edit",
            "apply_patch",
            "glob",
            "grep",
            "list_dir",
            "pwsh",
            "bash",
            "web_fetch",
            "web_search",
            "todo_write"
        ]
    );
    let again: Vec<String> = registry
        .definitions()
        .into_iter()
        .map(|def| def.name)
        .collect();
    assert_eq!(names, again);
    for name in &names {
        assert!(registry.has(name));
        let definition = registry.get(name).unwrap().definition();
        assert!(definition.parameters.get("type").is_some());
    }
    let dir = tempdir().unwrap();
    let ctx = ctx_in(dir.path());
    assert!(matches!(
        registry
            .execute("does_not_exist", json!({}), &ctx)
            .await
            .unwrap_err(),
        DshError::NotFound(_)
    ));

    let mut custom = ToolRegistry::new();
    custom.register(Arc::new(EchoTool("first")));
    custom.register(Arc::new(EchoTool("second")));
    custom.register(Arc::new(EchoTool("first")));
    let names: Vec<String> = custom
        .definitions()
        .into_iter()
        .map(|def| def.name)
        .collect();
    assert_eq!(names, vec!["first", "second"]);
    assert_eq!(
        custom.execute("first", json!({}), &ctx).await.unwrap(),
        "echo:first"
    );
}

#[tokio::test]
async fn read_write_edit_roundtrip_and_limits() {
    let dir = tempdir().unwrap();
    let ctx = ctx_in(dir.path());
    let registry = ToolRegistry::builtin();

    let written = registry
        .execute(
            "write",
            json!({ "file_path": "nested/dir/hello.txt", "content": "alpha\nbeta\ngamma\ndelta\n" }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(written.contains("created"), "{written}");
    assert!(written.contains("bytes"), "{written}");
    assert!(written.contains("nested/dir/hello.txt") || written.contains("nested\\dir\\hello.txt"));
    assert_eq!(
        read_file(&dir.path().join("nested/dir/hello.txt")),
        "alpha\nbeta\ngamma\ndelta\n"
    );

    let read = registry
        .execute("read", json!({ "file_path": "nested/dir/hello.txt" }), &ctx)
        .await
        .unwrap();
    assert!(read.contains("    1\talpha"), "{read}");
    assert!(read.contains("    4\tdelta"), "{read}");
    assert!(read.contains("(End of file - total 4 lines)"), "{read}");
    assert!(!read.contains("    5\t"), "{read}");
    assert!(!has_temp_files(dir.path()));

    let window = registry
        .execute(
            "read",
            json!({ "file_path": "nested/dir/hello.txt", "offset": 2, "limit": 2 }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(window.contains("    2\tbeta"), "{window}");
    assert!(window.contains("    3\tgamma"), "{window}");
    assert!(!window.contains("alpha"), "{window}");
    assert!(
        window.contains("(Showing lines 2-3 of 4. Use offset=4 to continue.)"),
        "{window}"
    );

    // Small max_read_lines cap: default limit is truncated and explicit larger limits fail.
    let small_ctx = ToolContext::new(
        dir.path(),
        ToolPolicy {
            max_read_lines: 2,
            ..ToolPolicy::default()
        },
    );
    let truncated = registry
        .execute(
            "read",
            json!({ "file_path": "nested/dir/hello.txt" }),
            &small_ctx,
        )
        .await
        .unwrap();
    assert!(truncated.contains("    2\tbeta"), "{truncated}");
    assert!(!truncated.contains("gamma"), "{truncated}");
    assert!(
        truncated.contains("(Showing lines 1-2 of 4. Use offset=3 to continue.)"),
        "{truncated}"
    );
    let too_many = registry
        .execute(
            "read",
            json!({ "file_path": "nested/dir/hello.txt", "limit": 3 }),
            &small_ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(too_many, DshError::Tool(_)));
    assert!(too_many.to_string().contains("less than or equal to 2"));

    let out_of_range = registry
        .execute(
            "read",
            json!({ "file_path": "nested/dir/hello.txt", "offset": 9 }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(out_of_range.to_string().contains("out of range"));

    // Unicode paths and content.
    let unicode_path = "目录/文件.txt";
    registry
        .execute(
            "write",
            json!({ "file_path": unicode_path, "content": "你好\n世界\n" }),
            &ctx,
        )
        .await
        .unwrap();
    let unicode_read = registry
        .execute("read", json!({ "file_path": unicode_path }), &ctx)
        .await
        .unwrap();
    assert!(unicode_read.contains("你好"), "{unicode_read}");
    assert!(unicode_read.contains("世界"), "{unicode_read}");
    let unicode_edit = registry
        .execute(
            "edit",
            json!({ "file_path": unicode_path, "old_string": "世界", "new_string": "宇宙" }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(unicode_edit.contains("世界"), "{unicode_edit}");
    assert_eq!(read_file(&dir.path().join(unicode_path)), "你好\n宇宙\n");

    // Empty files read as zero lines; offset 1 succeeds, offset 2 is out of range.
    write_file(&dir.path().join("empty.txt"), "");
    let empty = registry
        .execute("read", json!({ "file_path": "empty.txt" }), &ctx)
        .await
        .unwrap();
    assert_eq!(empty, "(End of file - total 0 lines)");
    assert!(registry
        .execute(
            "read",
            json!({ "file_path": "empty.txt", "offset": 2 }),
            &ctx
        )
        .await
        .is_err());

    // Files without a trailing newline keep their final line.
    write_file(&dir.path().join("no-newline.txt"), "one\ntwo");
    let no_newline = registry
        .execute("read", json!({ "file_path": "no-newline.txt" }), &ctx)
        .await
        .unwrap();
    assert!(no_newline.contains("    2\ttwo"), "{no_newline}");
    assert!(no_newline.contains("total 2 lines"), "{no_newline}");

    // Binary and non-UTF-8 files are rejected.
    fs::write(dir.path().join("binary.bin"), [0u8, 1, 2, 3]).unwrap();
    let binary = registry
        .execute("read", json!({ "file_path": "binary.bin" }), &ctx)
        .await
        .unwrap_err();
    assert!(binary.to_string().contains("binary"), "{binary}");
    fs::write(dir.path().join("invalid-utf8.txt"), [0xffu8, 0xfe, 0x41]).unwrap();
    let invalid = registry
        .execute("read", json!({ "file_path": "invalid-utf8.txt" }), &ctx)
        .await
        .unwrap_err();
    assert!(invalid.to_string().contains("UTF-8"), "{invalid}");
    let binary_edit = registry
        .execute(
            "edit",
            json!({ "file_path": "binary.bin", "old_string": "a", "new_string": "b" }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(binary_edit.to_string().contains("binary"), "{binary_edit}");

    // Long lines are truncated on read.
    write_file(
        &dir.path().join("long-line.txt"),
        &format!("{}\n", "x".repeat(2500)),
    );
    let long_line = registry
        .execute("read", json!({ "file_path": "long-line.txt" }), &ctx)
        .await
        .unwrap();
    assert!(
        long_line.contains("(line truncated to 2000 chars)"),
        "{long_line}"
    );
    assert!(long_line.contains(&"x".repeat(2000)));
    assert!(!long_line.contains(&"x".repeat(2001)));

    // Byte-capped reads stop selecting lines and point to the continuation offset.
    let long_lines: String = (1..=6).map(|i| format!("line{i:04}00\n")).collect();
    write_file(&dir.path().join("bytes.txt"), &long_lines);
    let byte_ctx = ToolContext::new(
        dir.path(),
        ToolPolicy {
            max_output_bytes: 40,
            ..ToolPolicy::default()
        },
    );
    let capped = registry
        .execute("read", json!({ "file_path": "bytes.txt" }), &byte_ctx)
        .await
        .unwrap();
    assert!(capped.contains("Output capped at 40 bytes"), "{capped}");
    assert!(capped.contains("line000100"), "{capped}");
    assert!(!capped.contains("line000500"), "{capped}");
    assert!(
        capped.contains("Showing lines 1-4. Use offset=5 to continue."),
        "{capped}"
    );

    // Editing: unique match, replace_all, failure cases, and unified diff summary.
    write_file(&dir.path().join("edit.txt"), "foo bar foo\n");
    let ambiguous = registry
        .execute(
            "edit",
            json!({ "file_path": "edit.txt", "old_string": "foo", "new_string": "baz" }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        ambiguous.to_string().contains("appears 2 times"),
        "{ambiguous}"
    );
    assert_eq!(read_file(&dir.path().join("edit.txt")), "foo bar foo\n");
    let missing = registry
        .execute(
            "edit",
            json!({ "file_path": "edit.txt", "old_string": "nope", "new_string": "x" }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(missing.to_string().contains("not found"), "{missing}");
    let same = registry
        .execute(
            "edit",
            json!({ "file_path": "edit.txt", "old_string": "foo", "new_string": "foo" }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(same.to_string().contains("differ"), "{same}");
    let empty_old = registry
        .execute(
            "edit",
            json!({ "file_path": "edit.txt", "old_string": "", "new_string": "x" }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(empty_old.to_string().contains("non-empty"), "{empty_old}");
    let edited = registry
        .execute(
            "edit",
            json!({ "file_path": "edit.txt", "old_string": "foo", "new_string": "baz", "replace_all": true }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(edited.contains("2 replacements"), "{edited}");
    assert!(edited.contains("-foo bar foo"), "{edited}");
    assert!(edited.contains("+baz bar baz"), "{edited}");
    assert_eq!(read_file(&dir.path().join("edit.txt")), "baz bar baz\n");

    let single = registry
        .execute(
            "edit",
            json!({ "file_path": "edit.txt", "old_string": "bar", "new_string": "BAR" }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(single.contains("1 replacement"), "{single}");
    assert_eq!(read_file(&dir.path().join("edit.txt")), "baz BAR baz\n");
}

#[tokio::test]
async fn file_policy_blocks_read_only_escapes_and_allows_danger_full_access() {
    let dir = tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir_all(&work).unwrap();
    write_file(&dir.path().join("secret.txt"), "outside secret\n");

    let workspace_ctx =
        ToolContext::new(&work, ToolPolicy::default()).with_workspace_roots([work.clone()]);
    let registry = ToolRegistry::builtin();

    // Traversal and absolute escapes are denied for reads and writes.
    for path in [
        "../secret.txt",
        dir.path().join("secret.txt").to_str().unwrap(),
    ] {
        let err = registry
            .execute("read", json!({ "file_path": path }), &workspace_ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, DshError::Permission(_)), "{err}");
    }
    let escape_write = registry
        .execute(
            "write",
            json!({ "file_path": "../escape.txt", "content": "nope" }),
            &workspace_ctx,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(escape_write, DshError::Permission(_)),
        "{escape_write}"
    );
    assert!(!dir.path().join("escape.txt").exists());
    let escape_edit = registry
        .execute("edit", json!({ "file_path": "../secret.txt", "old_string": "outside", "new_string": "inside" }), &workspace_ctx)
        .await
        .unwrap_err();
    assert!(
        matches!(escape_edit, DshError::Permission(_)),
        "{escape_edit}"
    );
    assert_eq!(
        read_file(&dir.path().join("secret.txt")),
        "outside secret\n"
    );
    let escape_glob = registry
        .execute(
            "glob",
            json!({ "pattern": "**/*.txt", "path": ".." }),
            &workspace_ctx,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(escape_glob, DshError::Permission(_)),
        "{escape_glob}"
    );

    // Multiple roots: another root outside cwd is allowed for mutations.
    let other = dir.path().join("other");
    fs::create_dir_all(&other).unwrap();
    let multi_ctx = ToolContext::new(&work, ToolPolicy::default())
        .with_workspace_roots([work.clone(), other.clone()]);
    let target = other.join("multi.txt");
    registry
        .execute(
            "write",
            json!({ "file_path": target.to_str().unwrap(), "content": "multi\n" }),
            &multi_ctx,
        )
        .await
        .unwrap();
    assert_eq!(read_file(&target), "multi\n");

    // Read-only denies every mutation and both shell tools.
    let read_only = ToolContext::new(&work, policy(PermissionMode::ReadOnly));
    for (name, args) in [
        ("write", json!({ "file_path": "ro.txt", "content": "x" })),
        (
            "edit",
            json!({ "file_path": "../secret.txt", "old_string": "outside", "new_string": "x" }),
        ),
        (
            "apply_patch",
            json!({ "input": "*** Begin Patch\n*** Add File: ro.txt\n+x\n*** End Patch" }),
        ),
        (
            "pwsh",
            json!({ "description": "print", "command": "echo hi" }),
        ),
        (
            "bash",
            json!({ "description": "print", "command": "echo hi" }),
        ),
    ] {
        let err = registry.execute(name, args, &read_only).await.unwrap_err();
        assert!(matches!(err, DshError::Permission(_)), "{name}: {err}");
    }
    assert!(!work.join("ro.txt").exists());
    // Read-only still allows reads inside roots.
    write_file(&work.join("inside.txt"), "inside\n");
    let inside = registry
        .execute("read", json!({ "file_path": "inside.txt" }), &read_only)
        .await
        .unwrap();
    assert!(inside.contains("inside"), "{inside}");

    // DangerFullAccess lifts root confinement for reads and writes.
    let danger = ToolContext::new(&work, policy(PermissionMode::DangerFullAccess))
        .with_workspace_roots([work.clone()]);
    let outside = registry
        .execute("read", json!({ "file_path": "../secret.txt" }), &danger)
        .await
        .unwrap();
    assert!(outside.contains("outside secret"), "{outside}");
    registry
        .execute(
            "write",
            json!({ "file_path": "../full-access.txt", "content": "allowed\n" }),
            &danger,
        )
        .await
        .unwrap();
    assert_eq!(read_file(&dir.path().join("full-access.txt")), "allowed\n");

    // list_dir is sorted, marks directories with `/`, and rejects files.
    let ls = work.join("lsdir");
    write_file(&ls.join("a.txt"), "a");
    write_file(&ls.join("zdir/b.txt"), "b");
    let listing = registry
        .execute("list_dir", json!({ "path": "lsdir" }), &workspace_ctx)
        .await
        .unwrap();
    assert_eq!(listing, "a.txt\nzdir/");
    let not_dir = registry
        .execute("list_dir", json!({ "path": "lsdir/a.txt" }), &workspace_ctx)
        .await
        .unwrap_err();
    assert!(not_dir.to_string().contains("not a directory"), "{not_dir}");
}

fn try_symlink_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return true;
        }
        // Directory junctions work without Developer Mode or elevation.
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success() && link.exists())
            .unwrap_or(false)
    }
}

fn try_symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}

#[tokio::test]
async fn symlink_escapes_are_blocked() {
    let dir = tempdir().unwrap();
    let work = dir.path().join("work");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    write_file(&outside.join("secret.txt"), "outside secret\n");

    let has_dir_link = try_symlink_dir(&outside, &work.join("link-dir"));
    let has_file_link = try_symlink_file(&outside.join("secret.txt"), &work.join("link-file.txt"));
    if !has_dir_link && !has_file_link {
        eprintln!("skipping symlink escape test: link creation is not permitted on this host");
        return;
    }
    let ctx = ToolContext::new(&work, ToolPolicy::default()).with_workspace_roots([work.clone()]);
    let registry = ToolRegistry::builtin();

    let mut cases: Vec<(&str, Value)> = Vec::new();
    if has_dir_link {
        cases.extend([
            ("read", json!({ "file_path": "link-dir/secret.txt" })),
            ("list_dir", json!({ "path": "link-dir" })),
            ("glob", json!({ "pattern": "**/*.txt", "path": "link-dir" })),
            ("grep", json!({ "pattern": "secret", "path": "link-dir" })),
            (
                "write",
                json!({ "file_path": "link-dir/evil.txt", "content": "evil" }),
            ),
        ]);
    }
    if has_file_link {
        cases.extend([
            ("read", json!({ "file_path": "link-file.txt" })),
            ("write", json!({ "file_path": "link-file.txt", "content": "evil" })),
            ("edit", json!({ "file_path": "link-file.txt", "old_string": "outside", "new_string": "hacked" })),
        ]);
    }
    for (name, args) in cases {
        let err = registry.execute(name, args, &ctx).await.unwrap_err();
        assert!(matches!(err, DshError::Permission(_)), "{name}: {err}");
    }
    assert!(!outside.join("evil.txt").exists());
    assert_eq!(read_file(&outside.join("secret.txt")), "outside secret\n");

    // Writing a new file through a symlink to an inside directory still works when the
    // canonical destination remains inside the workspace.
    let inside_dir = work.join("inside-dir");
    fs::create_dir_all(&inside_dir).unwrap();
    if has_dir_link && try_symlink_dir(&inside_dir, &work.join("inside-link")) {
        registry
            .execute(
                "write",
                json!({ "file_path": "inside-link/new.txt", "content": "ok\n" }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(read_file(&inside_dir.join("new.txt")), "ok\n");
    }
}

#[tokio::test]
async fn glob_grep_and_list_dir_respect_gitignore_and_bounds() {
    let dir = tempdir().unwrap();
    let registry = ToolRegistry::builtin();
    let ctx = ctx_in(dir.path());
    write_file(
        &dir.path().join(".gitignore"),
        "ignored.txt\nignored_dir/\n*.log\n",
    );
    write_file(&dir.path().join("keep.txt"), "alpha\nneedle one\nomega\n");
    write_file(&dir.path().join("ignored.txt"), "needle ignored\n");
    write_file(&dir.path().join("ignored_dir/deep.txt"), "needle deep\n");
    write_file(&dir.path().join("skip.log"), "needle log\n");
    write_file(
        &dir.path().join("sub/nested.txt"),
        "needle two\nmore needle\n",
    );
    write_file(
        &dir.path().join("sub/code.rs"),
        "fn main() { let needle = 1; }\n",
    );
    fs::write(dir.path().join("binary.dat"), b"needle\0binary").unwrap();

    let globbed = registry
        .execute("glob", json!({ "pattern": "**/*.txt" }), &ctx)
        .await
        .unwrap();
    let normalized = globbed.replace('\\', "/");
    assert!(normalized.contains("keep.txt"), "{globbed}");
    assert!(normalized.contains("sub/nested.txt"), "{globbed}");
    assert!(!normalized.contains("ignored"), "{globbed}");
    assert!(!normalized.contains("skip.log"), "{globbed}");
    assert!(!normalized.contains("code.rs"), "{globbed}");
    assert!(!normalized.contains(".gitignore"), "{globbed}");

    let by_name = registry
        .execute("glob", json!({ "pattern": "*.rs" }), &ctx)
        .await
        .unwrap()
        .replace('\\', "/");
    assert_eq!(by_name, "sub/code.rs");
    let no_match = registry
        .execute("glob", json!({ "pattern": "**/*.missing" }), &ctx)
        .await
        .unwrap();
    assert!(no_match.contains("No files matched"), "{no_match}");
    let invalid_glob = registry
        .execute("glob", json!({ "pattern": "[" }), &ctx)
        .await
        .unwrap_err();
    assert!(
        invalid_glob.to_string().contains("invalid glob"),
        "{invalid_glob}"
    );

    let grepped = registry
        .execute("grep", json!({ "pattern": "needle" }), &ctx)
        .await
        .unwrap()
        .replace('\\', "/");
    assert!(grepped.contains("keep.txt:2: needle one"), "{grepped}");
    assert!(
        grepped.contains("sub/nested.txt:1: needle two"),
        "{grepped}"
    );
    assert!(
        grepped.contains("sub/nested.txt:2: more needle"),
        "{grepped}"
    );
    assert!(grepped.contains("sub/code.rs:1: fn main()"), "{grepped}");
    assert!(!grepped.contains("ignored"), "{grepped}");
    assert!(!grepped.contains("skip.log"), "{grepped}");
    assert!(!grepped.contains("binary.dat"), "{grepped}");

    let regex_hits = registry
        .execute("grep", json!({ "pattern": "needle (one|two)" }), &ctx)
        .await
        .unwrap()
        .replace('\\', "/");
    assert!(
        regex_hits.contains("keep.txt:2: needle one"),
        "{regex_hits}"
    );
    assert!(
        regex_hits.contains("sub/nested.txt:1: needle two"),
        "{regex_hits}"
    );
    assert!(!regex_hits.contains("more needle"), "{regex_hits}");

    let included = registry
        .execute(
            "grep",
            json!({ "pattern": "needle", "include": "*.rs" }),
            &ctx,
        )
        .await
        .unwrap()
        .replace('\\', "/");
    assert!(included.contains("sub/code.rs:1:"), "{included}");
    assert!(!included.contains("keep.txt"), "{included}");

    let bounded = registry
        .execute(
            "grep",
            json!({ "pattern": "needle", "max_results": 1 }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        bounded.contains("Results truncated at 1 matches"),
        "{bounded}"
    );

    let file_grep = registry
        .execute(
            "grep",
            json!({ "pattern": "omega", "path": "keep.txt" }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(file_grep.contains("keep.txt:3: omega"), "{file_grep}");
    let sub_grep = registry
        .execute(
            "grep",
            json!({ "pattern": "needle", "path": "sub", "include": "*.txt" }),
            &ctx,
        )
        .await
        .unwrap()
        .replace('\\', "/");
    assert!(sub_grep.contains("sub/nested.txt:1:"), "{sub_grep}");
    assert!(!sub_grep.contains("code.rs"), "{sub_grep}");

    let invalid_regex = registry
        .execute("grep", json!({ "pattern": "(" }), &ctx)
        .await
        .unwrap_err();
    assert!(
        invalid_regex.to_string().contains("invalid regex"),
        "{invalid_regex}"
    );
    let invalid_include = registry
        .execute("grep", json!({ "pattern": "x", "include": "[" }), &ctx)
        .await
        .unwrap_err();
    assert!(
        invalid_include.to_string().contains("invalid include glob"),
        "{invalid_include}"
    );
    let no_hits = registry
        .execute(
            "grep",
            json!({ "pattern": "definitely_absent_token" }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(no_hits.contains("No matches found"), "{no_hits}");
    let too_many = registry
        .execute(
            "grep",
            json!({ "pattern": "needle", "max_results": 501 }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(too_many.to_string().contains("at most 500"), "{too_many}");
}

#[tokio::test]
async fn apply_patch_add_update_move_delete_and_end_of_file() {
    let dir = tempdir().unwrap();
    let ctx = ctx_in(dir.path());
    let registry = ToolRegistry::builtin();
    write_file(
        &dir.path().join("src/main.txt"),
        "fn main() {\n    let x = 1;\n    println!(\"hi\");\n}\n",
    );
    write_file(&dir.path().join("obsolete.txt"), "delete me\n");
    write_file(&dir.path().join("old/name.txt"), "alpha\nbeta\n");

    let patch = r#"*** Begin Patch
*** Add File: docs/new.txt
+hello
+patch
*** Update File: src/main.txt
@@ fn main() {
 fn main() {
-    let x = 1;
+    let x = 2;
     println!("hi");
 }
*** Update File: old/name.txt
*** Move to: moved/name.txt
@@
-alpha
+ALPHA
 beta
*** Delete File: obsolete.txt
*** End Patch
"#;
    let summary = registry
        .execute("apply_patch", json!({ "input": patch }), &ctx)
        .await
        .unwrap();
    let normalized = summary.replace('\\', "/");
    assert!(normalized.contains("A docs/new.txt"), "{summary}");
    assert!(normalized.contains("M src/main.txt"), "{summary}");
    assert!(
        normalized.contains("R old/name.txt -> moved/name.txt"),
        "{summary}"
    );
    assert!(normalized.contains("D obsolete.txt"), "{summary}");
    assert_eq!(
        read_file(&dir.path().join("docs/new.txt")),
        "hello\npatch\n"
    );
    assert_eq!(
        read_file(&dir.path().join("src/main.txt")),
        "fn main() {\n    let x = 2;\n    println!(\"hi\");\n}\n"
    );
    assert!(!dir.path().join("old/name.txt").exists());
    assert_eq!(
        read_file(&dir.path().join("moved/name.txt")),
        "ALPHA\nbeta\n"
    );
    assert!(!dir.path().join("obsolete.txt").exists());
    assert!(!has_temp_files(dir.path()), "temporary files left behind");

    // *** End of File anchors a hunk to the end of the file.
    write_file(&dir.path().join("eof.txt"), "first\nsecond\n");
    let eof_patch = r#"*** Begin Patch
*** Update File: eof.txt
@@
 first
-second
+SECOND
*** End of File
*** End Patch
"#;
    registry
        .execute("apply_patch", json!({ "input": eof_patch }), &ctx)
        .await
        .unwrap();
    assert_eq!(read_file(&dir.path().join("eof.txt")), "first\nSECOND\n");

    let bad_eof = r#"*** Begin Patch
*** Update File: eof.txt
@@
-first
+FIRST
*** End of File
*** End Patch
"#;
    let err = registry
        .execute("apply_patch", json!({ "input": bad_eof }), &ctx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("End of File"), "{err}");
    assert_eq!(read_file(&dir.path().join("eof.txt")), "first\nSECOND\n");

    // CRLF files keep their line endings after an update.
    fs::write(dir.path().join("crlf.txt"), "a\r\nb\r\n").unwrap();
    let crlf_patch = "*** Begin Patch\n*** Update File: crlf.txt\n@@\n a\n-b\n+c\n*** End Patch\n";
    registry
        .execute("apply_patch", json!({ "input": crlf_patch }), &ctx)
        .await
        .unwrap();
    assert_eq!(read_file(&dir.path().join("crlf.txt")), "a\r\nc\r\n");

    // A rejected hunk in a later file leaves earlier files untouched.
    write_file(&dir.path().join("a.txt"), "one\n");
    write_file(&dir.path().join("b.txt"), "two\n");
    let failing = r#"*** Begin Patch
*** Update File: a.txt
@@
-one
+ONE
*** Update File: b.txt
@@
-missing
+MISSING
*** End Patch
"#;
    let err = registry
        .execute("apply_patch", json!({ "input": failing }), &ctx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("failed to apply hunk"), "{err}");
    assert_eq!(read_file(&dir.path().join("a.txt")), "one\n");
    assert_eq!(read_file(&dir.path().join("b.txt")), "two\n");

    // Add of an existing file is rejected before anything is written.
    let existing = "*** Begin Patch\n*** Add File: fresh.txt\n+fresh\n*** Add File: a.txt\n+replacement\n*** End Patch\n";
    let err = registry
        .execute("apply_patch", json!({ "input": existing }), &ctx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert!(!dir.path().join("fresh.txt").exists());
    assert_eq!(read_file(&dir.path().join("a.txt")), "one\n");

    for malformed in [
        "*** Update File: a.txt\n@@\n-one\n+two\n*** End Patch",
        "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+two\n",
        "*** Begin Patch\n*** Delete File: missing.txt\n*** End Patch",
        "*** Begin Patch\n*** Delete File: a.txt\nunexpected\n*** End Patch",
        "*** Begin Patch\n*** Update File: a.txt\n*** End Patch",
        "*** Begin Patch\n*** Add File: x.txt\nnot-plus\n*** End Patch",
    ] {
        let err = registry
            .execute("apply_patch", json!({ "input": malformed }), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, DshError::Tool(_)), "{err}");
    }
    assert_eq!(read_file(&dir.path().join("a.txt")), "one\n");
    assert!(!dir.path().join("x.txt").exists());

    // Read-only mode denies patches.
    let ro = ToolContext::new(dir.path(), policy(PermissionMode::ReadOnly));
    let err = registry
        .execute(
            "apply_patch",
            json!({ "input": "*** Begin Patch\n*** Delete File: a.txt\n*** End Patch" }),
            &ro,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DshError::Permission(_)), "{err}");
    assert_eq!(read_file(&dir.path().join("a.txt")), "one\n");
}

const SHELL_TOOL: &str = if cfg!(windows) { "pwsh" } else { "bash" };

fn shell_echo(value: &str) -> String {
    if cfg!(windows) {
        format!("Write-Output '{value}'")
    } else {
        format!("printf '%s\\n' '{value}'")
    }
}

fn shell_sleep(seconds: u64) -> String {
    if cfg!(windows) {
        format!("Start-Sleep -Seconds {seconds}")
    } else {
        format!("sleep {seconds}")
    }
}

fn shell_flood(count: usize) -> String {
    if cfg!(windows) {
        format!("Write-Output ('x' * {count})")
    } else {
        format!("printf '%{count}s' '' | tr ' ' x")
    }
}

fn shell_args(command: String) -> Value {
    json!({ "description": "test shell command", "command": command })
}

struct EnvGuard {
    name: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(name: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.name, value),
            None => std::env::remove_var(self.name),
        }
    }
}

#[tokio::test]
async fn shell_runs_commands_reports_exit_codes_and_caps_output() {
    let dir = tempdir().unwrap();
    let ctx = ctx_in(dir.path());
    let registry = ToolRegistry::builtin();

    for tool in ["pwsh", "bash"] {
        let output = registry
            .execute(tool, shell_args(shell_echo("hello-shell")), &ctx)
            .await
            .unwrap();
        assert!(output.contains("hello-shell"), "{tool}: {output}");
        assert!(!output.contains("[exit code"), "{tool}: {output}");
    }

    let failing = registry
        .execute(
            SHELL_TOOL,
            shell_args(if cfg!(windows) {
                "Write-Output 'before'; [Console]::Error.WriteLine('oops'); exit 3".into()
            } else {
                "echo before; echo oops >&2; exit 3".into()
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(failing.contains("before"), "{failing}");
    assert!(failing.contains("[stderr]"), "{failing}");
    assert!(failing.contains("oops"), "{failing}");
    assert!(failing.contains("[exit code: 3]"), "{failing}");
    assert!(failing.trim_end().ends_with("[exit code: 3]"), "{failing}");

    let empty = registry
        .execute(
            SHELL_TOOL,
            shell_args(if cfg!(windows) {
                "$null = 1".into()
            } else {
                "true".into()
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(empty.trim(), "(no output)");

    let capped_ctx = ToolContext::new(
        dir.path(),
        ToolPolicy {
            max_output_bytes: 100,
            ..ToolPolicy::default()
        },
    );
    let flood = registry
        .execute(SHELL_TOOL, shell_args(shell_flood(5000)), &capped_ctx)
        .await
        .unwrap();
    assert!(flood.len() <= 100, "len={} text={flood}", flood.len());
    assert!(flood.to_lowercase().contains("truncated"), "{flood}");

    // The working directory defaults to ctx.cwd.
    let pwd = registry
        .execute(
            SHELL_TOOL,
            shell_args(if cfg!(windows) {
                "(Get-Location).Path".into()
            } else {
                "pwd".into()
            }),
            &ctx,
        )
        .await
        .unwrap();
    let reported = PathBuf::from(pwd.trim());
    assert_eq!(
        fs::canonicalize(&reported).unwrap(),
        fs::canonicalize(dir.path()).unwrap()
    );

    for args in [
        json!({ "description": "x", "command": "  " }),
        json!({ "description": " ", "command": "echo hi" }),
        json!({ "description": "x" }),
    ] {
        assert!(matches!(
            registry.execute(SHELL_TOOL, args, &ctx).await.unwrap_err(),
            DshError::Tool(_)
        ));
    }
}

#[tokio::test]
async fn shell_scrubs_secret_environment_variables() {
    let dir = tempdir().unwrap();
    let ctx = ctx_in(dir.path());
    let registry = ToolRegistry::builtin();
    let _secret = EnvGuard::set("DSH_TEST_SECRET_TOKEN_DATA", "top-secret-value");
    let _deepseek = EnvGuard::set("DEEPSEEK_API_KEY", "sk-should-not-leak");
    let _public = EnvGuard::set("DSH_TEST_PUBLIC_VAR", "visible-value");

    let command = if cfg!(windows) {
        "if ($env:DSH_TEST_SECRET_TOKEN_DATA) { 'secret=LEAK' } else { 'secret=scrubbed' }\n\
         if ($env:DEEPSEEK_API_KEY) { 'deepseek=LEAK' } else { 'deepseek=scrubbed' }\n\
         Write-Output ('public=' + $env:DSH_TEST_PUBLIC_VAR)"
    } else {
        "printf 'secret=%s public=%s\\n' \"${DSH_TEST_SECRET_TOKEN_DATA:-scrubbed}\" \"$DSH_TEST_PUBLIC_VAR\"\n\
         printf 'deepseek=%s\\n' \"${DEEPSEEK_API_KEY:-scrubbed}\""
    };
    let output = registry
        .execute(SHELL_TOOL, shell_args(command.into()), &ctx)
        .await
        .unwrap();
    assert!(output.contains("secret=scrubbed"), "{output}");
    assert!(output.contains("deepseek=scrubbed"), "{output}");
    assert!(output.contains("public=visible-value"), "{output}");
    assert!(!output.contains("top-secret-value"), "{output}");
    assert!(!output.contains("sk-should-not-leak"), "{output}");
}

#[tokio::test]
async fn shell_timeout_and_cancellation_kill_the_command() {
    let dir = tempdir().unwrap();
    let registry = ToolRegistry::builtin();
    let timeout_ctx = ToolContext::new(
        dir.path(),
        ToolPolicy {
            command_timeout_secs: 1,
            ..ToolPolicy::default()
        },
    );
    let started = Instant::now();
    let err = registry
        .execute(SHELL_TOOL, shell_args(shell_sleep(10)), &timeout_ctx)
        .await
        .unwrap_err();
    assert!(matches!(err, DshError::Tool(_)), "{err}");
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "timeout took {:?}",
        started.elapsed()
    );

    let cancel = tokio_util::sync::CancellationToken::new();
    let cancel_ctx = ToolContext::new(
        dir.path(),
        ToolPolicy {
            command_timeout_secs: 30,
            ..ToolPolicy::default()
        },
    )
    .with_cancel(cancel.clone());
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        trigger.cancel();
    });
    let started = Instant::now();
    let err = registry
        .execute(SHELL_TOOL, shell_args(shell_sleep(10)), &cancel_ctx)
        .await
        .unwrap_err();
    assert!(matches!(err, DshError::Cancelled(_)), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "cancel took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn web_fetch_handles_local_http_limits_and_policy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempdir().unwrap();
    let registry = ToolRegistry::builtin();
    let ctx = ctx_in(dir.path());

    async fn spawn_server(body: String) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}/page"), handle)
    }

    let (url, server) = spawn_server("hello web\n".into()).await;
    let fetched = registry
        .execute("web_fetch", json!({ "url": url }), &ctx)
        .await
        .unwrap();
    assert!(fetched.contains("HTTP 200"), "{fetched}");
    assert!(fetched.contains("hello web"), "{fetched}");
    assert!(fetched.contains("untrusted data"), "{fetched}");
    server.abort();

    let big_body = "a".repeat(2 * 1024 * 1024 + 500);
    let (big_url, big_server) = spawn_server(big_body).await;
    let big_ctx = ToolContext::new(
        dir.path(),
        ToolPolicy {
            max_output_bytes: 4 * 1024 * 1024,
            ..ToolPolicy::default()
        },
    );
    let fetched_big = registry
        .execute("web_fetch", json!({ "url": big_url }), &big_ctx)
        .await
        .unwrap();
    assert!(
        fetched_big.contains("Content truncated"),
        "{}",
        &fetched_big[..fetched_big.len().min(200)]
    );
    assert!(
        fetched_big.len() < 2 * 1024 * 1024 + 4096,
        "len={}",
        fetched_big.len()
    );
    assert!(
        fetched_big.len() > 2 * 1024 * 1024 - 4096,
        "len={}",
        fetched_big.len()
    );
    big_server.abort();

    for bad_url in [
        "ftp://example.com/file",
        "file:///C:/Windows/win.ini",
        "not a url",
        "   ",
    ] {
        let err = registry
            .execute("web_fetch", json!({ "url": bad_url }), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, DshError::Tool(_)), "{bad_url}: {err}");
    }
    let no_network = ToolContext::new(
        dir.path(),
        ToolPolicy {
            allow_network: false,
            ..ToolPolicy::default()
        },
    );
    let err = registry
        .execute(
            "web_fetch",
            json!({ "url": "https://example.com/" }),
            &no_network,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DshError::Permission(_)), "{err}");
    let err = registry
        .execute("web_search", json!({ "queries": ["rust"] }), &no_network)
        .await
        .unwrap_err();
    assert!(matches!(err, DshError::Permission(_)), "{err}");

    for bad_queries in [
        json!([]),
        json!(["ok", " "]),
        json!([
            "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven"
        ]),
        json!("rust"),
    ] {
        let err = registry
            .execute("web_search", json!({ "queries": bad_queries }), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, DshError::Tool(_)), "{err}");
    }
}

#[tokio::test]
async fn todo_write_validates_and_counts_items() {
    let dir = tempdir().unwrap();
    let ctx = ctx_in(dir.path());
    let registry = ToolRegistry::builtin();

    let output = registry
        .execute(
            "todo_write",
            json!({ "todos": [
                { "content": "read code", "status": "completed" },
                { "content": "write tests", "status": "in_progress" },
                { "content": "run checks", "status": "pending" }
            ] }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        output,
        "Updated todo list: 1 pending, 1 in progress, 1 completed."
    );
    let cleared = registry
        .execute("todo_write", json!({ "todos": [] }), &ctx)
        .await
        .unwrap();
    assert_eq!(
        cleared,
        "Updated todo list: 0 pending, 0 in progress, 0 completed."
    );

    for bad in [
        json!({}),
        json!({ "todos": "nope" }),
        json!({ "todos": [{ "content": " ", "status": "pending" }] }),
        json!({ "todos": [{ "content": "a", "status": "done" }] }),
        json!({ "todos": [{ "content": "a", "status": "pending" }, { "content": "a", "status": "completed" }] }),
        json!({ "todos": [{ "content": "a", "status": "pending", "extra": true }] }),
    ] {
        let err = registry.execute("todo_write", bad, &ctx).await.unwrap_err();
        assert!(matches!(err, DshError::Tool(_)), "{err}");
    }
}
