//! Process-state helpers shared by host-side lifecycle code.

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError, STILL_ACTIVE,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

//--------------------------------------------------------------------------------------------------
// Constants
//--------------------------------------------------------------------------------------------------

/// Offset between the Windows FILETIME epoch (1601-01-01) and the Unix epoch, in microseconds.
#[cfg(windows)]
const FILETIME_UNIX_EPOCH_OFFSET_MICROS: i64 = 11_644_473_600_000_000;

//--------------------------------------------------------------------------------------------------
// Types
//--------------------------------------------------------------------------------------------------

/// What the host reports about when the process holding a PID started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PidStart {
    /// The process started at this Unix time, in microseconds.
    At(i64),

    /// The process exists, but its owner denies this account even limited queries.
    /// Only Windows reports this.
    Denied,

    /// No start time is available: the process is gone, or the platform cannot report it.
    Unknown,
}

//--------------------------------------------------------------------------------------------------
// Functions
//--------------------------------------------------------------------------------------------------

/// Return whether `pid` names a live, runnable process.
///
/// This intentionally treats zombies as not alive. `kill(pid, 0)` reports
/// success for zombies because the PID still exists. This is not a resource-teardown
/// barrier: on Linux a zombie leader can still have another thread releasing the shared
/// file table, including disk locks. Lifecycle callers must fence those resources separately.
pub fn pid_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }

    pid_is_alive_platform(pid)
}

#[cfg(unix)]
fn pid_is_alive_platform(pid: i32) -> bool {
    if !pid_exists(pid) {
        return false;
    }

    !pid_is_zombie(pid).unwrap_or(false)
}

#[cfg(windows)]
fn pid_is_alive_platform(pid: i32) -> bool {
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // Protected processes can deny query access while still proving that
        // the PID is live enough for cleanup to leave it alone.
        let error = unsafe { GetLastError() };
        return error == ERROR_ACCESS_DENIED;
    }

    let mut exit_code = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    unsafe { CloseHandle(handle) };

    ok != 0 && exit_code == STILL_ACTIVE as u32
}

#[cfg(not(any(unix, windows)))]
fn pid_is_alive_platform(_pid: i32) -> bool {
    false
}

/// Return whether `pid` exists, regardless of whether it can still run.
#[cfg(unix)]
pub fn pid_exists(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }

    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }

    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(code) if code == libc::EPERM
    )
}

/// Return whether `pid` exists, regardless of whether it can still run.
#[cfg(windows)]
pub fn pid_exists(pid: i32) -> bool {
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        let error = unsafe { GetLastError() };
        return error == ERROR_ACCESS_DENIED;
    }

    unsafe { CloseHandle(handle) };
    true
}

/// Return whether `pid` exists, regardless of whether it can still run.
#[cfg(not(any(unix, windows)))]
pub fn pid_exists(_pid: i32) -> bool {
    false
}

/// Return whether `pid` is currently a zombie process.
///
/// Returns `None` when the platform cannot report process state or when the
/// process disappears between the existence check and the state probe.
pub fn pid_is_zombie(pid: i32) -> Option<bool> {
    if pid <= 0 {
        return Some(false);
    }

    pid_is_zombie_platform(pid)
}

#[cfg(target_os = "linux")]
fn pid_is_zombie_platform(pid: i32) -> Option<bool> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close_paren = stat.rfind(')')?;
    let state = stat
        .get(close_paren + 1..)?
        .bytes()
        .find(|byte| !byte.is_ascii_whitespace())?;
    Some(state == b'Z')
}

