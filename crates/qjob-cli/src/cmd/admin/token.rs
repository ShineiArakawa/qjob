//! `qjob admin create-token` and `init-token`.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::unistd::{User, geteuid, getuid};
use qjob_client::{Client, ClientConfig};
use qjob_core::units::py_repr;
use qjob_daemon::auth::{generate_token, hash_token};
use qjob_daemon::jobenv::find_user;

use super::super::{Failure, Outcome, api_message, block_on, println_out, println_styled};
use super::account::Account;
use super::{connect, db_url, require_current_schema};
use crate::env::Env;
use crate::style;

/// A token file written next to its final place; [`PendingFile::commit`] moves it there.
///
/// The file is private from the start. An existing file is replaced, never written through,
/// so its old mode and any symlink at the path play no part. Dropping a file that was not
/// committed removes it. With an [`Account`], every file-system step runs as that account, so
/// nothing is created or followed beyond what the account itself may do.
#[derive(Debug)]
pub struct PendingFile {
    temp: PathBuf,
    target: PathBuf,
    account: Option<Account>,
    committed: bool,
}

/// Runs `work` as `account`, or as the current identity without one.
fn within<T>(account: Option<&Account>, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    match account {
        Some(account) => account.run_as(work)?,
        None => work(),
    }
}

impl PendingFile {
    /// Writes `token` to a new mode 0600 file beside `path`.
    ///
    /// Missing directories are created with mode 0700. Creation, writing and the later
    /// steps all run as `account` when given (this needs root).
    ///
    /// # Errors
    ///
    /// Any I/O error; nothing is left behind then except directories that were created.
    pub fn prepare(path: &Path, token: &str, account: Option<&Account>) -> io::Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let mut temp_name = OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".{}.tmp", std::process::id()));
        let temp = path.with_file_name(temp_name);
        within(account, || {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                create_private_dirs(parent)?;
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            let pending = Self {
                temp: temp.clone(),
                target: path.to_path_buf(),
                account: account.cloned(),
                committed: false,
            };
            file.write_all(token.as_bytes())?;
            file.sync_all()?;
            Ok(pending)
        })
    }

    /// Moves the file to its final place.
    ///
    /// # Errors
    ///
    /// The error of the rename; the temporary file is removed then.
    pub fn commit(mut self) -> io::Result<()> {
        within(self.account.as_ref(), || {
            fs::rename(&self.temp, &self.target)
        })?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = within(self.account.as_ref(), || fs::remove_file(&self.temp));
        }
    }
}

