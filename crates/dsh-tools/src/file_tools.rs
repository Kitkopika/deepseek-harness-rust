use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use dsh_core::{DshError, PermissionMode, Result, ToolDefinition};
use serde_json::{json, Value};
use similar::TextDiff;
use uuid::Uuid;

use crate::util::{
    arg_str, head_bytes, optional_bool, optional_str, optional_u64, required_non_blank, tool_err,
};
use crate::{Tool, ToolContext};

const BINARY_SNIFF_BYTES: usize = 8192;
const READ_MAX_LINE_CHARS: usize = 2000;
const LIST_DIR_MAX_ENTRIES: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
}

pub(crate) fn ensure_not_cancelled(ctx: &ToolContext) -> Result<()> {
    ctx.check_cancelled()
}

pub(crate) fn ensure_can_write(ctx: &ToolContext) -> Result<()> {
    match ctx.policy.mode {
        PermissionMode::ReadOnly => Err(DshError::Permission(
            "read-only mode does not allow file modifications".into(),
        )),
        PermissionMode::WorkspaceWrite | PermissionMode::DangerFullAccess => Ok(()),
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_with_missing_tail(path: &Path) -> std::io::Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&existing) {
            Ok(_) => {
                let canonical = fs::canonicalize(&existing)?;
                let mut out = canonical;
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return Ok(out);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match (existing.file_name(), existing.parent()) {
                    (Some(name), Some(parent)) => {
                        tail.push(name.to_os_string());
                        existing = parent.to_path_buf();
                    }
                    _ => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn canonical_root(root: &Path) -> PathBuf {
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(root))
            .unwrap_or_else(|_| root.to_path_buf())
    };
    canonicalize_with_missing_tail(&lexical_normalize(&absolute))
        .unwrap_or_else(|_| lexical_normalize(&absolute))
}

pub(crate) fn allowed_roots(ctx: &ToolContext) -> Vec<PathBuf> {
    let configured: Vec<PathBuf> = if ctx.workspace_roots.is_empty() {
        vec![ctx.cwd.clone()]
    } else {
        ctx.workspace_roots.clone()
    };
    configured.iter().map(|root| canonical_root(root)).collect()
}

/// Canonical path for `raw`, resolving symlinks in every existing ancestor. The
/// workspace-root check runs on the canonical result, so symlink and `..` escapes
/// are denied in read-only and workspace-write modes.
pub(crate) fn resolve_path(ctx: &ToolContext, raw: &str, access: Access) -> Result<PathBuf> {
    if access == Access::Write {
        ensure_can_write(ctx)?;
    }
    if raw.trim().is_empty() {
        return Err(tool_err("path must be a non-empty string"));
    }
    if raw.contains('\0') {
        return Err(tool_err("path contains a NUL byte"));
    }
    let requested = Path::new(raw);
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        ctx.cwd.join(requested)
    };
    let normalized = lexical_normalize(&joined);
    let resolved = canonicalize_with_missing_tail(&normalized)
        .map_err(|error| tool_err(format!("cannot resolve path `{raw}`: {error}")))?;
    if ctx.policy.mode != PermissionMode::DangerFullAccess {
        let roots = allowed_roots(ctx);
        if !roots.iter().any(|root| resolved.starts_with(root)) {
            return Err(DshError::Permission(format!(
                "path `{raw}` is outside the allowed workspace roots"
            )));
        }
    }
    Ok(resolved)
}

pub(crate) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text.into_owned()
    }
}

pub(crate) fn relative_display(ctx: &ToolContext, path: &Path) -> String {
    let cwd = canonical_root(&ctx.cwd);
    match path.strip_prefix(&cwd) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".into(),
        Ok(relative) => display_path(relative),
        Err(_) => display_path(path),
    }
}

pub(crate) fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0)
}

pub(crate) fn read_text_file(path: &Path, display: &str) -> Result<String> {
    let bytes = fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => tool_err(format!("file not found: `{display}`")),
        _ => DshError::Io(error),
    })?;
    if looks_binary(&bytes) {
        return Err(tool_err(format!(
            "`{display}` appears to be a binary file and cannot be read as UTF-8 text"
        )));
    }
    String::from_utf8(bytes).map_err(|_| tool_err(format!("`{display}` is not valid UTF-8 text")))
}

