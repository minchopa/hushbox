//! Windows user identity helpers shared by the daemon and the viewer.

use std::ffi::c_void;
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Named pipe name of the daemon for the current user: `hushbox-<user SID>`.
/// The SID is unique per account, unlike USERNAME, and is plain ASCII.
/// A debug run with `HUSHBOX_TEST_DIR` gets a pipe of its own.
pub fn pipe_name() -> Result<String, String> {
    let name = format!("hushbox-{}", current_user_sid()?);
    Ok(match crate::paths::test_dir() {
        Some(dir) => {
            use std::hash::{Hash, Hasher};
            // Fixed keys: the daemon and the viewer get the same name.
            let mut hasher = std::hash::DefaultHasher::new();
            dir.hash(&mut hasher);
            format!("{name}-test-{:016x}", hasher.finish())
        }
        None => name,
    })
}

/// String SID (S-1-5-21-...) of the user running this process.
pub fn current_user_sid() -> Result<String, String> {
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    unsafe { token_user_sid(GetCurrentProcess()) }
}

/// String SID of the user that owns process `pid`.
pub fn process_user_sid(pid: u32) -> Result<String, String> {
    // SAFETY: the process handle is checked and closed on every path.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return Err(format!("OpenProcess: {}", std::io::Error::last_os_error()));
        }
        let result = token_user_sid(process);
        CloseHandle(process);
        result
    }
}

/// # Safety
/// `process` must be a valid process handle with query access.
unsafe fn token_user_sid(process: HANDLE) -> Result<String, String> {
    let mut token: HANDLE = std::ptr::null_mut();
    if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
        return Err(format!("OpenProcessToken: {}", std::io::Error::last_os_error()));
    }
    let mut len = 0u32;
    let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
    if len == 0 {
        let err = std::io::Error::last_os_error();
        CloseHandle(token);
        return Err(format!("GetTokenInformation(size): {err}"));
    }
    // u64 elements keep the TOKEN_USER header aligned.
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    let ok = GetTokenInformation(
        token,
        TokenUser,
        buffer.as_mut_ptr() as *mut c_void,
        len,
        &mut len,
    );
    let err = std::io::Error::last_os_error();
    CloseHandle(token);
    if ok == 0 {
        return Err(format!("GetTokenInformation: {err}"));
    }
    let token_user = &*(buffer.as_ptr() as *const TOKEN_USER);
    let mut sid_ptr: *mut u16 = std::ptr::null_mut();
    if ConvertSidToStringSidW(token_user.User.Sid, &mut sid_ptr) == 0 {
        return Err(format!(
            "ConvertSidToStringSidW: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut n = 0usize;
    while *sid_ptr.add(n) != 0 {
        n += 1;
    }
    let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_ptr, n));
    LocalFree(sid_ptr as _);
    if sid.is_empty() {
        Err("empty user SID".into())
    } else {
        Ok(sid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_uses_the_user_sid() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"));
        assert_eq!(pipe_name().unwrap(), format!("hushbox-{sid}"));
        assert_eq!(process_user_sid(std::process::id()).unwrap(), sid);
    }
}