#[cfg(target_os = "macos")]
fn pid_is_zombie_platform(pid: i32) -> Option<bool> {
    // `proc_pidinfo(PROC_PIDTBSDINFO)` returns no record for zombies on
    // Darwin, but the kern.proc.pid sysctl still exposes `extern_proc.p_stat`.
    // On 64-bit Darwin the offset is stable:
    // p_un(16) + p_vmspace(8) + p_sigacts(8) + p_flag(4) = 36.
    const KINFO_PROC_P_STAT_OFFSET: usize = 36;

    let buf = kinfo_proc(pid)?;
    if buf.len() <= KINFO_PROC_P_STAT_OFFSET {
        return None;
    }

    Some(buf[KINFO_PROC_P_STAT_OFFSET] == libc::SZOMB as u8)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn pid_is_zombie_platform(_pid: i32) -> Option<bool> {
    None
}

/// Return when the process holding `pid` started.
///
/// A PID can name a different process once its original has exited, for
/// example after a reboot. Comparing this time with when the original was known
/// to run tells the two apart. Linux derives the time from the boot time, so a
/// step of the system clock after the process started shifts it by as much.
pub fn pid_start(pid: i32) -> PidStart {
    if pid <= 0 {
        return PidStart::Unknown;
    }

    pid_start_platform(pid)
}

#[cfg(target_os = "linux")]
fn pid_start_platform(pid: i32) -> PidStart {
    pid_started_at_linux(pid).map_or(PidStart::Unknown, PidStart::At)
}

#[cfg(target_os = "linux")]
fn pid_started_at_linux(pid: i32) -> Option<i64> {
    // Field 22 of /proc/<pid>/stat is the start time in clock ticks after boot.
    // The command name before it may contain spaces and parentheses, so count
    // from the last ')': the state, field 3, comes first after it.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close_paren = stat.rfind(')')?;
    let ticks: i64 = stat
        .get(close_paren + 1..)?
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()?;

    let boot_secs: i64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks_per_sec <= 0 {
        return None;
    }

    Some(boot_secs * 1_000_000 + ticks * 1_000_000 / ticks_per_sec as i64)
}

#[cfg(target_os = "macos")]
fn pid_start_platform(pid: i32) -> PidStart {
    // `extern_proc` begins with a union whose `__p_starttime` member is a
    // 64-bit `struct timeval`: tv_sec (8 bytes), then tv_usec (4 bytes).
    const KINFO_PROC_P_STARTTIME_SEC_OFFSET: usize = 0;
    const KINFO_PROC_P_STARTTIME_USEC_OFFSET: usize = 8;

    let Some(buf) = kinfo_proc(pid) else {
        return PidStart::Unknown;
    };
    let (Some(sec), Some(usec)) = (
        buf.get(KINFO_PROC_P_STARTTIME_SEC_OFFSET..KINFO_PROC_P_STARTTIME_SEC_OFFSET + 8),
        buf.get(KINFO_PROC_P_STARTTIME_USEC_OFFSET..KINFO_PROC_P_STARTTIME_USEC_OFFSET + 4),
    ) else {
        return PidStart::Unknown;
    };
    let sec = i64::from_ne_bytes(sec.try_into().expect("eight bytes"));
    let usec = i32::from_ne_bytes(usec.try_into().expect("four bytes"));
    if sec <= 0 {
        return PidStart::Unknown;
    }

    PidStart::At(sec * 1_000_000 + i64::from(usec))
}

#[cfg(windows)]
fn pid_start_platform(pid: i32) -> PidStart {
    let Ok(pid) = u32::try_from(pid) else {
        return PidStart::Unknown;
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        let error = unsafe { GetLastError() };
        return if error == ERROR_ACCESS_DENIED {
            PidStart::Denied
        } else {
            PidStart::Unknown
        };
    }

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return PidStart::Unknown;
    }

    let ticks = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    PidStart::At((ticks / 10) as i64 - FILETIME_UNIX_EPOCH_OFFSET_MICROS)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn pid_start_platform(_pid: i32) -> PidStart {
    PidStart::Unknown
}

/// Read the `kinfo_proc` record of `pid` through the kern.proc.pid sysctl.
#[cfg(target_os = "macos")]
fn kinfo_proc(pid: i32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut len: libc::size_t = 0;
    let size_result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if size_result != 0 || len == 0 {
        return None;
    }

    let mut buf = vec![0u8; len];
    let read_result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if read_result != 0 || len == 0 {
        return None;
    }

    buf.truncate(len);
    Some(buf)
}

//--------------------------------------------------------------------------------------------------
// Tests
//--------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::process::Command;
    #[cfg(unix)]
    use std::time::{Duration, Instant};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[cfg(unix)]
    #[test]
    fn pid_liveness_treats_zombies_as_dead() {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .expect("spawn short-lived child");
        let pid = child.id() as i32;
        let deadline = Instant::now() + Duration::from_secs(5);

        while Instant::now() < deadline {
            if pid_is_zombie(pid) == Some(true) {
                assert!(
                    !pid_is_alive(pid),
                    "zombie process should not count as alive"
                );
                let _ = child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let status = child.try_wait().expect("poll child");
        let _ = child.wait();
        panic!("child did not become observable as a zombie; last status: {status:?}");
    }

    #[test]
    fn pid_start_reports_when_this_process_started() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as i64;

        let PidStart::At(started) = pid_start(std::process::id() as i32) else {
            panic!("this process must report its start time");
        };

        // Linux derives the time from whole boot seconds and clock ticks, so
        // allow a second either way.
        assert!(started <= now + 1_000_000, "{started} is after {now}");
        assert!(
            started > now - 3_600_000_000,
            "{started} is more than an hour before {now}"
        );
    }

    #[test]
    fn pid_start_is_unknown_without_a_process() {
        let mut dead = 900_000;
        while pid_is_alive(dead) {
            dead += 4;
        }

        assert_eq!(pid_start(0), PidStart::Unknown);
        assert_eq!(pid_start(-1), PidStart::Unknown);
        assert_eq!(pid_start(dead), PidStart::Unknown);
    }

    #[cfg(windows)]
    #[test]
    fn pid_start_is_denied_for_a_process_this_account_may_not_query() {
        use std::os::windows::io::AsRawHandle;
        use std::process::{Command, Stdio};

        use windows_sys::Win32::Security::{
            ACL, ACL_REVISION, DACL_SECURITY_INFORMATION, InitializeAcl,
            InitializeSecurityDescriptor, SECURITY_DESCRIPTOR, SetKernelObjectSecurity,
            SetSecurityDescriptorDacl,
        };
        use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

        let mut child = Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;

        // An empty DACL grants nobody, the owner included, any further handle
        // to the process, as a service's DACL does for an ordinary account.
        let mut acl: ACL = unsafe { std::mem::zeroed() };
        let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let descriptor_ptr = (&raw mut descriptor).cast();
        unsafe {
            assert_ne!(
                InitializeAcl(&mut acl, size_of::<ACL>() as u32, ACL_REVISION),
                0
            );
            assert_ne!(
                InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION),
                0
            );
            assert_ne!(SetSecurityDescriptorDacl(descriptor_ptr, 1, &acl, 0), 0);
            assert_ne!(
                SetKernelObjectSecurity(
                    child.as_raw_handle(),
                    DACL_SECURITY_INFORMATION,
                    descriptor_ptr,
                ),
                0
            );
        }

        let start = pid_start(pid);
        let alive = pid_is_alive(pid);
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(start, PidStart::Denied);
        assert!(alive, "cleanup must still leave a denied process alone");
    }
}