fn stage_write(path: &Path, content: &[u8]) -> std::io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let temp = parent.join(format!(".{name}.{}.tmp", Uuid::new_v4().simple()));
    let staged = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(content)?;
        file.sync_all()?;
        if let Ok(metadata) = fs::metadata(path) {
            if metadata.is_file() {
                let _ = fs::set_permissions(&temp, metadata.permissions());
            }
        }
        Ok(())
    })();
    match staged {
        Ok(()) => Ok(temp),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

pub(crate) fn atomic_write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let temp = stage_write(path, content)?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

pub(crate) struct FileChange {
    pub path: PathBuf,
    pub original: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
}

fn cleanup_staged(staged: &[PathBuf]) {
    for temp in staged {
        let _ = fs::remove_file(temp);
    }
}

/// Commit file changes with temp-file staging and best-effort rollback. Every
/// new content is written to a sibling temp file before the first rename; a
/// failed rename or delete restores already-applied changes in reverse order.
pub(crate) fn commit_changes(changes: &[FileChange]) -> std::result::Result<(), String> {
    let mut staged: Vec<PathBuf> = Vec::new();
    for change in changes {
        if let Some(bytes) = &change.new {
            match stage_write(&change.path, bytes) {
                Ok(temp) => staged.push(temp),
                Err(error) => {
                    cleanup_staged(&staged);
                    return Err(format!(
                        "cannot stage `{}`: {error}",
                        display_path(&change.path)
                    ));
                }
            }
        }
    }

    let mut applied: Vec<&FileChange> = Vec::new();
    let mut stage_index = 0usize;
    for change in changes {
        let result = if change.new.is_some() {
            let temp = &staged[stage_index];
            let renamed = fs::rename(temp, &change.path);
            if renamed.is_ok() {
                stage_index += 1;
            }
            renamed
        } else {
            match fs::remove_file(&change.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        };
        if let Err(error) = result {
            cleanup_staged(&staged[stage_index..]);
            for previous in applied.iter().rev() {
                match &previous.original {
                    Some(bytes) => {
                        let _ = atomic_write(&previous.path, bytes);
                    }
                    None => {
                        let _ = fs::remove_file(&previous.path);
                    }
                }
            }
            return Err(format!(
                "failed to commit `{}`: {error} (rolled back {} earlier change(s))",
                display_path(&change.path),
                applied.len()
            ));
        }
        applied.push(change);
    }
    Ok(())
}

pub struct ReadTool;

fn parse_read_limit(args: &Value, max_lines: usize) -> Result<(usize, usize)> {
    let offset = optional_u64(args, "offset")?.unwrap_or(1);
    if offset == 0 {
        return Err(tool_err("`offset` must be a positive integer"));
    }
    let limit = optional_u64(args, "limit")?.unwrap_or(max_lines as u64);
    if limit == 0 {
        return Err(tool_err("`limit` must be a positive integer"));
    }
    if limit > max_lines as u64 {
        return Err(tool_err(format!(
            "`limit` must be less than or equal to {max_lines}"
        )));
    }
    let offset = usize::try_from(offset).map_err(|_| tool_err("`offset` is too large"))?;
    let limit = usize::try_from(limit).map_err(|_| tool_err("`limit` is too large"))?;
    Ok((offset, limit))
}

#[async_trait]
impl Tool for ReadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read".into(),
            description: "Read a UTF-8 text file and return line-numbered content.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Path to read, relative paths resolve against the workspace directory." },
                    "offset": { "type": "integer", "description": "1-based first line to return. Defaults to 1." },
                    "limit": { "type": "integer", "description": "Maximum number of lines to return. Defaults to and is capped by the configured max_read_lines." }
                },
                "required": ["file_path"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        let raw_path = required_non_blank(&args, "file_path")?;
        let max_lines = ctx.policy.max_read_lines.max(1);
        let (offset, limit) = parse_read_limit(&args, max_lines)?;
        let max_bytes = ctx.policy.max_output_bytes.max(1);
        let path = resolve_path(ctx, &raw_path, Access::Read)?;
        let display = relative_display(ctx, &path);
        let metadata = fs::metadata(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => tool_err(format!("file not found: `{display}`")),
            _ => DshError::Io(error),
        })?;
        if metadata.is_dir() {
            return Err(tool_err(format!("`{display}` is a directory, not a file")));
        }

        let mut file = File::open(&path).map_err(DshError::Io)?;
        let mut sniff = [0u8; BINARY_SNIFF_BYTES];
        let sniff_len = file.read(&mut sniff).map_err(DshError::Io)?;
        if looks_binary(&sniff[..sniff_len]) {
            return Err(tool_err(format!(
                "`{display}` appears to be a binary file and cannot be read as UTF-8 text"
            )));
        }
        file.seek(SeekFrom::Start(0)).map_err(DshError::Io)?;
        let mut reader = BufReader::new(file);

        let mut raw = Vec::new();
        let mut total_lines = 0usize;
        let mut selected: Vec<(usize, String)> = Vec::new();
        let mut used_bytes = 0usize;
        let mut truncated_by_bytes = false;

        loop {
            raw.clear();
            let read = reader.read_until(b'\n', &mut raw).map_err(DshError::Io)?;
            if read == 0 {
                break;
            }
            if raw.last() == Some(&b'\n') {
                raw.pop();
            }
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            let text = std::str::from_utf8(&raw)
                .map_err(|_| tool_err(format!("`{display}` is not valid UTF-8 text")))?;
            total_lines += 1;
            if (total_lines & 255) == 0 {
                ensure_not_cancelled(ctx)?;
            }
            if !truncated_by_bytes && total_lines >= offset && selected.len() < limit {
                let line = crate::util::truncate_chars(text, READ_MAX_LINE_CHARS);
                if used_bytes + line.len() > max_bytes {
                    truncated_by_bytes = true;
                } else {
                    used_bytes += line.len();
                    selected.push((total_lines, line));
                }
            }
        }

        if !truncated_by_bytes && offset > total_lines && !(total_lines == 0 && offset == 1) {
            return Err(tool_err(format!(
                "offset {offset} is out of range for `{display}` ({total_lines} lines)"
            )));
        }

        let last = selected.last().map(|(number, _)| *number);
        let end_line = last.unwrap_or_else(|| offset.saturating_sub(1));
        let footer = if truncated_by_bytes {
            let next = last.map(|number| number + 1).unwrap_or(offset);
            format!(
                "(Output capped at {max_bytes} bytes. Showing lines {offset}-{end_line}. Use offset={next} to continue.)"
            )
        } else if end_line < total_lines {
            format!(
                "(Showing lines {offset}-{end_line} of {total_lines}. Use offset={} to continue.)",
                end_line + 1
            )
        } else {
            format!("(End of file - total {total_lines} lines)")
        };
        let body = selected
            .iter()
            .map(|(number, line)| format!("{number:>5}\t{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        if body.is_empty() {
            Ok(footer)
        } else {
            Ok(format!("{body}\n\n{footer}"))
        }
    }
}

