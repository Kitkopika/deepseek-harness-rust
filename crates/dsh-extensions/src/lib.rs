//! Skills, AGENTS.md instructions, hooks, plugin manifests and legacy plugin host management.
//!
//! - [`skills`]: [`SkillCatalog`] scans `$DSH_HOME/skills` and project `.dsh/skills` / `.agents/skills`
//!   for `<name>/SKILL.md`, parses YAML frontmatter and loads bodies on demand.
//! - [`instructions`]: [`discover_agents_md`] and [`compose_instructions`] walk ancestor `AGENTS.md`
//!   files and compose them under a byte cap.
//! - [`plugins`]: [`PluginManager`] discovers plugin manifests, persists enable/disable state in
//!   `$DSH_HOME/storages/rust-plugins.json`, and [`LegacyNodeHost`] is an optional lazy JSON-RPC
//!   launcher for an external Node host script. No Cordis JS runtime is embedded in this crate.

mod instructions;
mod plugins;
mod skills;
mod util;

pub use instructions::{
    compose_instructions, compose_instructions_with_limit, discover_agents_md,
    DEFAULT_MAX_INSTRUCTION_BYTES, INSTRUCTION_FILE_NAME,
};
pub use plugins::{LegacyNodeHost, PluginKind, PluginManager, PluginManifest};
pub use skills::{
    is_valid_skill_name, Skill, SkillCatalog, SkillEntry, MAX_SKILL_BYTES, SKILL_FILE_NAME,
};
