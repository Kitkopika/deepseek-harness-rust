use std::fs;
use std::path::Path;

use async_trait::async_trait;
use dsh_core::{DshError, Result, ToolDefinition};
use globset::{Glob, GlobMatcher};
use ignore::WalkBuilder;
use regex::Regex;
use serde_json::{json, Value};

use crate::file_tools::{ensure_not_cancelled, relative_display, resolve_path, Access};
use crate::util::{optional_str, optional_u64, required_non_blank, tool_err, truncate_chars};
use crate::{Tool, ToolContext};

const MAX_GLOB_RESULTS: usize = 200;
const GREP_DEFAULT_MAX_RESULTS: usize = 100;
const GREP_MAX_RESULTS: usize = 500;
const GREP_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const GREP_MAX_LINE_CHARS: usize = 2000;

fn build_walker(root: &Path) -> ignore::Walk {
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(true)
        .require_git(false)
        .git_global(false)
        .follow_links(false);
    builder.build()
}

fn compile_include(include: &str) -> Result<GlobMatcher> {
    match Glob::new(include) {
        Ok(glob) => Ok(glob.compile_matcher()),
        Err(error) => Err(tool_err(format!(
            "invalid include glob `{include}`: {error}"
        ))),
    }
}

fn include_matches(matcher: &GlobMatcher, relative: &Path) -> bool {
    matcher.is_match(relative)
        || relative
            .file_name()
            .is_some_and(|name| matcher.is_match(Path::new(name)))
}

pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "glob".into(),
            description: "Find files by glob pattern. Respects .gitignore and skips hidden files and directories. Results are bounded.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Glob pattern, for example `**/*.rs`. A pattern without a slash also matches file names in subdirectories." },
                    "path": { "type": "string", "description": "Directory to search. Defaults to the workspace directory." }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        let pattern = required_non_blank(&args, "pattern")?;
        let raw_path = optional_str(&args, "path")?.unwrap_or_else(|| ".".into());
        if raw_path.trim().is_empty() {
            return Err(tool_err("`path` must be a non-empty string"));
        }
        let root = resolve_path(ctx, &raw_path, Access::Read)?;
        let metadata = fs::metadata(&root).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => tool_err(format!("path not found: `{raw_path}`")),
            _ => DshError::Io(error),
        })?;
        if !metadata.is_dir() {
            return Err(tool_err(format!("`{raw_path}` is not a directory")));
        }
        let matcher = Glob::new(&pattern)
            .map_err(|error| tool_err(format!("invalid glob pattern `{pattern}`: {error}")))?
            .compile_matcher();
        let basename_only = !pattern.contains('/') && !pattern.contains('\\');

        let mut matches: Vec<String> = Vec::new();
        let mut inspected = 0usize;
        let mut truncated = false;
        for entry in build_walker(&root) {
            inspected += 1;
            if (inspected & 127) == 0 {
                ensure_not_cancelled(ctx)?;
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(&root).unwrap_or(path);
            let is_match = if basename_only {
                relative
                    .file_name()
                    .is_some_and(|name| matcher.is_match(Path::new(name)))
            } else {
                matcher.is_match(relative)
                    || matcher.is_match(relative.to_string_lossy().replace('\\', "/"))
            };
            if !is_match {
                continue;
            }
            if matches.len() >= MAX_GLOB_RESULTS {
                truncated = true;
                break;
            }
            matches.push(relative_display(ctx, path));
        }
        matches.sort();
        if matches.is_empty() {
            return Ok(format!("No files matched pattern `{pattern}`."));
        }
        let max_bytes = ctx.policy.max_output_bytes.max(1);
        let mut out = String::new();
        let mut byte_truncated = false;
        for path in &matches {
            if out.len() + path.len() + 1 > max_bytes {
                byte_truncated = true;
                break;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(path);
        }
        if truncated {
            out.push_str(&format!(
                "\n(Results truncated at {MAX_GLOB_RESULTS} entries; refine the pattern or path.)"
            ));
        }
        if byte_truncated {
            out.push_str(&format!("\n(Output truncated at {max_bytes} bytes.)"));
        }
        Ok(out)
    }
}

pub struct GrepTool;

struct GrepState<'a> {
    regex: &'a Regex,
    ctx: &'a ToolContext,
    include: Option<&'a GlobMatcher>,
    max_results: usize,
    max_bytes: usize,
    lines: Vec<String>,
    used_bytes: usize,
    truncated_count: bool,
    truncated_bytes: bool,
}