pub struct WriteTool;

#[async_trait]
impl Tool for WriteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write".into(),
            description: "Create or fully replace a UTF-8 text file.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Path to write, relative paths resolve against the workspace directory." },
                    "content": { "type": "string", "description": "Full UTF-8 text content to write." }
                },
                "required": ["file_path", "content"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        let raw_path = required_non_blank(&args, "file_path")?;
        let content = arg_str(&args, "content")?;
        let path = resolve_path(ctx, &raw_path, Access::Write)?;
        let display = relative_display(ctx, &path);
        let existed = match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.is_dir() {
                    return Err(tool_err(format!(
                        "cannot write `{display}`: it is a directory"
                    )));
                }
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(DshError::Io(error)),
        };
        atomic_write(&path, content.as_bytes())
            .map_err(|error| tool_err(format!("failed to write `{display}`: {error}")))?;
        Ok(format!(
            "Wrote {} bytes to {display} ({})",
            content.len(),
            if existed { "updated" } else { "created" }
        ))
    }
}

pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "edit".into(),
            description: "Edit an existing UTF-8 text file by replacing literal text.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "file_path": { "type": "string", "description": "Path to edit, relative paths resolve against the workspace directory." },
                    "old_string": { "type": "string", "description": "Literal text to replace." },
                    "new_string": { "type": "string", "description": "Literal replacement text. Use an empty string to delete the match." },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences. Defaults to false; when false, old_string must appear exactly once." }
                },
                "required": ["file_path", "old_string", "new_string"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        ensure_can_write(ctx)?;
        let raw_path = required_non_blank(&args, "file_path")?;
        let old_string = arg_str(&args, "old_string")?;
        let new_string = arg_str(&args, "new_string")?;
        let replace_all = optional_bool(&args, "replace_all")?.unwrap_or(false);
        if old_string.is_empty() {
            return Err(tool_err("`old_string` must be a non-empty string"));
        }
        if old_string == new_string {
            return Err(tool_err("`old_string` and `new_string` must differ"));
        }
        let path = resolve_path(ctx, &raw_path, Access::Write)?;
        let display = relative_display(ctx, &path);
        let before = read_text_file(&path, &display)?;
        let occurrences = before.matches(&old_string).count();
        if occurrences == 0 {
            return Err(tool_err(format!("`old_string` was not found in {display}")));
        }
        if occurrences > 1 && !replace_all {
            return Err(tool_err(format!(
                "`old_string` appears {occurrences} times in {display}; provide more surrounding context or set replace_all=true"
            )));
        }
        let after = if replace_all {
            before.replace(&old_string, &new_string)
        } else {
            before.replacen(&old_string, &new_string, 1)
        };
        atomic_write(&path, after.as_bytes())
            .map_err(|error| tool_err(format!("failed to write `{display}`: {error}")))?;

        let diff = TextDiff::from_lines(&before, &after)
            .unified_diff()
            .context_radius(3)
            .header(&format!("a/{display}"), &format!("b/{display}"))
            .to_string();
        let max_bytes = ctx.policy.max_output_bytes.max(1);
        let truncated = diff.len() > max_bytes;
        let shown = if truncated {
            let note = "\n... (diff truncated)";
            if max_bytes > note.len() {
                format!("{}{}", head_bytes(&diff, max_bytes - note.len()), note)
            } else {
                head_bytes(&diff, max_bytes).to_string()
            }
        } else {
            diff
        };
        let replaced = if replace_all { occurrences } else { 1 };
        Ok(format!(
            "Edited {display} ({replaced} replacement{}).\n{}",
            if replaced == 1 { "" } else { "s" },
            shown
        ))
    }
}

