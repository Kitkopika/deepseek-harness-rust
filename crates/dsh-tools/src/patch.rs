use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use dsh_core::{DshError, Result, ToolDefinition};
use serde_json::{json, Value};

use crate::file_tools::{
    commit_changes, display_path, ensure_can_write, ensure_not_cancelled, looks_binary,
    relative_display, resolve_path, Access, FileChange,
};
use crate::util::{arg_str, tool_err};
use crate::{Tool, ToolContext};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hunk {
    /// `None` for an implicit hunk without an `@@` line; `Some("")` for a bare `@@`;
    /// otherwise the text after `@@`.
    header: Option<String>,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
    eof_anchor: bool,
}

impl Hunk {
    fn implicit() -> Self {
        Self {
            header: None,
            old_lines: Vec::new(),
            new_lines: Vec::new(),
            eof_anchor: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatchOp {
    Add {
        path: String,
        lines: Vec<String>,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
}

fn section_path(rest: &str, header: &str, line_number: usize) -> Result<String> {
    let path = rest.trim();
    if path.is_empty() {
        return Err(tool_err(format!(
            "line {line_number}: `{header}` requires a path"
        )));
    }
    Ok(path.to_string())
}

fn flush_hunk(current: &mut Option<Hunk>, hunks: &mut Vec<Hunk>) -> Result<()> {
    if let Some(hunk) = current.take() {
        if hunk.old_lines.is_empty() && hunk.new_lines.is_empty() {
            return Err(tool_err("patch contains an empty hunk"));
        }
        hunks.push(hunk);
    }
    Ok(())
}

fn parse_patch(input: &str) -> Result<Vec<PatchOp>> {
    let lines: Vec<&str> = input.lines().collect();
    let mut start = 0usize;
    while start < lines.len() && lines[start].trim().is_empty() {
        start += 1;
    }
    let mut end = lines.len();
    while end > start && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end.saturating_sub(start) < 2 {
        return Err(tool_err(
            "patch must be wrapped in `*** Begin Patch` and `*** End Patch`",
        ));
    }
    let first = lines[start].trim_start_matches('\u{feff}').trim();
    if first != "*** Begin Patch" {
        return Err(tool_err("patch must start with `*** Begin Patch`"));
    }
    if lines[end - 1].trim() != "*** End Patch" {
        return Err(tool_err("patch must end with `*** End Patch`"));
    }

    let mut ops = Vec::new();
    let mut index = start + 1;
    let body_end = end - 1;
    while index < body_end {
        let line = lines[index];
        let line_number = index + 1;
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Add File:") {
            let path = section_path(rest, "*** Add File:", line_number)?;
            index += 1;
            let mut content_lines = Vec::new();
            while index < body_end {
                let current = lines[index];
                if current == "*** End of File" {
                    index += 1;
                    break;
                }
                if current.starts_with("*** ") {
                    break;
                }
                if let Some(rest) = current.strip_prefix('+') {
                    content_lines.push(rest.to_string());
                    index += 1;
                } else {
                    return Err(tool_err(format!(
                        "line {}: Add File content lines must start with `+`",
                        index + 1
                    )));
                }
            }
            ops.push(PatchOp::Add {
                path,
                lines: content_lines,
            });
        } else if let Some(rest) = line.strip_prefix("*** Delete File:") {
            let path = section_path(rest, "*** Delete File:", line_number)?;
            index += 1;
            if index < body_end && !lines[index].starts_with("*** ") {
                return Err(tool_err(format!(
                    "line {}: unexpected content after `*** Delete File:`",
                    index + 1
                )));
            }
            ops.push(PatchOp::Delete { path });
        } else if let Some(rest) = line.strip_prefix("*** Update File:") {
            let path = section_path(rest, "*** Update File:", line_number)?;
            index += 1;
            let mut move_to = None;
            if index < body_end {
                if let Some(dest) = lines[index].strip_prefix("*** Move to:") {
                    let dest = dest.trim();
                    if dest.is_empty() {
                        return Err(tool_err(format!(
                            "line {}: `*** Move to:` requires a path",
                            index + 1
                        )));
                    }
                    move_to = Some(dest.to_string());
                    index += 1;
                }
            }
            let mut hunks: Vec<Hunk> = Vec::new();
            let mut hunk_state: Option<Hunk> = None;
            while index < body_end {
                let current = lines[index];
                if current == "*** End of File" {
                    match hunk_state.as_mut() {
                        Some(hunk) => hunk.eof_anchor = true,
                        None => {
                            return Err(tool_err(format!(
                                "line {}: `*** End of File` without a preceding hunk",
                                index + 1
                            )));
                        }
                    }
                    flush_hunk(&mut hunk_state, &mut hunks)?;
                    index += 1;
                    continue;
                }
                if current.starts_with("*** ") {
                    break;
                }
                if let Some(rest) = current.strip_prefix("@@") {
                    flush_hunk(&mut hunk_state, &mut hunks)?;
                    hunk_state = Some(Hunk {
                        header: Some(rest.trim().to_string()),
                        old_lines: Vec::new(),
                        new_lines: Vec::new(),
                        eof_anchor: false,
                    });
                    index += 1;
                    continue;
                }
                if let Some(rest) = current.strip_prefix('+') {
                    let hunk = hunk_state.get_or_insert_with(Hunk::implicit);
                    hunk.new_lines.push(rest.to_string());
                    index += 1;
                    continue;
                }
                if let Some(rest) = current.strip_prefix('-') {
                    let hunk = hunk_state.get_or_insert_with(Hunk::implicit);
                    hunk.old_lines.push(rest.to_string());
                    index += 1;
                    continue;
                }
                if let Some(rest) = current.strip_prefix(' ') {
                    let hunk = hunk_state.get_or_insert_with(Hunk::implicit);
                    hunk.old_lines.push(rest.to_string());
                    hunk.new_lines.push(rest.to_string());
                    index += 1;
                    continue;
                }
                if current.is_empty() && hunk_state.is_none() {
                    index += 1;
                    continue;
                }
                return Err(tool_err(format!(
                    "line {}: invalid hunk line `{current}` (expected ' ', '+', '-', '@@', or a *** section)",
                    index + 1
                )));
            }
            flush_hunk(&mut hunk_state, &mut hunks)?;
            if hunks.is_empty() && move_to.is_none() {
                return Err(tool_err(format!(
                    "`*** Update File: {path}` has no hunks and no `*** Move to:` destination"
                )));
            }
            ops.push(PatchOp::Update {
                path,
                move_to,
                hunks,
            });
        } else {
            return Err(tool_err(format!(
                "line {line_number}: unexpected line in patch: `{line}`"
            )));
        }
    }
    Ok(ops)
}

fn split_lines(content: &str) -> (Vec<String>, bool) {
    if content.is_empty() {
        return (Vec::new(), false);
    }
    let trailing_newline = content.ends_with('\n');
    let mut parts: Vec<&str> = content.split('\n').collect();
    if trailing_newline {
        parts.pop();
    }
    let lines = parts
        .into_iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    (lines, trailing_newline)
}

fn join_lines(lines: &[String], trailing_newline: bool, crlf: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let separator = if crlf { "\r\n" } else { "\n" };
    let mut out = lines.join(separator);
    if trailing_newline {
        out.push_str(separator);
    }
    out
}

fn find_subsequence(lines: &[String], needle: &[String], start: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(start.min(lines.len()));
    }
    if needle.len() > lines.len() {
        return None;
    }
    let last_start = lines.len() - needle.len();
    let start = start.min(lines.len());
    (start..=last_start).find(|&position| lines[position..position + needle.len()] == *needle)
}

fn unified_start(header: &str) -> Option<usize> {
    let rest = header.trim_start();
    let rest = rest.strip_prefix('-')?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let one_based: usize = digits.parse().ok()?;
    Some(one_based.saturating_sub(1))
}

fn resolve_search_start(
    lines: &[String],
    hunk: &Hunk,
    cursor: usize,
    display: &str,
) -> Result<usize> {
    let Some(header) = hunk.header.as_deref() else {
        return Ok(cursor);
    };
    let header = header.trim();
    if header.is_empty() {
        return Ok(cursor);
    }
    if let Some(unified_line) = unified_start(header) {
        return Ok(unified_line.max(cursor).min(lines.len()));
    }
    let hint = header.strip_prefix("@@").map(str::trim).unwrap_or(header);
    if hint.is_empty() {
        return Ok(cursor);
    }
    if let Some(position) = (cursor..lines.len()).find(|&i| lines[i].trim() == hint) {
        return Ok(position);
    }
    if let Some(position) = (cursor..lines.len()).find(|&i| lines[i].contains(hint)) {
        return Ok(position);
    }
    Err(tool_err(format!(
        "failed to apply hunk in {display}: context `{hint}` not found"
    )))
}

fn apply_hunks(original: &str, hunks: &[Hunk], display: &str) -> Result<String> {
    let crlf = original.contains("\r\n");
    let (mut lines, trailing_newline) = split_lines(original);
    let mut cursor = 0usize;
    for (hunk_index, hunk) in hunks.iter().enumerate() {
        if hunk.eof_anchor && hunk_index + 1 != hunks.len() {
            return Err(tool_err(format!(
                "invalid patch for {display}: a `*** End of File` hunk must be the last hunk"
            )));
        }
        let hint_start = resolve_search_start(&lines, hunk, cursor, display)?;
        let numeric_header = hunk
            .header
            .as_deref()
            .map(str::trim)
            .and_then(unified_start)
            .is_some();
        let position = if hunk.eof_anchor {
            let start = lines.len().checked_sub(hunk.old_lines.len()).ok_or_else(|| {
                tool_err(format!(
                    "failed to apply hunk in {display}: file is shorter than the hunk anchored at end of file"
                ))
            })?;
            if start < cursor || lines[start..] != *hunk.old_lines.as_slice() {
                return Err(tool_err(format!(
                    "failed to apply hunk in {display}: `*** End of File` hunk does not match the end of the file"
                )));
            }
            start
        } else if hunk.old_lines.is_empty() {
            let has_hint = hunk
                .header
                .as_deref()
                .is_some_and(|header| !header.trim().is_empty());
            if has_hint && !numeric_header {
                // With an @@ context hint and a pure insertion, insert after the matched line.
                (hint_start + 1).min(lines.len())
            } else {
                hint_start
            }
        } else {
            let found = find_subsequence(&lines, &hunk.old_lines, hint_start).or_else(|| {
                // Numeric unified-diff line numbers refer to the original file, which
                // may have shifted after earlier hunks; retry from the current cursor.
                if numeric_header && hint_start > cursor {
                    find_subsequence(&lines, &hunk.old_lines, cursor)
                } else {
                    None
                }
            });
            match found {
                Some(position) => position,
                None => {
                    let context = hunk
                        .old_lines
                        .iter()
                        .map(|line| format!("-{line}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Err(tool_err(format!(
                        "failed to apply hunk in {display}: context not found:\n{context}"
                    )));
                }
            }
        };
        lines.splice(
            position..position + hunk.old_lines.len(),
            hunk.new_lines.iter().cloned(),
        );
        cursor = position + hunk.new_lines.len();
    }
    Ok(join_lines(&lines, trailing_newline, crlf))
}

fn read_disk_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            Err(tool_err(format!("`{}` is a directory", display_path(path))))
        }
        Ok(_) => fs::read(path).map(Some).map_err(DshError::Io),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(DshError::Io(error)),
    }
}

