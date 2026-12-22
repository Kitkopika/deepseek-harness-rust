//! AGENTS.md discovery and system-instruction composition.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use dsh_core::Result;

/// Instruction file name searched in every ancestor directory and in the harness home.
pub const INSTRUCTION_FILE_NAME: &str = "AGENTS.md";

/// Default byte cap for composed instructions.
pub const DEFAULT_MAX_INSTRUCTION_BYTES: usize = 64 * 1024;

/// Find `AGENTS.md` files from the filesystem root down to `cwd` (most specific last).
pub fn discover_agents_md(cwd: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
    let start = crate::util::absolute(cwd.as_ref())?;
    let mut found = Vec::new();
    for directory in start.ancestors() {
        let candidate = directory.join(INSTRUCTION_FILE_NAME);
        if candidate.is_file() {
            found.push(candidate);
        }
    }
    found.reverse();
    Ok(found)
}

fn read_instruction(path: &Path, max_bytes: usize) -> Result<String> {
    let metadata = fs::metadata(path)?;
    if metadata.len() <= max_bytes as u64 {
        Ok(fs::read_to_string(path)?)
    } else {
        let file = fs::File::open(path)?;
        let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
        file.take(max_bytes as u64).read_to_end(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

/// Compose `<home>/AGENTS.md` followed by project instructions (root to cwd) under the default byte cap.
///
/// `home` is the harness home (`$DSH_HOME`); only `<home>/AGENTS.md` is read from it.
pub fn compose_instructions(cwd: impl AsRef<Path>, home: impl AsRef<Path>) -> Result<String> {
    compose_instructions_with_limit(cwd, home, DEFAULT_MAX_INSTRUCTION_BYTES)
}

/// Compose instructions with an explicit byte cap. Output is valid UTF-8 and never exceeds `max_bytes`.
/// Files are included in order; a file that would overflow is truncated at a character boundary and
/// later files are omitted.
pub fn compose_instructions_with_limit(
    cwd: impl AsRef<Path>,
    home: impl AsRef<Path>,
    max_bytes: usize,
) -> Result<String> {
    let mut files = Vec::new();
    let global = crate::util::absolute(home.as_ref())?.join(INSTRUCTION_FILE_NAME);
    if global.is_file() {
        files.push(global);
    }
    files.extend(discover_agents_md(cwd)?);

    // The same file can be both the home file and an ancestor file; keep the first occurrence.
    let mut seen = HashSet::new();
    files.retain(|path| {
        let key = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        seen.insert(key)
    });

    const TRUNCATION_MARKER: &str = "\n\n[truncated]";
    let mut out = String::new();
    for path in files {
        if out.len() >= max_bytes {
            break;
        }
        let separator = if out.is_empty() { "" } else { "\n\n" };
        let header = format!("Instructions from: {}\n\n", path.display());
        let fixed = separator.len() + header.len();
        if out.len() + fixed > max_bytes {
            break;
        }
        let remaining = max_bytes - out.len() - fixed;
        let file_len = fs::metadata(&path)?.len();
        let mut content = read_instruction(&path, remaining)?;
        let truncated = file_len > remaining as u64;
        if truncated {
            if remaining <= TRUNCATION_MARKER.len() {
                break;
            }
            let limit = remaining - TRUNCATION_MARKER.len();
            while content.len() > limit {
                content.pop();
            }
            content.push_str(TRUNCATION_MARKER);
        }
        out.push_str(separator);
        out.push_str(&header);
        out.push_str(&content);
        if truncated {
            break;
        }
    }
    Ok(out)
}
