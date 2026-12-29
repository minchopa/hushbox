//! What the settings screen shows and changes. The daemon owns the values;
//! the viewer only passes these types between its local page and the daemon.

use crate::preview::PreviewMode;
use serde::{Deserialize, Serialize};

/// Profile id of the settings window. It never shares a WebView profile (and
/// so no cookies) with the Gmail window.
pub const SETTINGS_PROFILE_ID: &str = "settings";

/// Limits for a grace period chosen on the settings screen. `--grace-secs`
/// shares the upper one; the file itself accepts any value above zero.
pub const MIN_GRACE_SECS: u64 = 10;
pub const MAX_GRACE_SECS: u64 = 24 * 60 * 60;

/// One change, applied and saved on its own.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "key", content = "value", rename_all = "snake_case")]
pub enum SettingChange {
    UpdateCheck(bool),
    Notifications(bool),
    NotificationPreview(PreviewMode),
    GraceSecs(u64),
    Autostart(bool),
    /// Add a sender to the `mute` list: an address or a domain.
    Mute(String),
    /// Remove one entry of the list.
    Unmute(String),
}

/// A sender is an address, so it is never written out.
impl std::fmt::Debug for SettingChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UpdateCheck(on) => write!(f, "UpdateCheck({on})"),
            Self::Notifications(on) => write!(f, "Notifications({on})"),
            Self::NotificationPreview(mode) => write!(f, "NotificationPreview({mode:?})"),
            Self::GraceSecs(secs) => write!(f, "GraceSecs({secs})"),
            Self::Autostart(on) => write!(f, "Autostart({on})"),
            Self::Mute(_) => write!(f, "Mute"),
            Self::Unmute(_) => write!(f, "Unmute"),
        }
    }
}

impl SettingChange {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::GraceSecs(secs) if !(MIN_GRACE_SECS..=MAX_GRACE_SECS).contains(secs) => Err(
                format!("grace_secs must be between {MIN_GRACE_SECS} and {MAX_GRACE_SECS}"),
            ),
            Self::Mute(entry) if crate::mute::normalize(entry).is_none() => {
                Err("not an address or a domain".into())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutostartState {
    On,
    Off,
    /// Registered, but for a Hushbox in another folder.
    OtherPath,
    /// This system has no start-at-login support in Hushbox.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateStatus {
    /// Never asks GitHub in this run (`--mock`).
    Unavailable,
    /// `update_check = false`.
    Off,
    /// No newer release is known.
    Idle,
    Checking,
    /// `manual`: only the release page can be offered.
    Available { version: String, manual: bool },
    Downloading { version: String, percent: u8 },
    /// Downloaded and verified; installs once Gmail is closed.
    Waiting { version: String },
    Installing { version: String },
    /// `message` is for the user, `reason` the updater's own words.
    Failed { version: String, message: String, reason: String, rolled_back: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateView {
    pub status: UpdateStatus,
    /// Unix seconds of the last completed request; 0: never.
    pub last_check: u64,
    /// The last request brought no answer.
    pub last_failed: bool,
    /// Why, for the user and in the updater's own words. Empty after a restart.
    pub check_message: String,
    pub check_reason: String,
    /// Unix seconds from which an explicit check is accepted.
    pub check_after: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsState {
    /// Version of the running daemon.
    pub version: String,
    pub update_check: bool,
    pub notifications: bool,
    pub notification_preview: PreviewMode,
    pub grace_secs: u64,
    pub autostart: AutostartState,
    /// Senders without a notification, as the config file lists them.
    #[serde(default)]
    pub mute: Vec<String>,
    pub update: UpdateView,
    /// Why the last change was not saved.
    pub error: Option<String>,
    /// Set only in the answer to a test notification: whether the desktop
    /// took it. It cannot tell whether the user saw it.
    pub test_sent: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_format_matches_the_settings_page() {
        let parse = |s: &str| serde_json::from_str::<SettingChange>(s);
        assert_eq!(
            parse(r#"{"key":"update_check","value":false}"#).unwrap(),
            SettingChange::UpdateCheck(false)
        );
        assert_eq!(
            parse(r#"{"key":"grace_secs","value":60}"#).unwrap(),
            SettingChange::GraceSecs(60)
        );
        assert_eq!(
            parse(r#"{"key":"notification_preview","value":"subject"}"#).unwrap(),
            SettingChange::NotificationPreview(PreviewMode::Subject)
        );
        assert_eq!(
            parse(r#"{"key":"unmute","value":"news@shop.example"}"#).unwrap(),
            SettingChange::Unmute("news@shop.example".into())
        );
        for bad in [
            r#"{"key":"unmute","value":1}"#,
            r#"{"key":"notification_preview","value":"everything"}"#,
            r#"{"key":"grace_secs","value":-1}"#,
            r#"{"key":"grace_secs","value":"60"}"#,
            r#"{"key":"poll_secs","value":1}"#,
            r#"{"key":"notifications"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_sender_is_never_written_out() {
        let sender = "secret@shop.example".to_string();
        for change in [SettingChange::Mute(sender.clone()), SettingChange::Unmute(sender)] {
            let text = format!("{change:?}");
            assert!(!text.contains("secret") && !text.contains("shop"), "{text}");
        }
        assert!(SettingChange::Mute("shop.example".into()).validate().is_ok());
        assert!(SettingChange::Mute("not an address".into()).validate().is_err());
        // What is already in the file can always be removed.
        assert!(SettingChange::Unmute("not an address".into()).validate().is_ok());
    }

    #[test]
    fn grace_period_has_limits() {
        assert!(SettingChange::GraceSecs(MIN_GRACE_SECS).validate().is_ok());
        assert!(SettingChange::GraceSecs(MAX_GRACE_SECS).validate().is_ok());
        assert!(SettingChange::GraceSecs(0).validate().is_err());
        assert!(SettingChange::GraceSecs(u64::MAX).validate().is_err());
    }
}
