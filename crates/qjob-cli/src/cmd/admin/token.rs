//! `qjob admin create-token` and `init-token`.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::unistd::{Gid, Uid, User, chown, fchown, geteuid, getuid};
use qjob_client::{Client, ClientConfig};
use qjob_core::units::py_repr;
use qjob_daemon::auth::{generate_token, hash_token};

use super::super::{Failure, Outcome, api_message, block_on, println_out};
use super::{connect, db_url, require_current_schema};
use crate::env::Env;

/// A token file written next to its final place; [`PendingFile::commit`] moves it there.
///
/// The file is private from the start. An existing file is replaced, never written through,
/// so its old mode and any symlink at the path play no part. Dropping a file that was not
/// committed removes it.
#[derive(Debug)]
pub struct PendingFile {
    temp: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl PendingFile {
    /// Writes `token` to a new mode 0600 file beside `path`.
    ///
    /// Missing directories are created with mode 0700. With `owner`, the new directories
    /// and the file are handed over to it.
    ///
    /// # Errors
    ///
    /// Any I/O error; nothing is left behind then except directories that were created.
    pub fn prepare(path: &Path, token: &str, owner: Option<(Uid, Gid)>) -> io::Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            create_private_dirs(parent, owner)?;
        }
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".{}.tmp", std::process::id()));
        let temp = path.with_file_name(temp_name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let pending = Self {
            temp,
            target: path.to_path_buf(),
            committed: false,
        };
        if let Some((uid, gid)) = owner {
            fchown(&file, Some(uid), Some(gid)).map_err(io::Error::from)?;
        }
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        Ok(pending)
    }

    /// Moves the file to its final place.
    ///
    /// # Errors
    ///
    /// The error of the rename; the temporary file is removed then.
    pub fn commit(mut self) -> io::Result<()> {
        fs::rename(&self.temp, &self.target)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// Creates `dir` and its missing ancestors with mode 0700, handing them to `owner`.
fn create_private_dirs(dir: &Path, owner: Option<(Uid, Gid)>) -> io::Result<()> {
    let missing: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
    for path in missing.into_iter().rev() {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        if let Some((uid, gid)) = owner {
            chown(path, Some(uid), Some(gid)).map_err(io::Error::from)?;
        }
    }
    Ok(())
}

/// The token file of `QJOB_TOKEN_PATH`, else `<home>/.config/qjob/token`.
fn token_path(env: &Env, home: &Path) -> PathBuf {
    env.get("QJOB_TOKEN_PATH")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".config/qjob/token"), PathBuf::from)
}

/// Creates a token in the database and saves it for the user.
///
/// The database row and the file are made together: the file is written first under a
/// temporary name and moved into place only once the row exists.
pub fn create(username: &str, env: &Env) -> Outcome {
    let user = match User::from_name(username) {
        Ok(Some(user)) => user,
        // POSIX lets `getpwnam_r` report an unknown name with these errors as well.
        Ok(None) | Err(Errno::ENOENT | Errno::ESRCH | Errno::EBADF | Errno::EPERM) => {
            return Err(Failure::Message(format!(
                "OS user {} does not exist.",
                py_repr(username)
            )));
        }
        Err(e) => return Err(Failure::msg(e)),
    };
    let url = db_url(env)?;
    let path = token_path(env, &user.dir);
    let owner = geteuid().is_root().then_some((user.uid, user.gid));
    block_on(async {
        let (pool, target) = connect(&url, 2).await?;
        require_current_schema(&pool, &target).await?;
        let token = generate_token();
        let file = PendingFile::prepare(&path, &token, owner).map_err(|e| {
            Failure::Message(format!(
                "Cannot write the token file {}: {e}",
                path.display()
            ))
        })?;
        let stored = qjob_db::insert_token(&pool, username, &hash_token(&token))
            .await
            .map_err(Failure::msg)?;
        if !stored {
            return Err(Failure::Message(format!(
                "User {} already has a token. Revoke it first.",
                py_repr(username)
            )));
        }
        file.commit().map_err(|e| {
            Failure::Message(format!(
                "Cannot write the token file {}: {e}",
                path.display()
            ))
        })?;
        println_out(&format!("Token for {username}: {token}"))?;
        println_out(&format!("Token saved to {}", path.display()))
    })?
}

/// The name of the user running the command, as Python's `getpass.getuser` finds it.
fn current_user(env: &Env) -> Result<String, Failure> {
    ["LOGNAME", "USER", "LNAME", "USERNAME"]
        .iter()
        .filter_map(|name| env.get(name))
        .map(|v| v.to_string_lossy().into_owned())
        .find(|v| !v.is_empty())
        .or_else(|| {
            User::from_uid(getuid())
                .ok()
                .flatten()
                .map(|user| user.name)
        })
        .ok_or_else(|| Failure::Message("Cannot determine the current user.".into()))
}

/// Creates a token through the API; for the current user it is saved to the token file.
pub fn init(username: Option<&str>, env: &Env) -> Outcome {
    let current = current_user(env)?;
    let target = username.filter(|u| !u.is_empty()).unwrap_or(&current);
    let config =
        ClientConfig::from_lookup(|name| env.get(name), env.home()).map_err(Failure::msg)?;
    let path = config.token_path.clone();
    let client = Client::new(config).map_err(Failure::msg)?;
    let created = block_on(client.create_token(target))?
        .map_err(|e| Failure::Message(api_message(&e, &[])))?;

    if target == current {
        let path = path.ok_or_else(|| Failure::Message("Cannot find the token file.".into()))?;
        PendingFile::prepare(&path, &created.token, None)
            .and_then(PendingFile::commit)
            .map_err(|e| {
                Failure::Message(format!(
                    "Cannot write the token file {}: {e}",
                    path.display()
                ))
            })?;
        println_out(&format!("Token saved to {}", path.display()))?;
    } else {
        println_out(&format!("Token for {target}: {}", created.token))?;
        println_out("Save this token \u{2014} it will not be shown again.")?;
    }
    println_out(&format!("Authenticated as: {target}"))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_file_is_private_from_the_start_and_only_appears_on_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/token");
        let pending = PendingFile::prepare(&path, "abc", None).unwrap();
        assert!(!path.exists());
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        pending.commit().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abc");
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn dropping_removes_the_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        drop(PendingFile::prepare(&path, "abc", None).unwrap());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_existing_file_is_replaced_not_widened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        PendingFile::prepare(&path, "new", None)
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn a_symlink_is_replaced_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "keep").unwrap();
        let path = dir.path().join("token");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        PendingFile::prepare(&path, "new", None)
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }
}
