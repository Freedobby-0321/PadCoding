//! What differs between Windows and the rest: stopping processes, and running helpers without a console window.

use std::ffi::OsStr;
use std::process::Command;

/// Asks a process to end (SIGTERM; Windows has only "end it now").
#[cfg(unix)]
pub fn stop_process(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) && pid > 0 {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

#[cfg(windows)]
pub fn stop_process(pid: u32) {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess}};
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

/// A helper program that never flashes a console window (the tray app has none).
pub fn quiet_command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// Trimmed standard output, or None if it could not run or failed.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = quiet_command(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The program name of a running process ("cloudflared", "cloudflared.exe"), in lower case.
pub fn process_name(pid: u32) -> Option<String> {
    let pid = pid.to_string();
    let name = if cfg!(windows) {
        output("tasklist", &["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])?.strip_prefix('"')?.split('"').next()?.to_owned()
    } else {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().or_else(|| output("ps", &["-p", &pid, "-o", "comm="]))?
    };
    let name = name.trim().rsplit('/').next()?.to_lowercase();
    (!name.is_empty()).then_some(name)
}

pub fn parent_pid(pid: u32) -> Option<u32> {
    let text = if cfg!(windows) {
        output("powershell.exe", &["-NoProfile", "-Command", &format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').ParentProcessId")])
    } else {
        output("ps", &["-o", "ppid=", "-p", &pid.to_string()])
    };
    text?.trim().parse().ok()
}

/// Same names as Node's process.platform (the web page and older clients see them).
pub fn name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        os => os,
    }
}
