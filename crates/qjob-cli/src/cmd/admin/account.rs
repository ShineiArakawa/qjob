//! Doing file-system work as another account.

use std::ffi::CString;
use std::io;

use nix::unistd::{
    Gid, Uid, User, getegid, geteuid, getgrouplist, getgroups, setegid, seteuid, setgroups,
};

/// An account whose identity root takes on for a while.
#[derive(Clone, Debug)]
pub struct Account {
    /// User ID.
    pub uid: Uid,
    /// Primary group ID.
    pub gid: Gid,
    /// All groups of the account, the primary one included.
    pub groups: Vec<Gid>,
}

impl Account {
    /// The account of a passwd entry, with its group list.
    ///
    /// # Errors
    ///
    /// When the group list cannot be read.
    pub fn of(user: &User) -> io::Result<Self> {
        let name = CString::new(user.name.as_str()).map_err(io::Error::other)?;
        let groups = getgrouplist(&name, user.gid).map_err(io::Error::from)?;
        Ok(Self {
            uid: user.uid,
            gid: user.gid,
            groups,
        })
    }

    /// Runs `work` with the effective groups, gid and uid of the account.
    ///
    /// The kernel then checks every file operation of `work` against the account's rights.
    /// Without a change of user ID there is nothing to switch. The identity is restored afterwards, also when `work` panics. Do not `.await` inside
    /// `work`. When the restore fails, the process exits at once: it cannot go on safely.
    ///
    /// # Errors
    ///
    /// When the switch fails (it is undone) or did not take effect; needs root.
    pub fn run_as<T>(&self, work: impl FnOnce() -> T) -> io::Result<T> {
        if geteuid() == self.uid {
            return Ok(work());
        }
        let saved = Saved {
            uid: geteuid(),
            gid: getegid(),
            groups: sorted(getgroups().map_err(io::Error::from)?),
        };
        // `saved` restores on every path out of here, including a half-done switch.
        setgroups(&self.groups).map_err(io::Error::from)?;
        setegid(self.gid).map_err(io::Error::from)?;
        seteuid(self.uid).map_err(io::Error::from)?;
        if geteuid() != self.uid
            || getegid() != self.gid
            || sorted(getgroups().map_err(io::Error::from)?) != sorted(self.groups.clone())
        {
            return Err(io::Error::other(
                "the switch of identity did not take effect",
            ));
        }
        let output = work();
        drop(saved);
        Ok(output)
    }
}

/// The identity to return to.
struct Saved {
    uid: Uid,
    gid: Gid,
    groups: Vec<Gid>,
}

impl Saved {
    fn restore(&self) -> Result<(), String> {
        seteuid(self.uid).map_err(|e| format!("seteuid: {e}"))?;
        setegid(self.gid).map_err(|e| format!("setegid: {e}"))?;
        setgroups(&self.groups).map_err(|e| format!("setgroups: {e}"))?;
        let current = (
            geteuid(),
            getegid(),
            sorted(getgroups().unwrap_or_default()),
        );
        if current != (self.uid, self.gid, self.groups.clone()) {
            return Err("the restored identity differs from the saved one".into());
        }
        Ok(())
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        if let Err(message) = self.restore() {
            crate::style::error(format_args!(
                "cannot return to the original identity ({message}); exiting."
            ));
            std::process::exit(1);
        }
    }
}

fn sorted(mut groups: Vec<Gid>) -> Vec<Gid> {
    groups.sort_unstable_by_key(|g| g.as_raw());
    groups
}
