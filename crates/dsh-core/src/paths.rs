use std::path::{Path, PathBuf};

/// Filesystem layout of a DeepSeek Harness home, compatible with upstream defaults.
#[derive(Debug, Clone)]
pub struct DshPaths {
    home: PathBuf,
}

impl DshPaths {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn from_env() -> Self {
        if let Ok(home) = std::env::var("DSH_HOME") {
            if !home.trim().is_empty() {
                return Self::new(home);
            }
        }
        let user = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::new(user.join(".dsh"))
    }

    pub fn home(&self) -> &Path {
        &self.home
    }
    pub fn sessions(&self) -> PathBuf {
        self.home.join("sessions")
    }
    pub fn profiles(&self) -> PathBuf {
        self.home.join("profiles")
    }
    pub fn profile_dir(&self, profile: &str) -> PathBuf {
        self.profiles().join(profile)
    }
    pub fn storages(&self) -> PathBuf {
        self.home.join("storages")
    }
    pub fn credentials_file(&self) -> PathBuf {
        self.home.join(".credentials.yaml")
    }
    pub fn workspace_file(&self) -> PathBuf {
        self.storages().join("workspace.json")
    }
    pub fn plugins(&self) -> PathBuf {
        self.home.join("plugins")
    }
    pub fn skills(&self) -> PathBuf {
        self.home.join("skills")
    }
    pub fn cache(&self) -> PathBuf {
        self.home.join("cache")
    }
    pub fn attachments(&self) -> PathBuf {
        self.home.join("attachments")
    }
    pub fn logs(&self) -> PathBuf {
        self.home.join("logs")
    }
    pub fn default_workspace(&self) -> PathBuf {
        if let Some(path) = std::env::var_os("DSH_DEFAULT_WORKSPACE") {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
        let docs = dirs::document_dir().unwrap_or_else(|| self.home.clone());
        docs.join("deepseek-harness").join("default-workspace")
    }
    pub fn ensure_base(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.home.join("sessions"))?;
        std::fs::create_dir_all(self.storages())?;
        std::fs::create_dir_all(self.profiles())?;
        Ok(())
    }

    /// Upstream readable project directory name: `--<sanitized-cwd>--`.
    pub fn project_dir_name(cwd: &Path) -> String {
        let raw = cwd.to_string_lossy();
        let mut out = String::with_capacity(raw.len() + 4);
        out.push_str("--");
        let mut last_dash = false;
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                out.push(ch);
                last_dash = ch == '-';
            } else if !last_dash {
                out.push('-');
                last_dash = true;
            }
        }
        while out.ends_with('-') {
            out.pop();
        }
        out.push_str("--");
        out
    }

    pub fn session_dir(&self, cwd: &Path, session_id: &str) -> PathBuf {
        self.sessions()
            .join(Self::project_dir_name(cwd))
            .join(session_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_dir_matches_upstream_examples() {
        assert_eq!(
            DshPaths::project_dir_name(Path::new(r"C:\Users\ASUS\projects\Deepseek-Harness-Rust")),
            "--C-Users-ASUS-projects-Deepseek-Harness-Rust--"
        );
    }
}
