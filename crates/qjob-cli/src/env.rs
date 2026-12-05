//! Settings from the process environment and the `--env-file`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The process environment backed by the values of an env file.
///
/// Variables set in the process always win. The values are never exported (`set_var` is
/// `unsafe`); every setting is read through [`Env::get`] instead.
#[derive(Debug, Default)]
pub struct Env {
    file: HashMap<String, OsString>,
    explicit_file: Option<PathBuf>,
}

impl Env {
    /// Reads `path`; a missing file or a directory counts as empty.
    ///
    /// # Errors
    ///
    /// A message when the file cannot be read or has a line that is not `KEY=value`.
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
        };
        let mut file = HashMap::new();
        for entry in dotenvy::from_read_iter(bytes.as_slice()) {
            let (key, value) =
                entry.map_err(|e| format!("Cannot parse {}: {e}", path.display()))?;
            file.insert(key, OsString::from(value));
        }
        Ok(Self {
            file,
            explicit_file: None,
        })
    }

    /// Records the env file the user named on the command line.
    #[must_use]
    pub fn with_explicit_file(mut self, path: Option<PathBuf>) -> Self {
        self.explicit_file = path;
        self
    }

    /// The env file named on the command line, if any.
    #[must_use]
    pub fn explicit_file(&self) -> Option<&Path> {
        self.explicit_file.as_deref()
    }

    /// The value of `name`: the process environment first, then the env file.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name).or_else(|| self.file.get(name).cloned())
    }

    /// The home directory: `$HOME` when set and not empty, else the system's answer.
    #[must_use]
    pub fn home(&self) -> Option<PathBuf> {
        self.get("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_and_directory_are_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Env::load(&dir.path().join("nope")).unwrap().file.is_empty());
        assert!(Env::load(dir.path()).unwrap().file.is_empty());
    }

    #[test]
    fn values_come_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("env");
        fs::write(
            &path,
            "# comment\nQJOB_TEST_ENV_ONLY_IN_FILE=\"http://x:1\"\n",
        )
        .unwrap();
        let env = Env::load(&path).unwrap();
        assert_eq!(
            env.get("QJOB_TEST_ENV_ONLY_IN_FILE"),
            Some("http://x:1".into())
        );
    }

    #[test]
    fn the_process_environment_wins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("env");
        fs::write(&path, "PATH=from-file\n").unwrap();
        let env = Env::load(&path).unwrap();
        assert_eq!(env.get("PATH"), std::env::var_os("PATH"));
    }

    #[test]
    fn a_bad_line_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("env");
        fs::write(&path, "this is not valid\n").unwrap();
        assert!(Env::load(&path).unwrap_err().starts_with("Cannot parse"));
    }
}
