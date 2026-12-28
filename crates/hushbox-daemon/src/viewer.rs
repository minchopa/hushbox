use crate::ipc::AuthState;
use hushbox_core::cookie::SecretBytes;
use hushbox_core::ipc::{ViewerMode, TOKEN_LEN};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

pub struct ViewerProc {
    pub pid: u32,
    pub child: Child,
    pub account_id: String,
    pub mode: ViewerMode,
    pub conn_id: Option<u64>,
    pub out_tx: Option<mpsc::Sender<hushbox_core::ipc::IpcMessage>>,
    #[cfg(windows)]
    pub job: Option<usize>,
}

#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    pub fn create_for_process(pid: u32) -> Result<usize, String> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(format!(
                    "CreateJobObjectW: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                let err = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(format!("SetInformationJobObject: {err}"));
            }
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if process.is_null() {
                let err = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(format!("OpenProcess: {err}"));
            }
            let ok = AssignProcessToJobObject(job, process);
            let err = std::io::Error::last_os_error();
            CloseHandle(process);
            if ok == 0 {
                CloseHandle(job);
                return Err(format!("AssignProcessToJobObject: {err}"));
            }
            Ok(job as usize)
        }
    }

    pub fn terminate(job: usize) {
        unsafe {
            let _ = TerminateJobObject(job as HANDLE, 1);
        }
    }

    pub fn close(job: usize) {
        unsafe {
            CloseHandle(job as HANDLE);
        }
    }
}

impl Drop for ViewerProc {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            win_job::close(job);
        }
    }
}

/// Directory of the installed binaries, looked up once: on Linux
/// `current_exe()` follows the renames an update makes.
pub fn install_dir() -> Result<PathBuf, String> {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(dir) = DIR.get() {
        return Ok(dir.clone());
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "cannot determine binary directory".to_string())?;
    Ok(DIR.get_or_init(|| dir.to_path_buf()).clone())
}

pub fn viewer_binary() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("HUSHBOX_VIEWER_PATH") {
        return Ok(PathBuf::from(path));
    }
    let dir = install_dir()?;
    let name = if cfg!(windows) {
        "hushbox-viewer.exe"
    } else {
        "hushbox-viewer"
    };
    let candidate = dir.join(name);
    if !candidate.exists() {
        return Err(format!("viewer binary not found next to daemon: {}", candidate.display()));
    }
    Ok(candidate)
}

fn viewer_args(
    mode: ViewerMode,
    account_id: &str,
    initial_url: Option<&str>,
    hidden: bool,
) -> Vec<String> {
    let mode_arg = match mode {
        ViewerMode::View => "view",
        ViewerMode::Fetch => "fetch",
        ViewerMode::Settings => "settings",
        ViewerMode::Inbox => "inbox",
    };
    let mut args = vec![
        mode_arg.to_string(),
        "--account".to_string(),
        account_id.to_string(),
    ];
    if let Some(url) = initial_url {
        args.push("--initial-url".to_string());
        args.push(url.to_string());
    }
    if hidden {
        args.push("--hidden".to_string());
    }
    args
}

fn viewer_command(
    binary: &Path,
    mode: ViewerMode,
    account_id: &str,
    initial_url: Option<&str>,
    hidden: bool,
    mock_base: Option<&str>,
) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args(viewer_args(mode, account_id, initial_url, hidden))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(base) = mock_base {
        cmd.env("HUSHBOX_ENTRY_URL", format!("{base}/entry"));
        cmd.env("HUSHBOX_FEED_URL", format!("{base}/u/0/feed/atom"));
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    // Never attach or open a console for the viewer, even in a debug build.
    #[cfg(windows)]
    {
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    cmd
}

/// `hidden`: the main window stays hidden, because only a draft is wanted.
pub async fn spawn_viewer(
    auth: &AuthState,
    account_id: &str,
    mode: ViewerMode,
    initial_url: Option<&str>,
    hidden: bool,
    mock_base: Option<&str>,
) -> Result<ViewerProc, String> {
    let binary = viewer_binary()?;
    let mut token = [0u8; TOKEN_LEN];
    getrandom::fill(&mut token).map_err(|e| format!("token rng: {e}"))?;
    let secret = SecretBytes::new(token.to_vec());
    auth.set(secret, account_id.to_string(), mode);

    let mut cmd = viewer_command(&binary, mode, account_id, initial_url, hidden, mock_base);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("viewer spawn: {e}"))?;
    let pid = child.id().unwrap_or(0);

    // Windows: assign the child to the kill-on-close Job Object BEFORE any
    // stdin token bytes are sent, so a viewer that has not been hardened can
    // never proceed to token handling or WebView2 startup.
    #[cfg(windows)]
    let job = match win_job::create_for_process(pid) {
        Ok(job) => Some(job),
        Err(e) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            auth.clear_for(mode);
            token.fill(0);
            return Err(format!("viewer job object: {e}"));
        }
    };

    let token_res = if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        match async {
            stdin.write_all(&token).await?;
            stdin.shutdown().await
        }
        .await
        {
            Ok(()) => Ok(()),
            Err(e) => Err(format!("token write: {e}")),
        }
    } else {
        Err("viewer stdin unavailable".to_string())
    };
    token.fill(0);
    if let Err(e) = token_res {
        #[cfg(windows)]
        if let Some(job) = job {
            win_job::terminate(job);
            win_job::close(job);
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
        auth.clear_for(mode);
        return Err(e);
    }
    Ok(ViewerProc {
        pid,
        child,
        account_id: account_id.to_string(),
        mode,
        conn_id: None,
        out_tx: None,
        #[cfg(windows)]
        job,
    })
}

pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        if pid > 1 {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

pub fn kill_proc(proc: &mut ViewerProc) {
    kill_process_group(proc.pid);
    #[cfg(windows)]
    if let Some(job) = proc.job {
        win_job::terminate(job);
    }
    let _ = proc.child.start_kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg_strings(args: &[String]) -> Vec<&str> {
        args.iter().map(String::as_str).collect()
    }

    #[test]
    fn viewer_args_pass_only_the_selected_initial_url() {
        let selected = "https://mail.google.com/mail/u/2/";
        let args = viewer_args(ViewerMode::View, "main", Some(selected), false);
        assert_eq!(
            arg_strings(&args),
            vec!["view", "--account", "main", "--initial-url", selected]
        );
        assert!(!args.iter().any(|a| a.contains("/mail/u/0/")));
        assert_eq!(
            arg_strings(&viewer_args(ViewerMode::View, "main", None, false)),
            vec!["view", "--account", "main"]
        );
        assert_eq!(
            arg_strings(&viewer_args(ViewerMode::Fetch, "main", None, false)),
            vec!["fetch", "--account", "main"]
        );
        assert_eq!(
            arg_strings(&viewer_args(ViewerMode::Settings, "settings", None, false)),
            vec!["settings", "--account", "settings"]
        );
    }
}
