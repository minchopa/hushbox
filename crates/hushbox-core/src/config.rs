use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const DEFAULT_POLL_SECS: u64 = 60;
pub const DEFAULT_GRACE_SECS: u64 = 180;

fn default_poll_secs() -> u64 {
    DEFAULT_POLL_SECS
}

fn default_grace_secs() -> u64 {
    DEFAULT_GRACE_SECS
}

fn default_update_check() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountConfig {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    #[serde(default = "default_poll_secs")]
    pub poll_secs: u64,
    #[serde(default = "default_grace_secs")]
    pub grace_secs: u64,
    /// Ask GitHub once a day for a newer release. `false`: no request at all.
    #[serde(default = "default_update_check")]
    pub update_check: bool,
    /// Per-account profiles of versions before the shared session. Read
    /// once for the migration, then dropped from the file.
    #[serde(default, skip_serializing)]
    pub accounts: Vec<AccountConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll_secs: DEFAULT_POLL_SECS,
            grace_secs: DEFAULT_GRACE_SECS,
            update_check: true,
            accounts: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let cfg: Config = toml::from_str(&text).map_err(|e| format!("config parse: {e}"))?;
                cfg.validate()?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("config read: {e}")),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            crate::paths::ensure_dir_0700(parent).map_err(|e| format!("config dir: {e}"))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| format!("config encode: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text).map_err(|e| format!("config write: {e}"))?;
        crate::paths::restrict_file_0600(&tmp).map_err(|e| format!("config perms: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("config rename: {e}"))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.poll_secs == 0 {
            return Err("poll_secs must be > 0".into());
        }
        if self.grace_secs == 0 {
            return Err("grace_secs must be > 0".into());
        }
        let mut seen = Vec::new();
        for account in &self.accounts {
            validate_account_id(&account.id)?;
            if seen.contains(&account.id) {
                return Err(format!("duplicate account id {}", account.id));
            }
            seen.push(account.id.clone());
            if account.name.trim().is_empty() {
                return Err("account name must not be empty".into());
            }
            if let Some(p) = account.poll_secs {
                if p == 0 {
                    return Err("account poll_secs must be > 0".into());
                }
            }
        }
        Ok(())
    }

    pub fn account(&self, id: &str) -> Option<&AccountConfig> {
        self.accounts.iter().find(|a| a.id == id)
    }

    pub fn account_poll_secs(&self, account: &AccountConfig) -> u64 {
        account.poll_secs.unwrap_or(self.poll_secs)
    }
}

pub fn validate_account_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("invalid account id length".into());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("account id has invalid characters".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_config() {
        let dir = std::env::temp_dir().join(format!("gd-cfg-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = fs::remove_dir_all(&dir);
        let cfg = Config {
            poll_secs: 30,
            grace_secs: 120,
            update_check: false,
            accounts: vec![AccountConfig {
                id: "acct-1".into(),
                name: "Personal".into(),
                poll_secs: Some(45),
            }],
        };
        cfg.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        // Legacy per-account entries are read but never written back.
        assert_eq!(loaded, Config { accounts: Vec::new(), ..cfg.clone() });
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("cookie"));
        assert!(!text.contains("token"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_check_is_on_unless_turned_off() {
        assert!(toml::from_str::<Config>("").unwrap().update_check);
        assert!(!toml::from_str::<Config>("update_check = false").unwrap().update_check);
    }

    #[test]
    fn rejects_bad_account_ids() {
        assert!(validate_account_id("acct-abc_123").is_ok());
        assert!(validate_account_id("../evil").is_err());
        assert!(validate_account_id("").is_err());
    }
}
