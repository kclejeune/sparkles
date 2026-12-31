//! Corroborate the private rendezvous with the kernel's view of the owner.
//! Neither a PID written to catalog.lock nor an open port establishes ownership.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

pub(super) fn directory() -> Result<PathBuf> {
    #[cfg(unix)]
    let dir =
        PathBuf::from("/tmp").join(format!("sparkles-{}", rustix::process::geteuid().as_raw()));
    #[cfg(windows)]
    let dir = dirs::data_local_dir()
        .context("missing local data directory")?
        .join("Sparkles-IPC");
    sparkles_client::credentials::private::directory(&dir)?;
    Ok(dir)
}

pub(super) fn key(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let handle = same_file::Handle::from_path(path)?;
    #[cfg(unix)]
    let id = format!("{}:{}", handle.dev(), handle.ino());
    #[cfg(windows)]
    let id = {
        let info = crate::config::edit::windows_info(handle.as_file())?;
        format!(
            "{}:{}:{}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        )
    };
    Ok(Sha256::digest(id.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(super) fn verify(path: &Path, pid: u32, started: &str, origin: &str, ipc: u16) -> Result<()> {
    let lock = path.join("catalog.lock");
    ensure!(
        fs::symlink_metadata(&lock)?.is_file(),
        "invalid catalog lock"
    );
    // Windows byte-range locks can prevent other handles reading the PID.
    #[cfg(unix)]
    ensure!(
        fs::read_to_string(&lock)?.trim().parse::<u32>()? == pid,
        "catalog owner changed"
    );
    // A different Windows file handle cannot read the range covered by
    // the exclusive lock. Never try to acquire a writer lock for discovery.
    #[cfg(windows)]
    ensure!(
        fs::read(&lock).is_err_and(|e| e.raw_os_error() == Some(33)), // ERROR_LOCK_VIOLATION
        "catalog is no longer locked"
    );
    let addr = address(origin)?;
    ensure!(ipc != 0 && start(pid)? == started, "local process changed");
    #[cfg(windows)]
    require_owner((pid, started.parse()?), lock_owner(&lock)?)?;
    check_handles(pid, &lock, addr, ipc)
}

pub(super) fn address(origin: &str) -> Result<SocketAddr> {
    let (scheme, value) = origin.split_once("://").context("missing local scheme")?;
    let addr: SocketAddr = value.parse()?;
    ensure!(
        matches!(scheme, "http" | "https")
            && addr.ip().is_loopback()
            && addr.port() != 0
            && value == addr.to_string(),
        "invalid local origin"
    );
    Ok(addr)
}

#[cfg(target_os = "linux")]
pub(super) fn start(pid: u32) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let dir = PathBuf::from(format!("/proc/{pid}"));
    ensure!(
        dir.metadata()?.uid() == rustix::process::geteuid().as_raw(),
        "foreign process"
    );
    // comm may contain whitespace and closing parentheses. The first
    // field after the final ')' is field 3. starttime is field 22.
    let stat = fs::read_to_string(dir.join("stat"))?;
    let ticks = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .context("missing start time")?;
    Ok(format!(
        "{}:{ticks}",
        fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim()
    ))
}

#[cfg(target_os = "linux")]
fn check_handles(pid: u32, lock: &Path, addr: SocketAddr, ipc: u16) -> Result<()> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let mut sockets = std::collections::HashSet::new();
    let mut locked = false;
    for entry in fs::read_dir(dir.join("fd"))?.flatten() {
        let Ok(dest) = fs::read_link(entry.path()) else {
            continue;
        };
        if dest.file_name() == Some(std::ffi::OsStr::new("catalog.lock"))
            && same_file::is_same_file(entry.path(), lock).unwrap_or(false)
        {
            let info = fs::read_to_string(dir.join("fdinfo").join(entry.file_name()))?;
            locked |= info.lines().any(|s| {
                s.starts_with("lock:")
                    && s.contains("FLOCK")
                    && s.contains(&format!("WRITE {pid} "))
            });
        } else if let Some(id) = dest
            .to_str()
            .and_then(|s| s.strip_prefix("socket:["))
            .and_then(|s| s.strip_suffix(']'))
        {
            sockets.insert(id.to_owned());
        }
    }
    ensure!(locked, "catalog lock is held by another process");
    let ipc = SocketAddr::from(([127, 0, 0, 1], ipc));
    for target in std::iter::once(addr).chain((addr != ipc).then_some(ipc)) {
        let (table, ip) = match target.ip() {
            std::net::IpAddr::V4(ip) => (
                "net/tcp",
                format!("{:08X}", u32::from_ne_bytes(ip.octets())),
            ),
            std::net::IpAddr::V6(ip) => (
                "net/tcp6",
                ip.octets()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| format!("{:08X}", u32::from_ne_bytes(*b)))
                    .collect(),
            ),
        };
        let endpoint = format!("{ip}:{:04X}", target.port());
        ensure!(
            fs::read_to_string(dir.join(table))?.lines().any(|line| {
                let mut fields = line.split_whitespace();
                fields.nth(1) == Some(endpoint.as_str())
                    && fields.nth(1) == Some("0A")
                    && fields.nth(5).is_some_and(|id| sockets.contains(id))
            }),
            "listener owner changed"
        );
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn start(pid: u32) -> Result<String> {
    let out = std::process::Command::new("/bin/ps")
        .env("LC_ALL", "C")
        .args(["-p", &pid.to_string(), "-o", "uid=,lstart="])
        .output()?;
    let line = String::from_utf8(out.stdout)?;
    ensure!(
        out.status.success()
            && line.split_whitespace().next()
                == Some(&rustix::process::geteuid().as_raw().to_string()),
        "foreign process"
    );
    Ok(line.trim().to_owned())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn check_handles(pid: u32, lock: &Path, addr: SocketAddr, ipc: u16) -> Result<()> {
    let out = std::process::Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-p", &pid.to_string(), "-FflnT"])
        .output()?;
    let lines = String::from_utf8(out.stdout)?;
    ensure!(
        out.status.success()
            && lines.split("\nf").any(|record| {
                record.lines().any(|line| line == "lW")
                    && record
                        .lines()
                        .filter_map(|s| s.strip_prefix('n'))
                        .any(|s| same_file::is_same_file(s, lock).unwrap_or(false))
            }),
        "catalog handle changed"
    );
    for endpoint in [addr, SocketAddr::from(([127, 0, 0, 1], ipc))] {
        ensure!(
            lines.contains(&format!("n{endpoint}\nTST=LISTEN")),
            "listener changed"
        );
    }
    Ok(())
}

#[cfg(windows)]
fn query(pid: u32, script: &str) -> Result<String> {
    let command = format!(
        r"
$ErrorActionPreference='Stop'
$env:PSModulePath=$PSHOME+'\Modules'
$p=Get-Process -Id {pid}
$owner=Invoke-CimMethod -InputObject (Get-CimInstance Win32_Process -Filter 'ProcessId={pid}') -MethodName GetOwnerSid
if ($owner.Sid -ne [Security.Principal.WindowsIdentity]::GetCurrent().User.Value) {{exit 1}}
{script}"
    );
    let root = std::env::var_os("SystemRoot").context("missing system directory")?;
    let exe = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let out = std::process::Command::new(exe)
        .args(["-NoProfile", "-NonInteractive", "-Command", &command])
        .output()?;
    ensure!(out.status.success(), "cannot verify local process");
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

#[cfg(windows)]
pub(super) fn start(pid: u32) -> Result<String> {
    query(pid, "$p.StartTime.ToUniversalTime().Ticks")
}

#[cfg(windows)]
fn check_handles(pid: u32, _: &Path, addr: SocketAddr, ipc: u16) -> Result<()> {
    let sockets = query(
        pid,
        "Get-NetTCPConnection -State Listen -OwningProcess $p.Id | ForEach-Object { $_.LocalAddress + '/' + $_.LocalPort }",
    )?;
    for endpoint in [addr, SocketAddr::from(([127, 0, 0, 1], ipc))] {
        ensure!(
            sockets
                .lines()
                .any(|s| s == format!("{}/{}", endpoint.ip(), endpoint.port())),
            "listener changed"
        );
    }
    Ok(())
}

// The listener PID and creation time were checked against the advertised
// identity. A lock violation alone says nothing about who owns the file.
#[cfg(any(windows, test))]
fn require_owner(listener: (u32, u64), lock: (u32, u64)) -> Result<()> {
    ensure!(listener == lock, "catalog lock owner changed");
    Ok(())
}

#[cfg(windows)]
fn lock_owner(lock: &Path) -> Result<(u32, u64)> {
    use std::{os::windows::ffi::OsStrExt, ptr::null};
    use windows_sys::Win32::System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRebootReasonDetectedSelf,
        RmRegisterResources, RmStartSession,
    };

    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: Only a successfully opened session gets a guard.
            unsafe { RmEndSession(self.0) };
        }
    }
    let mut handle = 0;
    let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: The key has room for the terminating NUL and both outputs are writable.
    let status = unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) };
    ensure!(status == 0, "cannot start Restart Manager ({status})");
    let session = Session(handle);
    let path: Vec<u16> = lock
        .canonicalize()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: One NUL-terminated filename remains live for the call. Both
    // omitted resource arrays have zero length.
    let status = unsafe { RmRegisterResources(session.0, 1, &path.as_ptr(), 0, null(), 0, null()) };
    ensure!(status == 0, "cannot register catalog lock ({status})");

    // Require a single, unambiguous file user. ERROR_MORE_DATA, no result
    // and incomplete inspection all decline discovery.
    let (mut needed, mut count, mut reasons) = (0, 1, 0);
    let mut info = RM_PROCESS_INFO::default();
    // SAFETY: count is the capacity of the one-element output buffer.
    let status = unsafe { RmGetList(session.0, &mut needed, &mut count, &mut info, &mut reasons) };
    ensure!(
        status == 0 && count == 1 && reasons & !(RmRebootReasonDetectedSelf as u32) == 0,
        "cannot identify catalog lock owner ({status})"
    );
    let time = info.Process.ProcessStartTime;
    let filetime = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    // PowerShell's DateTime.Ticks uses year 1; FILETIME uses 1601.
    let ticks = filetime
        .checked_add(504_911_232_000_000_000)
        .context("invalid process time")?;
    Ok((info.Process.dwProcessId, ticks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_and_listener_must_belong_to_the_same_process() {
        assert!(require_owner((7, 11), (8, 11)).is_err());
        assert!(require_owner((7, 11), (7, 12)).is_err());
        assert!(require_owner((7, 11), (7, 11)).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn restart_manager_identifies_the_catalog_holder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let _guard = sparkles::catalog::lock_data_dir(dir.path())?;
        let pid = std::process::id();
        let owner = lock_owner(&dir.path().join("catalog.lock"))?;
        require_owner((pid, start(pid)?.parse()?), owner)?;
        assert!(require_owner((pid.wrapping_add(1), owner.1), owner).is_err());
        Ok(())
    }
}
