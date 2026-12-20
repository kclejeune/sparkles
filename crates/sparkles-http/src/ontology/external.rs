//! A fail-closed, operator-installed OWL DL adapter. The bundle is a
//! self-contained read-only root filesystem with /reasoner as entrypoint.
use sparkles::handles::ontology::classify::{EXTERNAL_DL_ADDRESS_SPACE, EXTERNAL_DL_TMPFS};
use sparkles::{Error, Result};
use std::io::{Read, Seek, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

const MAX_ADAPTERS: usize = 2;
static ADAPTERS: Semaphore = Semaphore::const_new(MAX_ADAPTERS);

fn admit(slots: &Semaphore) -> Result<SemaphorePermit<'_>> {
    slots
        .try_acquire()
        .map_err(|_| Error::Conflict("external DL adapters are busy".into()))
}

pub(super) fn run(input: &[u8], check: &dyn Fn() -> Result<()>) -> Result<Vec<u8>> {
    let _permit = admit(&ADAPTERS)?;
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
    // RLIMIT_NPROC counts every task of the host user. Enforce the
    // tighter per-run process and aggregate memory limits on the scope.
    // Scope mode execs the command, so kill/wait still own the sandbox.
    let mut child = Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--property=TasksMax=64",
            &format!(
                "--property=MemoryMax={}",
                EXTERNAL_DL_ADDRESS_SPACE + EXTERNAL_DL_TMPFS
            ),
            "--property=MemorySwapMax=0",
            "--",
            "prlimit",
            &format!("--as={EXTERNAL_DL_ADDRESS_SPACE}"),
            "--nproc=4096",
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
            "--size",
            &EXTERNAL_DL_TMPFS.to_string(),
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

#[test]
fn adapter_slots_are_exclusive_and_reusable() {
    let slots = Semaphore::new(MAX_ADAPTERS);
    let first = admit(&slots).unwrap();
    let _second = admit(&slots).unwrap();
    assert!(matches!(admit(&slots), Err(Error::Conflict(_))));
    drop(first);
    assert!(admit(&slots).is_ok());
}
