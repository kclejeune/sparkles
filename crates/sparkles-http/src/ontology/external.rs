//! A fail-closed, operator-installed OWL DL adapter. The bundle is a
//! self-contained read-only root filesystem with /reasoner as entrypoint.
use sparkles::{Error, Result};
use std::io::{Read, Seek, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) fn run(input: &[u8], check: &dyn Fn() -> Result<()>) -> Result<Vec<u8>> {
    let unavailable =
        || Error::invalid("external DL requires an installed sandbox and SPARKLES_DL_ROOT");
    let root = std::env::var_os("SPARKLES_DL_ROOT").ok_or_else(unavailable)?;
    let root = std::fs::canonicalize(root).map_err(|_| unavailable())?;
    if root.parent().is_none() || !root.join("reasoner").is_file() {
        return Err(unavailable());
    }
    let mut source = tempfile::tempfile()?;
    source.write_all(input)?;
    source.rewind()?;
    let mut output = tempfile::tempfile()?;
    check()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut child = Command::new("prlimit")
        .args([
            "--as=1073741824",
            "--fsize=4194304",
            "--cpu=30",
            "--core=0",
            "--",
            "bwrap",
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--cap-drop",
            "ALL",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--ro-bind",
        ])
        .arg(root)
        .args([
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--chdir",
            "/tmp",
            "--",
            "/reasoner",
        ])
        .stdin(source)
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| unavailable())?;
    loop {
        let state = check().and_then(|()| {
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            Ok(child.try_wait()?)
        });
        match state {
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(Error::invalid("external DL adapter or sandbox failed")),
            Ok(None) => std::thread::park_timeout(Duration::from_millis(20)),
        }
    }
    output.rewind()?;
    let mut bytes = Vec::new();
    output.take((4 << 20) + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}