/// Creates `dir` and its missing ancestors with mode 0700.
fn create_private_dirs(dir: &Path) -> io::Result<()> {
    let missing: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
    for path in missing.into_iter().rev() {
        match DirBuilder::new().mode(0o700).create(path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn write_failure(path: &Path, error: &io::Error) -> Failure {
    Failure::Message(format!(
        "Cannot write the token file {}: {error}",
        path.display()
    ))
}

/// Creates a token in the database and saves it for the user.
///
/// The row is inserted in a transaction that is committed only after the file is in place, so
/// a failure to write the file leaves no row. The token file is `QJOB_TOKEN_PATH` for the
/// invoking user and `<home>/.config/qjob/token` for anyone else, which only root may do;
/// root then writes the file as that user.
pub fn create(username: &str, env: &Env) -> Outcome {
    let user = match find_user(username) {
        Ok(Some(user)) => user,
        Ok(None) => {
            return Err(Failure::Message(format!(
                "OS user {} does not exist.",
                py_repr(username)
            )));
        }
        Err(e) => return Err(Failure::msg(e)),
    };
    let is_self = user.uid == geteuid();
    if !is_self && !geteuid().is_root() {
        return Err(Failure::Message(format!(
            "Only root can create a token for another user ({}).",
            py_repr(username)
        )));
    }
    let account = if is_self {
        None
    } else {
        Some(Account::of(&user).map_err(Failure::msg)?)
    };
    let path = match env.get("QJOB_TOKEN_PATH").filter(|v| !v.is_empty()) {
        Some(path) if is_self => PathBuf::from(path),
        _ => user.dir.join(".config/qjob/token"),
    };
    let url = db_url(env)?;
    block_on(async {
        let (pool, target) = connect(&url, 2).await?;
        require_current_schema(&pool, &target).await?;
        let token = generate_token();
        let mut tx = pool.begin().await.map_err(Failure::msg)?;
        let stored = qjob_db::insert_token(&mut *tx, username, &hash_token(&token))
            .await
            .map_err(Failure::msg)?;
        if !stored {
            return Err(Failure::Message(format!(
                "User {} already has a token. Revoke it first.",
                py_repr(username)
            )));
        }
        PendingFile::prepare(&path, &token, account.as_ref())
            .and_then(PendingFile::commit)
            .map_err(|e| write_failure(&path, &e))?;
        tx.commit().await.map_err(|e| {
            Failure::Message(format!(
                "The token file {} was written, but the token could not be registered: {e}. \
                 Run the command again.",
                path.display()
            ))
        })?;
        println_out(&format!("Token for {username}: {token}"))?;
        println_styled(format_args!(
            "Token {} to {}",
            style::success("saved"),
            path.display()
        ))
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
        println_styled(format_args!(
            "Token {} to {}",
            style::success("saved"),
            path.display()
        ))?;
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

    #[test]
    fn a_symlinked_parent_that_the_user_owns_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let path = link.join("new/token");
        PendingFile::prepare(&path, "t", None)
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(real.join("new/token")).unwrap(),
            "t"
        );
        assert_eq!(mode(&real.join("new")), 0o700);
    }

    /// Tests that switch identity; run them as root in a container:
    /// `cargo test -p qjob --bin qjob -- --ignored root_`.
    mod as_root {
        use std::os::unix::fs::MetadataExt;
        use std::sync::{Mutex, MutexGuard, PoisonError};

        use nix::unistd::{Gid, Uid, getegid, geteuid, getgroups};

        use super::*;

        static SWITCHING: Mutex<()> = Mutex::new(());

        const UID: u32 = 54321;
        const GID: u32 = 54322;

        fn account() -> Account {
            Account {
                uid: Uid::from_raw(UID),
                gid: Gid::from_raw(GID),
                groups: vec![Gid::from_raw(GID), Gid::from_raw(54323)],
            }
        }

        /// A world-searchable temporary directory with a home owned by [`UID`].
        fn home() -> (tempfile::TempDir, PathBuf, MutexGuard<'static, ()>) {
            // The identity is per process: one switching test at a time.
            let guard = SWITCHING.lock().unwrap_or_else(PoisonError::into_inner);
            let dir = tempfile::tempdir().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            let home = dir.path().join("home");
            std::fs::create_dir(&home).unwrap();
            nix::unistd::chown(&home, Some(Uid::from_raw(UID)), Some(Gid::from_raw(GID))).unwrap();
            (dir, home, guard)
        }

        fn assert_root_again(groups: &[Gid]) {
            assert!(geteuid().is_root());
            assert_eq!(getegid(), Gid::from_raw(0));
            let mut now = getgroups().unwrap();
            let mut before = groups.to_vec();
            now.sort_unstable_by_key(|g| g.as_raw());
            before.sort_unstable_by_key(|g| g.as_raw());
            assert_eq!(now, before);
        }

        #[test]
        #[ignore = "requires root"]
        fn root_writes_the_file_as_the_account() {
            let (_dir, home, _guard) = home();
            let groups = getgroups().unwrap();
            let path = home.join(".config/qjob/token");
            PendingFile::prepare(&path, "t", Some(&account()))
                .unwrap()
                .commit()
                .unwrap();
            for owned in [&path, path.parent().unwrap(), &home.join(".config")] {
                let meta = std::fs::metadata(owned).unwrap();
                assert_eq!((meta.uid(), meta.gid()), (UID, GID), "{}", owned.display());
            }
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            assert_root_again(&groups);
        }

        #[test]
        #[ignore = "requires root"]
        fn root_does_not_follow_a_planted_symlink_into_root_territory() {
            let (dir, home, _guard) = home();
            let groups = getgroups().unwrap();
            let secret = dir.path().join("root-owned");
            std::fs::create_dir(&secret).unwrap();
            std::os::unix::fs::symlink(&secret, home.join(".config")).unwrap();
            let path = home.join(".config/qjob/token");
            assert!(PendingFile::prepare(&path, "t", Some(&account())).is_err());
            assert_eq!(std::fs::read_dir(&secret).unwrap().count(), 0);
            let meta = std::fs::metadata(&secret).unwrap();
            assert_eq!(meta.uid(), 0);
            assert_root_again(&groups);
        }

        #[test]
        #[ignore = "requires root"]
        fn root_does_not_write_through_a_symlinked_token_file() {
            let (dir, home, _guard) = home();
            let groups = getgroups().unwrap();
            let target = dir.path().join("root-file");
            std::fs::write(&target, "keep").unwrap();
            let path = home.join("token");
            std::os::unix::fs::symlink(&target, &path).unwrap();
            PendingFile::prepare(&path, "t", Some(&account()))
                .unwrap()
                .commit()
                .unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
            assert_eq!(std::fs::metadata(&target).unwrap().uid(), 0);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "t");
            // The replacement was made as the account, not as root.
            let meta = std::fs::symlink_metadata(&path).unwrap();
            assert!(meta.is_file());
            assert_eq!((meta.uid(), meta.gid()), (UID, GID));
            assert_root_again(&groups);
        }
    }
}
