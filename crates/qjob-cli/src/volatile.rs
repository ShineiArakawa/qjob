//! Detects paths that live in places cleaned up when a login session ends.

use std::path::{Path, PathBuf};

/// Fixed locations that are cleaned up on logout or reboot.
const FIXED_ROOTS: [&str; 4] = ["/tmp", "/var/tmp", "/dev/shm", "/run"];

/// Session-bound directories named by the environment.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VolatileEnv {
    /// `$TMPDIR`.
    pub tmpdir: Option<PathBuf>,
    /// `$XDG_RUNTIME_DIR`.
    pub xdg_runtime_dir: Option<PathBuf>,
}

/// Returns the temporary location `path` is under, if any.
///
/// Callers pass canonical absolute paths; symlinks and `..` are not resolved here.
///
/// Compares whole path components, so `/tmpfoo` is not under `/tmp`. The fixed roots are tried
/// before the environment's; a relative directory or `/` from the environment is ignored.
#[must_use]
pub fn volatile_root(path: &Path, env: &VolatileEnv) -> Option<PathBuf> {
    let from_env = [&env.tmpdir, &env.xdg_runtime_dir]
        .into_iter()
        .flatten()
        .filter(|dir| dir.is_absolute() && dir.parent().is_some())
        .map(|dir| dir.components().collect::<PathBuf>());
    FIXED_ROOTS
        .iter()
        .map(PathBuf::from)
        .chain(from_env)
        .find(|root| path.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(path: &str, env: &VolatileEnv) -> Option<PathBuf> {
        volatile_root(Path::new(path), env)
    }

    #[test]
    fn fixed_roots() {
        let env = VolatileEnv::default();
        assert_eq!(root("/tmp/a/job.sh", &env), Some("/tmp".into()));
        assert_eq!(root("/var/tmp/x", &env), Some("/var/tmp".into()));
        assert_eq!(root("/dev/shm/x", &env), Some("/dev/shm".into()));
        assert_eq!(root("/run/user/1000/x", &env), Some("/run".into()));
        assert_eq!(root("/tmp", &env), Some("/tmp".into()));
    }

    #[test]
    fn tmpdir_from_the_environment() {
        let env = VolatileEnv {
            tmpdir: Some("/scratch/tmp".into()),
            xdg_runtime_dir: None,
        };
        assert_eq!(root("/scratch/tmp/x", &env), Some("/scratch/tmp".into()));
        assert_eq!(root("/scratch/other/x", &env), None);
    }

    #[test]
    fn xdg_runtime_dir_outside_run() {
        let env = VolatileEnv {
            tmpdir: None,
            xdg_runtime_dir: Some("/xdg/runtime/".into()),
        };
        assert_eq!(root("/xdg/runtime/x", &env), Some("/xdg/runtime".into()));
    }

    #[test]
    fn persistent_paths_are_not_volatile() {
        assert_eq!(root("/home/u/job.sh", &VolatileEnv::default()), None);
    }

    #[test]
    fn compares_path_components_not_prefixes() {
        let env = VolatileEnv::default();
        assert_eq!(root("/tmpfoo/x", &env), None);
        assert_eq!(root("/runner/x", &env), None);
    }

    #[test]
    fn unusable_environment_values_are_ignored() {
        let env = VolatileEnv {
            tmpdir: Some("/".into()),
            xdg_runtime_dir: Some("relative".into()),
        };
        assert_eq!(root("/home/u/job.sh", &env), None);
        assert_eq!(root("relative/x", &env), None);
    }
}
