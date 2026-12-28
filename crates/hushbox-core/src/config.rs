use crate::preview::PreviewMode;
use crate::settings::SettingChange;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_POLL_SECS: u64 = 60;
pub const DEFAULT_GRACE_SECS: u64 = 10;
/// The default before the list window. Those versions wrote it into the file
/// with the first changed setting, so there it is not a choice of the user.
const OLD_DEFAULT_GRACE_SECS: u64 = 180;

/// Longest wait made from a configured number of seconds (100 years). The file
/// accepts any number above zero, but a clock cannot count that far ahead.
const MAX_WAIT_SECS: u64 = 100 * 365 * 24 * 60 * 60;

/// A wait of `secs` that can be added to the current time without overflow.
/// Every wait made from a value of the config file goes through this.
pub fn wait_secs(secs: u64) -> Duration {
    Duration::from_secs(secs.min(MAX_WAIT_SECS))
}

fn default_poll_secs() -> u64 {
    DEFAULT_POLL_SECS
}

fn default_grace_secs() -> u64 {
    DEFAULT_GRACE_SECS
}

fn default_true() -> bool {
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
    #[serde(default = "default_true")]
    pub update_check: bool,
    /// Desktop notifications for new mail, sign-in and updates.
    #[serde(default = "default_true")]
    pub notifications: bool,
    /// How much of a new mail its notification shows.
    #[serde(default)]
    pub notification_preview: PreviewMode,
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
            notifications: true,
            notification_preview: PreviewMode::default(),
            accounts: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mut cfg: Config = toml::from_str(&text).map_err(|e| format!("config parse: {e}"))?;
                // Every version with the new default also writes this key.
                let old_file = !toml::from_str::<toml::Table>(&text).is_ok_and(|t| t.contains_key("notification_preview"));
                if old_file && cfg.grace_secs == OLD_DEFAULT_GRACE_SECS {
                    cfg.grace_secs = DEFAULT_GRACE_SECS;
                }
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

    /// Applies one change from the settings screen. `Autostart` is not part
    /// of this file: the operating system keeps it.
    pub fn apply(&mut self, change: SettingChange) {
        match change {
            SettingChange::UpdateCheck(on) => self.update_check = on,
            SettingChange::Notifications(on) => self.notifications = on,
            SettingChange::NotificationPreview(mode) => self.notification_preview = mode,
            SettingChange::GraceSecs(secs) => self.grace_secs = secs,
            SettingChange::Autostart(_) => {}
        }
    }

    /// Saves one change to the file at `path`. The file is read again first,
    /// so values of this run only (`--grace-secs`, `--mock`) are never written
    /// and an edit made by hand since the start is kept. A file that cannot be
    /// read is left alone.
    pub fn change_file(path: &Path, change: SettingChange) -> Result<(), String> {
        change.validate()?;
        let mut cfg = Self::load(path)?;
        if !cfg.accounts.is_empty() {
            // save() drops these; an unfinished migration still needs them.
            return Err("config still lists accounts to migrate; restart Hushbox first".into());
        }
        cfg.apply(change);
        cfg.save(path)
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
            notifications: false,
            notification_preview: PreviewMode::Hidden,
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
    fn switches_are_on_unless_turned_off() {
        assert!(toml::from_str::<Config>("").unwrap().notifications);
        assert!(toml::from_str::<Config>("").unwrap().update_check);
        assert!(!toml::from_str::<Config>("update_check = false").unwrap().update_check);
    }

    #[test]
    fn a_file_from_before_the_preview_setting_still_works() {
        let old = "poll_secs = 60\ngrace_secs = 180\nupdate_check = true\nnotifications = true\n";
        assert_eq!(toml::from_str::<Config>(old).unwrap().notification_preview, PreviewMode::Full);
        let set = |v: &str| toml::from_str::<Config>(&format!("{old}notification_preview = \"{v}\"\n"));
        assert_eq!(set("hidden").unwrap().notification_preview, PreviewMode::Hidden);
        // Never guess: a typing mistake must not show what should be hidden.
        assert!(set("hiden").is_err());
    }

    #[test]
    fn the_old_default_wait_becomes_the_new_one() {
        let path = std::env::temp_dir().join(format!("hbx-cfg-grace-{}.toml", std::process::id()));
        let grace = |text: &str| {
            fs::write(&path, text).unwrap();
            Config::load(&path).unwrap().grace_secs
        };
        assert_eq!(grace("poll_secs = 60\n"), DEFAULT_GRACE_SECS);
        assert_eq!(grace("grace_secs = 180\n"), DEFAULT_GRACE_SECS);
        assert_eq!(grace("grace_secs = 60\n"), 60);
        // Chosen in this version.
        assert_eq!(grace("grace_secs = 180\nnotification_preview = \"full\"\n"), 180);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn change_file_changes_one_value_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("hbx-cfg-change-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = fs::remove_dir_all(&dir);
        // No file yet: the defaults plus the change.
        Config::change_file(&path, SettingChange::UpdateCheck(false)).unwrap();
        assert_eq!(
            Config::load(&path).unwrap(),
            Config { update_check: false, ..Config::default() }
        );
        // Edited by hand while the daemon runs.
        fs::write(&path, "poll_secs = 90\ngrace_secs = 45\n").unwrap();
        Config::change_file(&path, SettingChange::Notifications(false)).unwrap();
        Config::change_file(&path, SettingChange::GraceSecs(600)).unwrap();
        let notification_preview = PreviewMode::Subject;
        Config::change_file(&path, SettingChange::NotificationPreview(notification_preview)).unwrap();
        assert_eq!(
            Config::load(&path).unwrap(),
            Config { poll_secs: 90, grace_secs: 600, notifications: false, notification_preview, ..Config::default() }
        );
        // Refused, and the file stays as it is.
        assert!(Config::change_file(&path, SettingChange::GraceSecs(0)).is_err());
        assert_eq!(Config::load(&path).unwrap().grace_secs, 600);
        for text in ["poll_secs = ", "[[accounts]]\nid = \"a\"\nname = \"A\"\n"] {
            fs::write(&path, text).unwrap();
            assert!(Config::change_file(&path, SettingChange::UpdateCheck(true)).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn huge_waits_are_read_and_never_overflow_the_clock() {
        let cfg: Config =
            toml::from_str("poll_secs = 9223372036854775807\ngrace_secs = 9223372036854775807").unwrap();
        cfg.validate().unwrap();
        let now = std::time::Instant::now();
        for secs in [cfg.poll_secs, cfg.grace_secs, u64::MAX] {
            assert!(now + wait_secs(secs) > now);
        }
        assert_eq!(wait_secs(DEFAULT_GRACE_SECS), Duration::from_secs(DEFAULT_GRACE_SECS));
    }

    #[test]
    fn rejects_bad_account_ids() {
        assert!(validate_account_id("acct-abc_123").is_ok());
        assert!(validate_account_id("../evil").is_err());
        assert!(validate_account_id("").is_err());
    }
}
