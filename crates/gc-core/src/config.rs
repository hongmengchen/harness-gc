use serde::Deserialize;
use std::{env, path::PathBuf, time::Duration};

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub version: Option<u8>,
    pub scan: ScanOptions,
    pub worktrees: Worktrees,
    pub runtime: Runtime,
    pub claude: Claude,
    pub opencode: OpenCode,
    pub context_mode: ContextMode,
    pub exclude: Exclusions,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanOptions {
    pub code_roots: Vec<PathBuf>,
    pub older: String,
    pub worktree_older: String,
    pub min_age: String,
    pub max_threads: usize,
}
impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            code_roots: if cfg!(windows) {
                vec![r"C:\1-work\hmck".into(), r"C:\2-code".into()]
            } else {
                vec![]
            },
            worktree_older: "7d".into(),
            older: "30d".into(),
            min_age: "24h".into(),
            max_threads: 8,
        }
    }
}
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Worktrees {
    pub codex: bool,
    pub claude: bool,
    pub cursor: bool,
}
impl Default for Worktrees {
    fn default() -> Self {
        Self {
            codex: true,
            claude: true,
            cursor: true,
        }
    }
}
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Runtime {
    pub pyinstaller: bool,
    pub playwright_temp: bool,
    pub playwright_browsers: bool,
}
impl Default for Runtime {
    fn default() -> Self {
        Self {
            pyinstaller: true,
            playwright_temp: true,
            playwright_browsers: false,
        }
    }
}
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Claude {
    pub debug_older: String,
    pub shell_snapshots_older: String,
    pub file_history_older: String,
    pub large_session_mb: u64,
}
impl Default for Claude {
    fn default() -> Self {
        Self {
            debug_older: "14d".into(),
            shell_snapshots_older: "30d".into(),
            file_history_older: "30d".into(),
            large_session_mb: 100,
        }
    }
}
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenCode {
    pub snapshot_warning_mb: u64,
}
impl Default for OpenCode {
    fn default() -> Self {
        Self {
            snapshot_warning_mb: 1024,
        }
    }
}
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextMode {
    pub database_warning_mb: u64,
}
impl Default for ContextMode {
    fn default() -> Self {
        Self {
            database_warning_mb: 256,
        }
    }
}
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Exclusions {
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Scope {
    pub home: PathBuf,
    pub temp: PathBuf,
    pub local_app_data: Option<PathBuf>,
    pub category: Option<String>,
    pub rule: Option<String>,
}
impl Scope {
    pub fn system() -> Result<Self, String> {
        Ok(Self {
            home: env::home_dir().ok_or("cannot determine home directory")?,
            temp: env::temp_dir(),
            local_app_data: env::var_os("LOCALAPPDATA").map(PathBuf::from),
            category: None,
            rule: None,
        })
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| format!("invalid config: {e}"))?;
        config.validate()?;
        Ok(config)
    }
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.version.is_some_and(|v| v != 1) {
            return Err("unsupported config version".into());
        }
        if !(1..=64).contains(&self.scan.max_threads) {
            return Err("max_threads must be in 1..64".into());
        }
        for value in [
            &self.scan.older,
            &self.scan.worktree_older,
            &self.scan.min_age,
            &self.claude.debug_older,
            &self.claude.shell_snapshots_older,
            &self.claude.file_history_older,
        ] {
            humantime::parse_duration(value).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub(crate) fn age(&self, rule: &str) -> Duration {
        let value = match rule {
            "codex.worktree" | "claude.worktree" | "cursor.worktree" => &self.scan.worktree_older,
            "runtime.pyinstaller" | "runtime.playwright" => &self.scan.min_age,
            "claude.debug" => &self.claude.debug_older,
            "claude.shell_snapshots" => &self.claude.shell_snapshots_older,
            "claude.file_history" => &self.claude.file_history_older,
            _ => &self.scan.older,
        };
        humantime::parse_duration(value).expect("validated duration")
    }
}
