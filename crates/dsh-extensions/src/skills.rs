//! Skill discovery and frontmatter parsing.
//!
//! A skill is a directory `<root>/<name>/SKILL.md` under a scanned root. Frontmatter requires
//! kebab-case `name` and non-empty `description`; `when_to_use` / `whenToUse` are optional.
//! Roots are scanned in priority order (first root wins for duplicate names).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use dsh_core::{DshError, Result};
use serde::{Deserialize, Serialize};
use serde_yaml::Value as YamlValue;

/// Instruction file inside a skill directory.
pub const SKILL_FILE_NAME: &str = "SKILL.md";

/// Largest skill file accepted, in bytes.
pub const MAX_SKILL_BYTES: u64 = 1024 * 1024;

/// Catalog summary of one skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    /// Absolute path to the `SKILL.md` file.
    pub path: PathBuf,
}

/// Loaded skill, including the Markdown body after the frontmatter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    pub body: String,
    pub path: PathBuf,
}

/// Kebab-case skill identifier: `^[a-z0-9]+(?:-[a-z0-9]+)*$`, at most 64 characters.
pub fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn invalid(path: &Path, message: impl AsRef<str>) -> DshError {
    DshError::Other(format!(
        "skill file {}: {}",
        path.display(),
        message.as_ref()
    ))
}

fn split_frontmatter<'a>(text: &'a str, path: &Path) -> Result<(&'a str, &'a str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first_end = text.find('\n').map(|index| index + 1).unwrap_or(text.len());
    if text[..first_end].trim_end_matches(['\r', '\n']) != "---" {
        return Err(invalid(path, "missing YAML frontmatter"));
    }
    let mut offset = first_end;
    while offset < text.len() {
        let line_end = text[offset..]
            .find('\n')
            .map(|index| offset + index + 1)
            .unwrap_or(text.len());
        if text[offset..line_end].trim_end_matches(['\r', '\n']) == "---" {
            return Ok((&text[first_end..offset], &text[line_end..]));
        }
        offset = line_end;
    }
    Err(invalid(path, "unterminated YAML frontmatter"))
}

fn yaml_string(map: &serde_yaml::Mapping, key: &str, path: &Path) -> Result<Option<String>> {
    match map.get(YamlValue::String(key.to_string())) {
        None | Some(YamlValue::Null) => Ok(None),
        Some(YamlValue::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid(
            path,
            format!("frontmatter field '{key}' must be a string"),
        )),
    }
}

impl Skill {
    /// Read and parse a `SKILL.md` file from disk.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let metadata =
            fs::metadata(path).map_err(|error| invalid(path, format!("cannot read: {error}")))?;
        if metadata.len() > MAX_SKILL_BYTES {
            return Err(invalid(
                path,
                format!("file exceeds {MAX_SKILL_BYTES} bytes"),
            ));
        }
        let content = fs::read_to_string(path)
            .map_err(|error| invalid(path, format!("cannot read: {error}")))?;
        Self::parse(path, &content)
    }

    /// Parse skill Markdown with YAML frontmatter. `path` is kept for diagnostics and the returned entry.
    pub fn parse(path: impl Into<PathBuf>, content: &str) -> Result<Self> {
        let path = path.into();
        let (frontmatter, body) = split_frontmatter(content, &path)?;
        let data: YamlValue = serde_yaml::from_str(frontmatter)
            .map_err(|error| invalid(&path, format!("invalid YAML frontmatter: {error}")))?;
        let Some(map) = data.as_mapping() else {
            return Err(invalid(&path, "frontmatter must be a YAML mapping"));
        };
        let name = yaml_string(map, "name", &path)?.unwrap_or_default();
        let description = yaml_string(map, "description", &path)?.unwrap_or_default();
        if name.is_empty() || description.trim().is_empty() {
            return Err(invalid(&path, "frontmatter requires name and description"));
        }
        if !is_valid_skill_name(&name) {
            return Err(invalid(&path, format!("invalid skill name '{name}'")));
        }
        let when_to_use = yaml_string(map, "when_to_use", &path)?
            .or(yaml_string(map, "whenToUse", &path)?)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Ok(Self {
            name,
            description: description.trim().to_string(),
            when_to_use,
            body: body.trim().to_string(),
            path,
        })
    }

    pub fn entry(&self) -> SkillEntry {
        SkillEntry {
            name: self.name.clone(),
            description: self.description.clone(),
            when_to_use: self.when_to_use.clone(),
            path: self.path.clone(),
        }
    }
}

/// Discovered skills, sorted by name. Entries never contain caller-supplied paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillCatalog {
    entries: Vec<SkillEntry>,
}

impl SkillCatalog {
    /// Scan `$DSH_HOME/skills` plus the project's `.dsh/skills` and `.agents/skills`.
    /// Project roots take priority: `.dsh/skills` > `.agents/skills` > `$DSH_HOME/skills`.
    pub fn discover(dsh_home: impl AsRef<Path>, project_dir: impl AsRef<Path>) -> Result<Self> {
        let project = crate::util::absolute(project_dir.as_ref())?;
        let home = crate::util::absolute(dsh_home.as_ref())?;
        let roots = [
            project.join(".dsh").join("skills"),
            project.join(".agents").join("skills"),
            home.join("skills"),
        ];
        Self::scan(&roots)
    }