impl GrepState<'_> {
    /// Returns false once the match or byte bound is reached and scanning can stop.
    fn scan_file(&mut self, path: &Path) -> Result<bool> {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(_) => return Ok(true),
        };
        if metadata.len() > GREP_MAX_FILE_BYTES {
            return Ok(true);
        }
        let display = relative_display(self.ctx, path);
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(true),
        };
        if crate::file_tools::looks_binary(&bytes) {
            return Ok(true);
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Ok(true);
        };
        for (index, raw_line) in text.lines().enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if !self.regex.is_match(line) {
                continue;
            }
            if self.lines.len() >= self.max_results {
                self.truncated_count = true;
                return Ok(false);
            }
            let rendered = format!(
                "{display}:{}: {}",
                index + 1,
                truncate_chars(line, GREP_MAX_LINE_CHARS)
            );
            if self.used_bytes + rendered.len() + 1 > self.max_bytes {
                self.truncated_bytes = true;
                return Ok(false);
            }
            self.used_bytes += rendered.len() + 1;
            self.lines.push(rendered);
        }
        Ok(true)
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "grep".into(),
            description: "Search UTF-8 text files with a regular expression. Respects .gitignore, skips hidden and binary files, and returns `path:line: text` matches.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Regular expression (Rust regex syntax) to search for." },
                    "path": { "type": "string", "description": "File or directory to search. Defaults to the workspace directory." },
                    "include": { "type": "string", "description": "Optional glob filter for file names or relative paths, for example `*.rs`." },
                    "max_results": { "type": "integer", "description": "Maximum number of matching lines to return. Defaults to 100, at most 500." }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        let pattern = required_non_blank(&args, "pattern")?;
        let regex = Regex::new(&pattern)
            .map_err(|error| tool_err(format!("invalid regex pattern `{pattern}`: {error}")))?;
        let max_results = match optional_u64(&args, "max_results")? {
            None => GREP_DEFAULT_MAX_RESULTS,
            Some(0) => return Err(tool_err("`max_results` must be a positive integer")),
            Some(value) if value > GREP_MAX_RESULTS as u64 => {
                return Err(tool_err(format!(
                    "`max_results` must be at most {GREP_MAX_RESULTS}"
                )))
            }
            Some(value) => value as usize,
        };
        let include_matcher = match optional_str(&args, "include")? {
            None => None,
            Some(include) => {
                if include.trim().is_empty() {
                    return Err(tool_err("`include` must be a non-empty glob pattern"));
                }
                Some(compile_include(&include)?)
            }
        };
        let raw_path = optional_str(&args, "path")?.unwrap_or_else(|| ".".into());
        if raw_path.trim().is_empty() {
            return Err(tool_err("`path` must be a non-empty string"));
        }
        let root = resolve_path(ctx, &raw_path, Access::Read)?;
        let metadata = fs::metadata(&root).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => tool_err(format!("path not found: `{raw_path}`")),
            _ => DshError::Io(error),
        })?;
        let mut state = GrepState {
            regex: &regex,
            ctx,
            include: include_matcher.as_ref(),
            max_results,
            max_bytes: ctx.policy.max_output_bytes.max(1),
            lines: Vec::new(),
            used_bytes: 0,
            truncated_count: false,
            truncated_bytes: false,
        };

        if metadata.is_file() {
            if state
                .include
                .is_none_or(|matcher| include_matches(matcher, Path::new(&raw_path)))
            {
                state.scan_file(&root)?;
            }
        } else if metadata.is_dir() {
            let mut inspected = 0usize;
            for entry in build_walker(&root) {
                inspected += 1;
                if (inspected & 63) == 0 {
                    ensure_not_cancelled(ctx)?;
                }
                let Ok(entry) = entry else { continue };
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    continue;
                }
                let path = entry.path();
                let relative = path.strip_prefix(&root).unwrap_or(path);
                if let Some(matcher) = state.include {
                    if !include_matches(matcher, relative) {
                        continue;
                    }
                }
                if !state.scan_file(path)? {
                    break;
                }
            }
        } else {
            return Err(tool_err(format!(
                "`{raw_path}` is not a regular file or directory"
            )));
        }

        if state.lines.is_empty() && !state.truncated_bytes {
            return Ok(format!("No matches found for `{pattern}`."));
        }
        let mut out = state.lines.join("\n");
        if state.truncated_count {
            out.push_str(&format!(
                "\n(Results truncated at {max_results} matches; refine the pattern or path.)"
            ));
        }
        if state.truncated_bytes {
            out.push_str(&format!(
                "\n(Output truncated at {} bytes.)",
                state.max_bytes
            ));
        }
        Ok(out)
    }
}
