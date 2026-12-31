//! Owner-only files shared by the credential index and local launch channel.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

#[cfg(windows)]
fn acl(path: &Path, create: bool) -> io::Result<()> {
    // Only exclusively created, still-empty objects may start out owned by
    // the token's default owner (e.g. Administrators for an elevated user).
    // Always verify the user SID so the same account can reopen without elevation.
    let script = r#"
$ErrorActionPreference='Stop'
# A pwsh parent can put incompatible PowerShell 7 modules ahead of the
# Windows PowerShell modules that supply Get-Acl, Set-Acl and Get-Item.
$env:PSModulePath=$PSHOME+'\Modules'
$p=$env:SPARKLES_ACL_PATH
$item=Get-Item -Force -LiteralPath $p
if ($item.LinkType -or $item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {exit 1}
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
$id=$identity.User
$sid=[Security.Principal.SecurityIdentifier]
$a=Get-Acl -LiteralPath $p
$owner=$a.GetOwner($sid)
if ($env:SPARKLES_ACL_CREATE -eq '1') {
  if ($owner -ne $id) {
    if ($owner -ne $identity.Owner) {exit 1}
    $a.SetOwner($id)
  }
  if ($item.PSIsContainer) {
    $a.SetAccessRuleProtection($true,$false)
    foreach ($r in $a.GetAccessRules($true,$false,$sid)) { $a.PurgeAccessRules($r.IdentityReference) }
    $a.SetAccessRule([Security.AccessControl.FileSystemAccessRule]::new($id,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
  }
  if ($item.PSIsContainer -or $owner -ne $id) {
    Set-Acl -LiteralPath $p -AclObject $a
    $a=Get-Acl -LiteralPath $p
  }
}
if ($a.GetOwner($sid) -ne $id) {exit 1}
$rules=$a.GetAccessRules($true,$true,$sid)
if (!$rules.Count) {exit 1}
foreach ($r in $rules) {if ($r.IdentityReference -ne $id) {exit 1}}
"#;
    let status = powershell()?
        .arg(script)
        .env("SPARKLES_ACL_PATH", path)
        .env("SPARKLES_ACL_CREATE", if create { "1" } else { "0" })
        .status()?;
    if !status.success() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

#[cfg(windows)]
fn powershell() -> io::Result<std::process::Command> {
    let root = std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
    let exe =
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = std::process::Command::new(exe);
    command.args(["-NoProfile", "-NonInteractive", "-Command"]);
    Ok(command)
}

enum Entry {
    Directory,
    File,
    NewDirectory,
    NewFile,
}

fn check(path: &Path, m: &fs::Metadata, entry: Entry) -> io::Result<()> {
    let dir = matches!(entry, Entry::Directory | Entry::NewDirectory);
    let mut valid = if dir { m.is_dir() } else { m.is_file() };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        valid &= m.uid() == rustix::process::geteuid().as_raw()
            && m.mode() & 0o777 == if dir { 0o700 } else { 0o600 }
            && (dir || m.nlink() == 1);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        valid &= m.file_attributes() & 0x400 == 0;
        if valid {
            acl(path, matches!(entry, Entry::NewDirectory | Entry::NewFile))?;
        }
    }
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("unsafe owner, permissions or link at {}", path.display()),
        ));
    }
    Ok(())
}

/// Create a new private directory without adopting an existing path.
pub fn create_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(path)?;
    check(path, &fs::symlink_metadata(path)?, Entry::NewDirectory)
}

pub fn directory(path: &Path) -> io::Result<()> {
    if !path.try_exists()? {
        fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        match create_directory(path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            result => return result,
        }
    }
    check(path, &fs::symlink_metadata(path)?, Entry::Directory)
}

fn open(path: &Path, create: bool) -> io::Result<File> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    check(dir, &fs::symlink_metadata(dir)?, Entry::Directory)?;
    match fs::symlink_metadata(path) {
        Ok(m) => check(path, &m, Entry::File)?,
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
            // Publish a Windows lock only after it has the user's SID. Two
            // concurrent creators must never replace each other's lock.
            #[cfg(windows)]
            {
                let tmp = tempfile::NamedTempFile::new_in(dir)?;
                check(tmp.path(), &tmp.as_file().metadata()?, Entry::NewFile)?;
                match tmp.persist_noclobber(path) {
                    Ok(file) => return Ok(file),
                    Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                        check(path, &fs::symlink_metadata(path)?, Entry::File)?;
                    }
                    Err(e) => return Err(e.error),
                }
            }
        }
        Err(e) => return Err(e),
    }
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(not(windows))]
    opts.create(create);
    let file = opts.read(true).write(create).open(path)?;
    check(path, &file.metadata()?, Entry::File)?;
    Ok(file)
}

