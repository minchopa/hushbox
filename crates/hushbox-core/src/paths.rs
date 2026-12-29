use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    pub profiles_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub socket_path: PathBuf,
}

/// Debug builds only: `HUSHBOX_TEST_DIR` (an absolute path) moves the config,
/// the data and the IPC endpoint of this run there, so a test never meets the
/// installed Hushbox. A release build does not contain the variable name.
#[cfg(debug_assertions)]
pub fn test_dir() -> Option<PathBuf> {
    std::env::var_os("HUSHBOX_TEST_DIR").map(PathBuf::from)
}

#[cfg(not(debug_assertions))]
pub fn test_dir() -> Option<PathBuf> {
    None
}

impl AppPaths {
    fn in_test_dir(root: &Path) -> Self {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let runtime_dir = root.join("run");
        Self {
            config_file: config_dir.join("config.toml"),
            config_dir,
            profiles_dir: data_dir.join("profiles"),
            data_dir,
            socket_path: runtime_dir.join("daemon.sock"),
            runtime_dir,
        }
    }

    pub fn from_env() -> Result<Self, String> {
        if let Some(root) = test_dir() {
            // Never fall back to the real folders because of a typo.
            return match root.is_absolute() {
                true => Ok(Self::in_test_dir(&root)),
                false => Err("HUSHBOX_TEST_DIR must be an absolute path".into()),
            };
        }
        let base = directories::BaseDirs::new()
            .ok_or_else(|| "cannot determine user directories".to_string())?;
        let config_dir = base.config_dir().join("hushbox");
        let data_dir = base.data_dir().join("hushbox");
        let runtime_root = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("runtime"));
        let runtime_dir = if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
            runtime_root.join("hushbox")
        } else {
            runtime_root
        };
        let socket_path = runtime_dir.join("daemon.sock");
        Ok(Self {
            config_file: config_dir.join("config.toml"),
            config_dir,
            profiles_dir: data_dir.join("profiles"),
            data_dir,
            runtime_dir,
            socket_path,
        })
    }

    /// Where the windows were; see `window_state`.
    pub fn window_file(&self) -> PathBuf {
        self.data_dir.join("window.toml")
    }

    pub fn profile_dir(&self, account_id: &str) -> Result<PathBuf, String> {
        crate::config::validate_account_id(account_id)?;
        Ok(self.profiles_dir.join(account_id))
    }

    pub fn ensure_base_dirs(&self) -> Result<(), String> {
        ensure_dir_0700(&self.config_dir).map_err(|e| format!("config dir: {e}"))?;
        ensure_dir_0700(&self.data_dir).map_err(|e| format!("data dir: {e}"))?;
        ensure_dir_0700(&self.profiles_dir).map_err(|e| format!("profiles dir: {e}"))?;
        ensure_dir_0700(&self.runtime_dir).map_err(|e| format!("runtime dir: {e}"))?;
        Ok(())
    }

    pub fn ensure_profile_dir(&self, account_id: &str) -> Result<PathBuf, String> {
        let dir = self.profile_dir(account_id)?;
        ensure_dir_0700(&dir).map_err(|e| format!("profile dir: {e}"))?;
        Ok(dir)
    }
}

pub fn ensure_dir_0700(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    restrict_dir_0700(path)?;
    Ok(())
}

#[cfg(unix)]
pub fn restrict_dir_0700(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let mode = fs::metadata(path)?.permissions().mode() & 0o777;
    if mode != 0o700 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("mode {mode:o} is not 700"),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn restrict_dir_0700(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
pub fn restrict_file_0600(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub fn restrict_file_0600(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dir_holds_every_path() {
        let root = std::env::temp_dir().join("hbx-root");
        let p = AppPaths::in_test_dir(&root);
        for path in [&p.config_dir, &p.config_file, &p.data_dir, &p.profiles_dir, &p.runtime_dir, &p.socket_path] {
            assert!(path.starts_with(&root), "{path:?}");
        }
    }

    #[test]
    fn profile_dir_rejects_traversal() {
        let paths = AppPaths {
            config_dir: PathBuf::new(),
            config_file: PathBuf::new(),
            data_dir: PathBuf::new(),
            profiles_dir: PathBuf::from("/tmp/profiles"),
            runtime_dir: PathBuf::new(),
            socket_path: PathBuf::new(),
        };
        assert!(paths.profile_dir("../escape").is_err());
        assert_eq!(
            paths.profile_dir("acct-1").unwrap(),
            PathBuf::from("/tmp/profiles/acct-1")
        );
    }
}
