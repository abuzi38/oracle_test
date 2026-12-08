//! Root operator commands keep root socket credentials while accessing the
//! worker's files with its Linux filesystem identity. Daemons never use this.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    marker::PhantomData,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
};

pub fn filesystem_uid() -> u32 {
    unsafe { libc::setfsuid(u32::MAX) as u32 }
}
fn filesystem_gid() -> u32 {
    unsafe { libc::setfsgid(u32::MAX) as u32 }
}
fn trusted_root_path(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
        "absolute managed paths required"
    );
    for component in path.ancestors() {
        let metadata = fs::symlink_metadata(component)?;
        let temporary_parent = component == Path::new("/tmp")
            && metadata.uid() == 0
            && metadata.mode() & libc::S_ISVTX != 0;
        ensure!(
            !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && (metadata.mode() & 0o022 == 0 || temporary_parent),
            "managed operator path is not protected"
        );
    }
    Ok(())
}
fn root_document(path: &Path, max: u64) -> Result<Value> {
    trusted_root_path(path)?;
    crate::protocol::loads(&crate::config::read_bounded(path, max, false)?)
}
fn worker_file(path: &Path, uid: u32, gid: u32) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == uid
                && metadata.gid() == gid
                && metadata.mode() & 0o077 == 0
                && metadata.nlink() == 1,
            "unsafe worker runtime file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// The guard is deliberately not Send: setfsuid/setfsgid affect this thread.
pub struct OperatorFilesystem {
    previous_uid: u32,
    previous_gid: u32,
    previous_umask: libc::mode_t,
    _thread: PhantomData<Rc<()>>,
}
impl OperatorFilesystem {
    /// A root-owned signer policy and worker configuration determine the only
    /// permitted filesystem identity. No caller-supplied UID is accepted.
    pub fn enter(config_path: &Path, daemon: bool) -> Result<Option<Self>> {
        if unsafe { libc::geteuid() } != 0 {
            return Ok(None);
        }
        let config_path = config_path.canonicalize()?;
        let parent = config_path
            .parent()
            .context("configuration parent missing")?;
        let signer_path = parent.join("signer.json");
        match fs::symlink_metadata(&signer_path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        ensure!(
            !daemon,
            "managed Oracle daemon must run as its dedicated worker user, never root"
        );
        let signer = root_document(&signer_path, 16384)?;
        let config = root_document(&config_path, 65536)?;
        let uid = u32::try_from(crate::config::uint(&signer["worker_uid"])?)?;
        ensure!(uid != 0, "managed worker must not be root");
        let wallet = PathBuf::from(
            config["wallet"]
                .as_str()
                .context("managed wallet path missing")?,
        );
        ensure!(
            wallet.is_absolute() && wallet.file_name().is_some_and(|s| s == "wallet.json"),
            "managed wallet path required"
        );
        let state = wallet.parent().context("worker state missing")?;
        trusted_root_path(state.parent().context("worker state parent missing")?)?;
        let metadata = fs::symlink_metadata(state)?;
        let gid = metadata.gid();
        ensure!(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == uid
                && gid != 0
                && metadata.mode() & 0o777 == 0o700,
            "managed worker state is not private"
        );
        let database = PathBuf::from(
            config["database"]
                .as_str()
                .context("managed database path missing")?,
        );
        ensure!(
            database.parent() == Some(state),
            "managed database must remain in worker state"
        );
        for path in [&wallet, &database] {
            worker_file(path, uid, gid)?;
        }
        for suffix in ["-wal", "-shm"] {
            let mut file = database.as_os_str().to_os_string();
            file.push(suffix);
            worker_file(Path::new(&file), uid, gid)?;
        }
        for field in ["log_file", "credentials_file"] {
            if let Some(value) = config.get(field).filter(|value| !value.is_null()) {
                let path = PathBuf::from(value.as_str().context("invalid managed runtime path")?);
                ensure!(
                    path.parent() == Some(state),
                    "managed runtime files must remain in worker state"
                );
                worker_file(&path, uid, gid)?;
            }
        }
        let guard = Self {
            previous_uid: filesystem_uid(),
            previous_gid: filesystem_gid(),
            previous_umask: unsafe { libc::umask(0o077) },
            _thread: PhantomData,
        };
        unsafe {
            libc::setfsgid(gid);
            libc::setfsuid(uid);
        }
        ensure!(
            filesystem_uid() == uid && filesystem_gid() == gid,
            "worker filesystem identity could not be selected"
        );
        Ok(Some(guard))
    }
}
impl Drop for OperatorFilesystem {
    fn drop(&mut self) {
        unsafe {
            libc::setfsuid(self.previous_uid);
            libc::setfsgid(self.previous_gid);
            libc::umask(self.previous_umask);
        }
        if filesystem_uid() != self.previous_uid || filesystem_gid() != self.previous_gid {
            // Never continue administrative execution with an unexpected identity.
            std::process::abort();
        }
    }
}