pub fn lock(path: &Path) -> io::Result<File> {
    let f = open(path, true)?;
    f.lock()?;
    Ok(f)
}

/// Take an owner-only lock without waiting for another process.
pub fn try_lock(path: &Path) -> io::Result<File> {
    let f = open(path, true)?;
    f.try_lock()?;
    Ok(f)
}

/// Check whether a sender still holds its private lock, without blocking.
pub fn is_locked(path: &Path) -> io::Result<bool> {
    let file = open(path, false)?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

pub fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut f = match open(path, false) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

// Only login writers hold logins.lock. Launch IPC and other private files
// must never share the namespace swept by credential recovery.
const LOGIN_PREFIX: &str = ".sparkles-login-";
const LOGIN_RANDOM: usize = 16;

pub(super) fn login_temp(dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(LOGIN_PREFIX)
        .rand_bytes(LOGIN_RANDOM)
        .tempfile_in(dir)
}

/// The caller holds logins.lock across recovery and all replacements.
pub(super) fn sweep_login_temps(dir: &Path) -> io::Result<()> {
    let mut removed = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(random) = name.to_str().and_then(|s| s.strip_prefix(LOGIN_PREFIX)) else {
            continue;
        };
        if random.len() == LOGIN_RANDOM
            && random.bytes().all(|b| b.is_ascii_alphanumeric())
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
            removed = true;
        }
    }
    if removed {
        sync_directory(dir)?;
    }
    Ok(())
}

fn sync_directory(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, bytes, |dir| tempfile::NamedTempFile::new_in(dir))
}

pub(super) fn replace_login(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, bytes, login_temp)
}

fn replace_with(
    path: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<tempfile::NamedTempFile>,
) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    check(dir, &fs::symlink_metadata(dir)?, Entry::Directory)?;
    if let Ok(m) = fs::symlink_metadata(path) {
        check(path, &m, Entry::File)?;
    }
    let mut tmp = create(dir)?;
    check(tmp.path(), &tmp.as_file().metadata()?, Entry::NewFile)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    sync_directory(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_files_and_locks_reopen_after_creation() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("private [test]");
        create_directory(&dir)?;
        directory(&dir)?;
        let path = dir.join("state");
        replace(&path, b"first")?;
        replace_login(&path, b"second")?;
        assert_eq!(read(&path)?.unwrap(), b"second");

        let path = dir.join("sender.lock");
        let held = try_lock(&path)?;
        assert!(is_locked(&path)?);
        assert_eq!(
            try_lock(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(held);
        assert!(!is_locked(&path)?);
        drop(lock(&path)?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn existing_permissions_are_never_repaired() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("private");
        directory(&dir)?;
        let path = dir.join("state");
        replace(&path, b"original")?;
        let grant_everyone_read = |path: &Path| -> io::Result<()> {
            let script = r#"
$ErrorActionPreference='Stop'
$env:PSModulePath=$PSHOME+'\Modules'
$p=$env:SPARKLES_ACL_PATH
$a=Get-Acl -LiteralPath $p
if ($a.GetOwner([Security.Principal.SecurityIdentifier]) -ne [Security.Principal.WindowsIdentity]::GetCurrent().User) {exit 1}
$everyone=[Security.Principal.SecurityIdentifier]::new('S-1-1-0')
$a.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($everyone,'Read','Allow'))
Set-Acl -LiteralPath $p -AclObject $a
"#;
            let status = powershell()?
                .arg(script)
                .env("SPARKLES_ACL_PATH", path)
                .status()?;
            assert!(status.success());
            Ok(())
        };
        grant_everyone_read(&path)?;
        let denied = io::ErrorKind::PermissionDenied;
        assert_eq!(try_lock(&path).unwrap_err().kind(), denied);
        assert_eq!(replace(&path, b"changed").unwrap_err().kind(), denied);
        assert_eq!(read(&path).unwrap_err().kind(), denied);
        assert_eq!(fs::read(&path)?, b"original");
        grant_everyone_read(&dir)?;
        assert_eq!(directory(&dir).unwrap_err().kind(), denied);
        Ok(())
    }
}
