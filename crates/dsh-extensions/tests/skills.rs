use std::fs;
use std::path::Path;

use dsh_extensions::{Skill, SkillCatalog};
use tempfile::TempDir;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn skill_md(name: &str, description: &str, extra: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n{extra}---\n\n{body}\n")
}

#[test]
fn discovers_project_and_home_skills_with_project_priority() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    write(
        &home.join("skills/alpha/SKILL.md"),
        &skill_md("alpha", "user alpha", "", "user body"),
    );
    write(
        &home.join("skills/beta/SKILL.md"),
        &skill_md("beta", "user beta", "whenToUse: when beta\n", "beta body"),
    );
    write(
        &project.join(".dsh/skills/alpha/SKILL.md"),
        &skill_md(
            "alpha",
            "project dsh alpha",
            "when_to_use: when alpha\n",
            "dsh body",
        ),
    );
    write(
        &project.join(".agents/skills/gamma/SKILL.md"),
        &skill_md("gamma", "agents gamma", "", "gamma body"),
    );
    write(
        &project.join(".dsh/skills/beta/SKILL.md"),
        &skill_md("beta", "project beta", "", "project beta body"),
    );
    // Invalid, non-skill and escaping entries are skipped without failing discovery.
    write(
        &project.join(".dsh/skills/broken/SKILL.md"),
        "no frontmatter",
    );
    write(&project.join(".dsh/skills/not-a-skill/README.md"), "hello");
    write(
        &project.join(".agents/skills/escape/SKILL.md"),
        &skill_md("../evil", "bad name", "", "x"),
    );

    let catalog = SkillCatalog::discover(&home, &project).unwrap();
    let names: Vec<&str> = catalog
        .list()
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["alpha", "beta", "gamma"]);

    let alpha_entry = catalog.get("alpha").unwrap();
    assert_eq!(alpha_entry.description, "project dsh alpha");
    assert!(alpha_entry.path.ends_with(
        Path::new(".dsh")
            .join("skills")
            .join("alpha")
            .join("SKILL.md")
    ));
    let alpha = catalog.load("alpha").unwrap();
    assert_eq!(alpha.description, "project dsh alpha");
    assert_eq!(alpha.body, "dsh body");
    assert_eq!(alpha.when_to_use.as_deref(), Some("when alpha"));
    assert_eq!(alpha.path, alpha_entry.path);

    // Project .dsh/skills wins over $DSH_HOME/skills.
    let beta = catalog.load("beta").unwrap();
    assert_eq!(beta.description, "project beta");
    assert_eq!(beta.body, "project beta body");

    let gamma = catalog.load("gamma").unwrap();
    assert_eq!(gamma.description, "agents gamma");
    assert_eq!(gamma.body, "gamma body");

    let error = catalog.load("missing").unwrap_err();
    assert!(error.to_string().contains("missing"), "{error}");
}

#[test]
fn project_agents_root_wins_over_user_home() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    write(
        &home.join("skills/only-user/SKILL.md"),
        &skill_md("only-user", "from home", "", "home body"),
    );
    write(
        &project.join(".agents/skills/only-user/SKILL.md"),
        &skill_md("only-user", "from agents", "", "agents body"),
    );
    write(
        &project.join(".dsh/skills/only-dsh/SKILL.md"),
        &skill_md("only-dsh", "from dsh", "", "dsh body"),
    );
    write(
        &project.join(".agents/skills/only-dsh/SKILL.md"),
        &skill_md("only-dsh", "from agents", "", "agents body"),
    );

    let catalog = SkillCatalog::discover(&home, &project).unwrap();
    assert_eq!(catalog.load("only-user").unwrap().body, "agents body");
    assert_eq!(catalog.load("only-dsh").unwrap().body, "dsh body");
    assert_eq!(catalog.list().len(), 2);
}

#[test]
fn missing_roots_are_empty_and_scan_respects_root_order() {
    let temp = TempDir::new().unwrap();
    let empty = SkillCatalog::discover(
        temp.path().join("missing-home"),
        temp.path().join("missing-project"),
    )
    .unwrap();
    assert!(empty.list().is_empty());

    let first = temp.path().join("first");
    let second = temp.path().join("second");
    write(
        &first.join("shared/SKILL.md"),
        &skill_md("shared", "first", "", "first body"),
    );
    write(
        &second.join("shared/SKILL.md"),
        &skill_md("shared", "second", "", "second body"),
    );
    write(
        &second.join("other/SKILL.md"),
        &skill_md("other", "other", "", "other body"),
    );
    let catalog = SkillCatalog::scan(&[first, second]).unwrap();
    assert_eq!(catalog.load("shared").unwrap().description, "first");
    assert_eq!(catalog.load("other").unwrap().description, "other");
}

#[test]
fn load_rereads_the_file_and_rejects_a_renamed_skill() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    let path = project.join(".dsh/skills/live/SKILL.md");
    write(&path, &skill_md("live", "first", "", "body one"));
    let catalog = SkillCatalog::discover(&home, &project).unwrap();
    assert_eq!(catalog.load("live").unwrap().body, "body one");

    write(&path, &skill_md("live", "first", "", "body two"));
    assert_eq!(catalog.load("live").unwrap().body, "body two");

    write(&path, &skill_md("renamed", "first", "", "body two"));
    let error = catalog.load("live").unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
}

#[test]
fn skill_parse_rejects_path_like_names_and_missing_fields() {
    assert!(Skill::parse("SKILL.md", "---\nname: ../evil\ndescription: x\n---\nbody").is_err());
    assert!(Skill::parse("SKILL.md", "---\nname: ok\n---\nbody").is_err());
    assert!(Skill::parse("SKILL.md", "body only").is_err());
}