pub struct ListDirTool;

#[async_trait]
impl Tool for ListDirTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_dir".into(),
            description: "List the entries of a directory. Directories end with `/`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory to list. Defaults to the workspace directory." }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        let raw_path = optional_str(&args, "path")?.unwrap_or_else(|| ".".into());
        if raw_path.trim().is_empty() {
            return Err(tool_err("`path` must be a non-empty string"));
        }
        let path = resolve_path(ctx, &raw_path, Access::Read)?;
        let display = relative_display(ctx, &path);
        let metadata = fs::metadata(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => tool_err(format!("directory not found: `{display}`")),
            _ => DshError::Io(error),
        })?;
        if !metadata.is_dir() {
            return Err(tool_err(format!("`{display}` is not a directory")));
        }
        let mut entries: Vec<(String, bool)> = Vec::new();
        let read_dir = fs::read_dir(&path).map_err(DshError::Io)?;
        for entry in read_dir {
            ensure_not_cancelled(ctx)?;
            let entry = entry.map_err(DshError::Io)?;
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            entries.push((entry.file_name().to_string_lossy().into_owned(), is_dir));
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        let truncated_entries = entries.len() > LIST_DIR_MAX_ENTRIES;
        entries.truncate(LIST_DIR_MAX_ENTRIES);
        if entries.is_empty() {
            return Ok(format!("(empty directory: {display})"));
        }
        let max_bytes = ctx.policy.max_output_bytes.max(1);
        let mut lines: Vec<String> = Vec::new();
        let mut used = 0usize;
        let mut truncated_bytes = false;
        for (name, is_dir) in entries {
            let line = if is_dir { format!("{name}/") } else { name };
            if used + line.len() + 1 > max_bytes {
                truncated_bytes = true;
                break;
            }
            used += line.len() + 1;
            lines.push(line);
        }
        let mut out = lines.join("\n");
        if truncated_entries {
            out.push_str(&format!(
                "\n(Showing the first {} entries.)",
                LIST_DIR_MAX_ENTRIES
            ));
        }
        if truncated_bytes {
            out.push_str(&format!("\n(Output truncated at {max_bytes} bytes.)"));
        }
        Ok(out)
    }
}