#[derive(Default)]
struct VirtualFs {
    states: HashMap<PathBuf, Option<Vec<u8>>>,
    originals: HashMap<PathBuf, Option<Vec<u8>>>,
}

impl VirtualFs {
    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>> {
        if let Some(state) = self.states.get(path) {
            return Ok(state.clone());
        }
        let original = self.original(path)?;
        Ok(original)
    }

    fn original(&mut self, path: &Path) -> Result<Option<Vec<u8>>> {
        if let Some(original) = self.originals.get(path) {
            return Ok(original.clone());
        }
        let original = read_disk_file(path)?;
        self.originals.insert(path.to_path_buf(), original.clone());
        Ok(original)
    }

    fn set(&mut self, path: &Path, value: Option<Vec<u8>>) {
        self.states.insert(path.to_path_buf(), value);
    }
}

fn track_path(touched: &mut Vec<PathBuf>, path: &Path) {
    if !touched.iter().any(|existing| existing == path) {
        touched.push(path.to_path_buf());
    }
}

pub struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "apply_patch".into(),
            description: "Create, update, delete, or move UTF-8 text files with one patch; prefer it over multiple edit calls when a change spans several files or separated regions.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "Patch text: start with *** Begin Patch and end with *** End Patch. Use *** Add File: path with + lines; *** Update File: path, optionally followed by *** Move to: path, with @@ or @@ context and space-prefixed context, + added, or - removed lines; *** End of File anchors the last hunk to the file end. Use *** Delete File: path to delete. Paths are relative to the workspace directory."
                    }
                },
                "required": ["input"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        ensure_can_write(ctx)?;
        let input = arg_str(&args, "input")?;
        if input.trim().is_empty() {
            return Err(tool_err("`input` must be a non-empty patch"));
        }
        let ops = parse_patch(&input)?;
        if ops.is_empty() {
            return Err(tool_err("patch contains no file operations"));
        }

        let mut vfs = VirtualFs::default();
        let mut touched: Vec<PathBuf> = Vec::new();
        let mut summary: Vec<String> = Vec::new();
        for op in &ops {
            ensure_not_cancelled(ctx)?;
            match op {
                PatchOp::Add { path, lines } => {
                    let resolved = resolve_path(ctx, path, Access::Write)?;
                    if vfs.read(&resolved)?.is_some() {
                        return Err(tool_err(format!(
                            "cannot add `{path}`: file already exists"
                        )));
                    }
                    let mut content = lines.join("\n");
                    if !lines.is_empty() {
                        content.push('\n');
                    }
                    vfs.set(&resolved, Some(content.into_bytes()));
                    track_path(&mut touched, &resolved);
                    summary.push(format!("A {}", relative_display(ctx, &resolved)));
                }
                PatchOp::Delete { path } => {
                    let resolved = resolve_path(ctx, path, Access::Write)?;
                    if vfs.read(&resolved)?.is_none() {
                        return Err(tool_err(format!(
                            "cannot delete `{path}`: file does not exist"
                        )));
                    }
                    vfs.set(&resolved, None);
                    track_path(&mut touched, &resolved);
                    summary.push(format!("D {}", relative_display(ctx, &resolved)));
                }
                PatchOp::Update {
                    path,
                    move_to,
                    hunks,
                } => {
                    let source = resolve_path(ctx, path, Access::Write)?;
                    let Some(bytes) = vfs.read(&source)? else {
                        return Err(tool_err(format!(
                            "cannot update `{path}`: file does not exist"
                        )));
                    };
                    if looks_binary(&bytes) {
                        return Err(tool_err(format!(
                            "cannot update `{path}`: appears to be a binary file"
                        )));
                    }
                    let original = String::from_utf8(bytes).map_err(|_| {
                        tool_err(format!("cannot update `{path}`: not valid UTF-8 text"))
                    })?;
                    let updated = apply_hunks(&original, hunks, path)?;
                    if let Some(destination) = move_to {
                        let dest_resolved = resolve_path(ctx, destination, Access::Write)?;
                        if dest_resolved == source {
                            return Err(tool_err(format!(
                                "cannot move `{path}` to `{destination}`: source and destination are the same path"
                            )));
                        }
                        if vfs.read(&dest_resolved)?.is_some() {
                            return Err(tool_err(format!(
                                "cannot move `{path}` to `{destination}`: destination already exists"
                            )));
                        }
                        vfs.set(&source, None);
                        vfs.set(&dest_resolved, Some(updated.into_bytes()));
                        track_path(&mut touched, &source);
                        track_path(&mut touched, &dest_resolved);
                        summary.push(format!(
                            "R {} -> {}",
                            relative_display(ctx, &source),
                            relative_display(ctx, &dest_resolved)
                        ));
                    } else {
                        vfs.set(&source, Some(updated.into_bytes()));
                        track_path(&mut touched, &source);
                        summary.push(format!("M {}", relative_display(ctx, &source)));
                    }
                }
            }
        }

        let mut changes: Vec<FileChange> = Vec::new();
        for path in &touched {
            let original = vfs.original(path)?;
            let new = vfs.states.get(path).cloned().flatten();
            if original != new {
                changes.push(FileChange {
                    path: path.clone(),
                    original,
                    new,
                });
            }
        }
        // Renames and creates first; deletes last so a failed delete can roll back writes.
        changes.sort_by_key(|change| change.new.is_none());
        ensure_not_cancelled(ctx)?;
        commit_changes(&changes)
            .map_err(|error| tool_err(format!("apply_patch failed: {error}")))?;
        Ok(format!(
            "Success. Applied {} operation{}:\n{}",
            summary.len(),
            if summary.len() == 1 { "" } else { "s" },
            summary.join("\n")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_changes_rolls_back_earlier_renames_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        fs::write(&a, "old").unwrap();
        let blocked = dir.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        let changes = vec![
            FileChange {
                path: a.clone(),
                original: Some(b"old".to_vec()),
                new: Some(b"new".to_vec()),
            },
            FileChange {
                path: blocked.clone(),
                original: None,
                new: Some(b"x".to_vec()),
            },
        ];
        let error =
            commit_changes(&changes).expect_err("renaming a file onto a directory must fail");
        assert!(error.contains("rolled back 1 earlier change"), "{error}");
        assert_eq!(fs::read(&a).unwrap(), b"old");
        assert!(blocked.is_dir());
        let leftovers: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files left behind: {leftovers:?}"
        );
    }

    #[test]
    fn apply_hunks_honors_context_hint_and_eof_anchor() {
        let original = "fn a() {\n    one();\n}\n\nfn b() {\n    two();\n}\n";
        let hunks = vec![Hunk {
            header: Some("fn b() {".into()),
            old_lines: vec!["fn b() {".into(), "    two();".into(), "}".into()],
            new_lines: vec!["fn b() {".into(), "    TWO();".into(), "}".into()],
            eof_anchor: true,
        }];
        let updated = apply_hunks(original, &hunks, "x.rs").unwrap();
        assert_eq!(
            updated,
            "fn a() {\n    one();\n}\n\nfn b() {\n    TWO();\n}\n"
        );

        let mismatch = vec![Hunk {
            header: Some("fn a() {".into()),
            old_lines: vec!["    absent();".into()],
            new_lines: vec!["    present();".into()],
            eof_anchor: false,
        }];
        assert!(apply_hunks(original, &mismatch, "x.rs").is_err());
    }

    #[test]
    fn apply_hunks_supports_multiple_hunks_and_numeric_headers() {
        let original = "a\nb\nc\nd\ne\n";
        let hunks = vec![
            Hunk {
                header: Some("-1,2 +1,3 @@".into()),
                old_lines: vec!["a".into(), "b".into()],
                new_lines: vec!["a".into(), "B".into(), "b2".into()],
                eof_anchor: false,
            },
            Hunk {
                header: Some("-4,2 +5,2 @@".into()),
                old_lines: vec!["d".into(), "e".into()],
                new_lines: vec!["D".into(), "e".into()],
                eof_anchor: false,
            },
        ];
        assert_eq!(
            apply_hunks(original, &hunks, "x.txt").unwrap(),
            "a\nB\nb2\nc\nD\ne\n"
        );
    }
}
