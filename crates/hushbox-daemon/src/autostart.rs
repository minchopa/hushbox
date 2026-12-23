//! Start at login. On Windows this is the `Hushbox` value under the user's
//! Run key; the registry is the only place that holds it, so the settings
//! screen and Task Manager cannot disagree. Not supported elsewhere yet.

use hushbox_core::settings::AutostartState;

#[cfg(windows)]
pub use win::Autostart;

#[cfg(not(windows))]
pub struct Autostart;

#[cfg(not(windows))]
impl Autostart {
    pub fn new(_daemon: std::path::PathBuf) -> Self {
        Self
    }

    pub fn state(&self) -> AutostartState {
        AutostartState::Unsupported
    }

    pub fn set(&self, _on: bool) -> Result<(), String> {
        Err("start at login is not supported on this system".into())
    }
}

/// The program of a Run command line: the quoted part, or everything up to
/// the first `.exe`.
#[cfg(any(windows, test))]
fn command_program(command: &str) -> &str {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next().unwrap_or(rest);
    }
    match command.to_ascii_lowercase().find(".exe") {
        Some(at) => &command[..at + 4],
        None => command,
    }
}

#[cfg(windows)]
mod win {
    use super::{command_program, AutostartState};
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
        RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
    };

    const VALUE: &str = "Hushbox";
    const CURRENT_VERSION: &str = r"Software\Microsoft\Windows\CurrentVersion";

    pub struct Autostart {
        daemon: PathBuf,
        run_key: String,
        /// Task Manager keeps its own on/off switch here.
        approved_key: String,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn check(what: &str, rc: u32) -> Result<(), String> {
        match rc {
            ERROR_SUCCESS => Ok(()),
            rc => Err(format!("{what}: {}", std::io::Error::from_raw_os_error(rc as i32))),
        }
    }

    /// `None`: the value does not exist, has another type or is too long.
    fn read(key: &str, flags: u32, buffer: &mut [u16]) -> Option<usize> {
        let mut bytes = std::mem::size_of_val(buffer) as u32;
        // SAFETY: NUL-terminated names; `bytes` is the real size of `buffer`.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(key).as_ptr(),
                wide(VALUE).as_ptr(),
                flags,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        (rc == ERROR_SUCCESS).then_some(bytes as usize)
    }

    fn delete(key: &str) -> Result<(), String> {
        // SAFETY: NUL-terminated names.
        let rc = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(VALUE).as_ptr())
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check("registry delete", rc)
    }

    impl Autostart {
        pub fn new(daemon: PathBuf) -> Self {
            // A test run must never touch the real Run key.
            match hushbox_core::paths::test_dir() {
                Some(_) => Self::under(daemon, r"Software\Hushbox-test"),
                None => Self::under(daemon, CURRENT_VERSION),
            }
        }

        fn under(daemon: PathBuf, root: &str) -> Self {
            Self {
                daemon,
                run_key: format!(r"{root}\Run"),
                approved_key: format!(r"{root}\Explorer\StartupApproved\Run"),
            }
        }

        fn command(&self) -> Option<String> {
            let mut buffer = [0u16; 2048];
            let bytes = read(&self.run_key, RRF_RT_REG_SZ, &mut buffer)?;
            let text = String::from_utf16_lossy(&buffer[..bytes / 2]);
            Some(text.trim_end_matches('\0').to_string())
        }

        /// An odd first byte means "switched off in Task Manager".
        fn switched_off(&self) -> bool {
            let mut buffer = [0u16; 32];
            read(&self.approved_key, RRF_RT_REG_BINARY, &mut buffer)
                .is_some_and(|bytes| bytes > 0 && buffer[0] & 1 == 1)
        }

        pub fn state(&self) -> AutostartState {
            let Some(command) = self.command() else {
                return AutostartState::Off;
            };
            if self.switched_off() {
                return AutostartState::Off;
            }
            let ours = self.daemon.to_string_lossy().to_lowercase();
            if command_program(&command).to_lowercase() == ours {
                AutostartState::On
            } else {
                AutostartState::OtherPath
            }
        }

        pub fn set(&self, on: bool) -> Result<(), String> {
            if !on {
                return delete(&self.run_key);
            }
            if self.state() == AutostartState::On {
                return Ok(());
            }
            let value = wide(&format!("\"{}\"", self.daemon.display()));
            // SAFETY: NUL-terminated names; the length is that of `value`.
            let rc = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    wide(&self.run_key).as_ptr(),
                    wide(VALUE).as_ptr(),
                    REG_SZ,
                    value.as_ptr().cast(),
                    std::mem::size_of_val(&value[..]) as u32,
                )
            };
            check("registry write", rc)?;
            delete(&self.approved_key)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::Registry::{RegDeleteTreeW, REG_BINARY};

        /// Works under a scratch key, never under the real Run key.
        #[test]
        fn run_value_round_trip() {
            let root = format!(r"Software\Hushbox-unit-test-{}", std::process::id());
            let here = Autostart::under(PathBuf::from(r"C:\한글 폴더\hushbox-daemon.exe"), &root);
            let moved = Autostart::under(PathBuf::from(r"D:\new\hushbox-daemon.exe"), &root);
            assert_eq!(here.state(), AutostartState::Off);
            here.set(false).unwrap();

            here.set(true).unwrap();
            assert_eq!(here.state(), AutostartState::On);
            assert_eq!(here.command().unwrap(), r#""C:\한글 폴더\hushbox-daemon.exe""#);
            assert_eq!(moved.state(), AutostartState::OtherPath);

            // Switched off in Task Manager, then on again here.
            let off = [3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            // SAFETY: NUL-terminated names and the length of `off`.
            let rc = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    wide(&here.approved_key).as_ptr(),
                    wide(VALUE).as_ptr(),
                    REG_BINARY,
                    off.as_ptr().cast(),
                    off.len() as u32,
                )
            };
            assert_eq!(rc, ERROR_SUCCESS);
            assert_eq!(here.state(), AutostartState::Off);
            here.set(true).unwrap();
            assert_eq!(here.state(), AutostartState::On);

            moved.set(true).unwrap();
            assert_eq!(moved.state(), AutostartState::On);
            moved.set(false).unwrap();
            assert_eq!(here.state(), AutostartState::Off);
            // SAFETY: a NUL-terminated name of the scratch key made above.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&root).as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::command_program;

    #[test]
    fn finds_the_program_of_a_command() {
        assert_eq!(command_program(r#""C:\a b\x.exe" --show"#), r"C:\a b\x.exe");
        assert_eq!(command_program(r"C:\a b\x.EXE --show"), r"C:\a b\x.EXE");
        assert_eq!(command_program("other"), "other");
        assert_eq!(command_program(""), "");
    }
}