    /// Scan explicit skill roots in priority order (earlier roots win duplicate names).
    pub fn scan(roots: &[PathBuf]) -> Result<Self> {
        let mut entries: Vec<SkillEntry> = Vec::new();
        let mut names: HashSet<String> = HashSet::new();
        for root in roots {
            let root = match fs::canonicalize(root) {
                Ok(root) => root,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    tracing::warn!(root = %root.display(), "skipping unreadable skill root: {error}");
                    continue;
                }
            };
            if !root.is_dir() {
                continue;
            }
            let mut children: Vec<PathBuf> = match fs::read_dir(&root) {
                Ok(read_dir) => read_dir
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .collect(),
                Err(error) => {
                    tracing::warn!(root = %root.display(), "skipping unreadable skill root: {error}");
                    continue;
                }
            };
            children.sort();
            for dir in children {
                if !dir.is_dir() {
                    continue;
                }
                let candidate = dir.join(SKILL_FILE_NAME);
                if !candidate.is_file() {
                    continue;
                }
                let canonical = match fs::canonicalize(&candidate) {
                    Ok(canonical) => canonical,
                    Err(error) => {
                        tracing::warn!(path = %candidate.display(), "skipping unreadable skill file: {error}");
                        continue;
                    }
                };
                if !canonical.starts_with(&root) {
                    tracing::warn!(path = %candidate.display(), "ignoring skill file outside its skill root");
                    continue;
                }
                match Skill::from_path(&canonical) {
                    Ok(skill) => {
                        if names.insert(skill.name.clone()) {
                            entries.push(skill.entry());
                        }
                    }
                    Err(error) => tracing::warn!("ignoring invalid skill: {error}"),
                }
            }
        }
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(Self { entries })
    }

    pub fn list(&self) -> &[SkillEntry] {
        &self.entries
    }

    pub fn get(&self, name: &str) -> Option<&SkillEntry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// Re-read the skill file for `name` so body edits need no rescan.
    pub fn load(&self, name: &str) -> Result<Skill> {
        let entry = self
            .get(name)
            .ok_or_else(|| DshError::NotFound(format!("skill '{name}'")))?;
        let skill = Skill::from_path(&entry.path)?;
        if skill.name != entry.name {
            return Err(invalid(
                &entry.path,
                format!(
                    "skill name changed from '{}' to '{}' since discovery",
                    entry.name, skill.name
                ),
            ));
        }
        Ok(skill)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_body_and_when_to_use_aliases() {
        let skill = Skill::parse(
            "SKILL.md",
            "---\nname: my-skill\ndescription: Does a thing.\nwhenToUse: When a thing is needed.\n---\n\n# Body\n\nDo it.\n",
        )
        .unwrap();
        assert_eq!(skill.name, "my-skill");
        assert_eq!(skill.description, "Does a thing.");
        assert_eq!(
            skill.when_to_use.as_deref(),
            Some("When a thing is needed.")
        );
        assert_eq!(skill.body, "# Body\n\nDo it.");

        let snake = Skill::parse(
            "SKILL.md",
            "---\nname: snake\ndescription: d\nwhen_to_use: snake case wins\n---\nbody",
        )
        .unwrap();
        assert_eq!(snake.when_to_use.as_deref(), Some("snake case wins"));
        assert_eq!(snake.body, "body");
    }

    #[test]
    fn accepts_bom_crlf_and_missing_closing_delimiter_is_rejected() {
        let skill = Skill::parse(
            "x/SKILL.md",
            "\u{feff}---\r\nname: crlf\r\ndescription: d\r\n---\r\nline1\r\nline2",
        )
        .unwrap();
        assert_eq!(skill.name, "crlf");
        assert!(skill.body.starts_with("line1"));
        assert!(Skill::parse("SKILL.md", "---\nname: x\ndescription: d\n").is_err());
        assert!(Skill::parse("SKILL.md", "no frontmatter").is_err());
    }

    #[test]
    fn rejects_missing_fields_invalid_names_and_non_string_fields() {
        assert!(Skill::parse("SKILL.md", "---\nname: x\n---\nbody").is_err());
        assert!(Skill::parse("SKILL.md", "---\ndescription: d\n---\nbody").is_err());
        assert!(Skill::parse("SKILL.md", "---\nname: ../evil\ndescription: d\n---\nbody").is_err());
        assert!(
            Skill::parse("SKILL.md", "---\nname: Bad_Name\ndescription: d\n---\nbody").is_err()
        );
        assert!(Skill::parse(
            "SKILL.md",
            "---\nname: ok\ndescription: [not, string]\n---\nbody"
        )
        .is_err());
        assert!(Skill::parse(
            "SKILL.md",
            "---\nname: ok\ndescription: d\nwhen_to_use: 3\n---\nbody"
        )
        .is_err());
        assert!(Skill::parse("SKILL.md", "---\n- not\n- mapping\n---\nbody").is_err());
    }

    #[test]
    fn skill_names_are_kebab_case() {
        assert!(is_valid_skill_name("a"));
        assert!(is_valid_skill_name("agent-experience"));
        assert!(is_valid_skill_name("tool2"));
        assert!(!is_valid_skill_name(""));
        assert!(!is_valid_skill_name("-a"));
        assert!(!is_valid_skill_name("a--b"));
        assert!(!is_valid_skill_name("a/b"));
        assert!(!is_valid_skill_name("UPPER"));
        assert!(!is_valid_skill_name(&"a".repeat(65)));
    }
}
