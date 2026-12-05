//! Settings from the process environment and the `--env-file`.
//!
//! Messages about an env file name the file and a line number, never a line: a line can hold a
//! password, such as the one in `QJOB_DB_URL`.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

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
    /// Reads the env file named with `--env-file`; a missing file or a directory counts as empty.
    ///
    /// # Errors
    ///
    /// A message when the file cannot be read or has a line that dotenvy cannot parse.
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        match parse(&bytes) {
            (file, bad) if bad.is_empty() => Ok(Self::with_file(file)),
            (_, bad) => Err(format!(
                "Cannot parse line {} of {}.",
                bad[0],
                path.display()
            )),
        }
    }

    /// Reads the default `.env`, using what can be read; returns a warning for each problem.
    ///
    /// The file is found in whatever directory the user happens to be in, so it is read only
    /// when it is the user's to trust (see [`distrust`]); otherwise it is ignored with a warning.
    pub fn load_default(path: &Path) -> (Self, Vec<String>) {
        let shown = path.display();
        let bytes = match read_default(path) {
            Ok(bytes) => bytes,
            Err(warning) => return (Self::default(), vec![warning]),
        };
        let (file, bad) = parse(&bytes);
        let warnings = bad
            .into_iter()
            .map(|line| format!("cannot parse line {line} of {shown}; the line is ignored"))
            .collect();
        (Self::with_file(file), warnings)
    }

    fn with_file(file: HashMap<String, OsString>) -> Self {
        Self {
            file,
            explicit_file: None,
        }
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

    /// The env file's entries whose names the process environment lacks, sorted by name.
    #[must_use]
    pub fn file_only_vars(&self) -> Vec<(String, String)> {
        let mut vars: Vec<(String, String)> = self
            .file
            .iter()
            .filter(|(name, _)| std::env::var_os(name).is_none())
            .filter_map(|(name, value)| Some((name.clone(), value.to_str()?.to_owned())))
            .collect();
        vars.sort_unstable();
        vars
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

/// The content of `path`; a missing file or a directory is empty.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    match fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        read => read,
    }
}

/// A user and a group: the owner of a file, or the one who reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    uid: u32,
    gid: u32,
}

const OTHER_OWNER: &str = "belongs to another user";
const OTHER_WRITERS: &str = "can be written by other users";

/// Why a default env file of `owner` with `mode` is not `reader`'s to trust, if it is not.
///
/// The file says where the API token is sent and which database an admin command changes, so
/// whoever can write it can take both. It counts only when it belongs to the reader or to
/// root and nobody else may write it. Its group may, when that is the reader's own group: a
/// umask of 002 gives 0664 on hosts with one group per user.
fn distrust(owner: Identity, mode: u32, reader: Identity) -> Option<&'static str> {
    if owner.uid != reader.uid && owner.uid != 0 {
        return Some(OTHER_OWNER);
    }
    let group_writes = mode & 0o020 != 0 && owner.gid != reader.gid;
    (mode & 0o002 != 0 || group_writes).then_some(OTHER_WRITERS)
}

/// The content of the default env file at `path`, or the warning that explains why it is
/// ignored; a missing file or a directory is empty.
///
/// Owner and mode are those of the opened file, so the path cannot be swapped between the
/// check and the read.
fn read_default(path: &Path) -> Result<Vec<u8>, String> {
    let shown = path.display();
    let unreadable = |e: io::Error| format!("cannot read {shown}: {e}; the file is ignored");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(e)),
    };
    let meta = file.metadata().map_err(unreadable)?;
    let owner = Identity {
        uid: meta.uid(),
        gid: meta.gid(),
    };
    let reader = Identity {
        uid: nix::unistd::geteuid().as_raw(),
        gid: nix::unistd::getegid().as_raw(),
    };
    if let Some(reason) = distrust(owner, meta.mode(), reader) {
        return Err(format!(
            "{shown} {reason}; the file is ignored (name it with --env-file to use it)"
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(unreadable)?;
    Ok(bytes)
}

/// The entries of an env file, the last of a name winning, and the numbers of the lines on
/// which an entry that cannot be parsed starts.
///
/// dotenvy reports neither where an error is nor where a value spanning lines starts, so it
/// reads through [`Lines`], which counts the lines it has handed out.
fn parse(text: &[u8]) -> (HashMap<String, OsString>, Vec<usize>) {
    let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
    let handed_out = Rc::new(Cell::new(0));
    let lines = Lines {
        rest: text,
        handed_out: Rc::clone(&handed_out),
        at_line_start: true,
    };
    let mut entries = HashMap::new();
    let mut bad = Vec::new();
    let mut done = 0;
    for entry in dotenvy::from_read_iter(lines) {
        match entry {
            Ok((name, value)) => {
                entries.insert(name, OsString::from(value));
            }
            // Bytes that are not UTF-8 fail the line being read, comment or not.
            Err(dotenvy::Error::Io(_)) => bad.push(handed_out.get()),
            Err(_) => bad.push(statement_start(text, done).unwrap_or(handed_out.get())),
        }
        done = handed_out.get();
    }
    (entries, bad)
}

/// The number of the first line after line `after` that is neither blank nor a comment.
fn statement_start(text: &[u8], after: usize) -> Option<usize> {
    text.split(|&byte| byte == b'\n')
        .enumerate()
        .skip(after)
        .find(|(_, line)| !matches!(line.trim_ascii().first(), None | Some(b'#')))
        .map(|(index, _)| index + 1)
}

/// Hands its text out at most one line per read, counting the lines started.
///
/// dotenvy reads through a `BufReader`, which then never holds more than the line being read:
/// once dotenvy yields an entry, the count is the entry's last line.
struct Lines<'a> {
    rest: &'a [u8],
    handed_out: Rc<Cell<usize>>,
    at_line_start: bool,
}

impl Read for Lines<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let line_end = self
            .rest
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(self.rest.len(), |newline| newline + 1);
        let n = line_end.min(buf.len());
        if n == 0 {
            return Ok(0);
        }
        if self.at_line_start {
            self.handed_out.set(self.handed_out.get() + 1);
        }
        let (chunk, rest) = self.rest.split_at(n);
        buf[..n].copy_from_slice(chunk);
        self.at_line_start = chunk.ends_with(b"\n");
        self.rest = rest;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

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
    fn file_only_vars_leave_out_what_the_process_sets() {
        let (_dir, path) = env_file("PATH=from-file\nQJOBNOSUCHVAR=from-file\n");
        let env = Env::load(&path).unwrap();
        assert_eq!(
            env.file_only_vars(),
            [("QJOBNOSUCHVAR".to_owned(), "from-file".to_owned())]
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

    /// An env file in a new temporary directory.
    fn env_file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("env");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    const BROKEN: &str = "# comment\n\nA=1\nSECRET=hunter2 x\nB='two\nlines'\nC=\"open hunter2\n";

    #[test]
    fn a_bad_line_is_an_error_naming_its_number_only() {
        let (_dir, path) = env_file(BROKEN);
        let error = Env::load(&path).unwrap_err();
        assert_eq!(error, format!("Cannot parse line 4 of {}.", path.display()));
    }

    #[test]
    fn the_default_file_skips_bad_lines_with_a_warning() {
        let (_dir, path) = env_file(BROKEN);
        let (env, warnings) = Env::load_default(&path);
        let shown = path.display();
        assert_eq!(
            warnings,
            [
                format!("cannot parse line 4 of {shown}; the line is ignored"),
                format!("cannot parse line 7 of {shown}; the line is ignored"),
            ]
        );
        assert_eq!(env.file.get("A"), Some(&"1".into()));
        assert_eq!(env.file.get("B"), Some(&"two\nlines".into()));
        assert_eq!(env.file.len(), 2);
    }

    #[test]
    fn a_line_that_is_not_utf8_is_reported_as_itself() {
        let (entries, bad) = parse(b"A=1\n# caf\xe9\nB=2\n");
        assert_eq!(bad, [2]);
        assert_eq!((&entries["A"], &entries["B"]), (&"1".into(), &"2".into()));
    }

    #[test]
    fn an_unreadable_default_file_is_a_warning() {
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let (_dir, path) = env_file("A=1\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let (env, warnings) = Env::load_default(&path);
        assert!(env.file.is_empty());
        let [warning] = warnings.as_slice() else {
            panic!("{warnings:?}");
        };
        assert!(warning.starts_with(&format!("cannot read {}: ", path.display())));
        assert!(Env::load(&path).unwrap_err().starts_with("Cannot read "));
    }

    /// Whoever can write the default file decides where the token is sent.
    #[test]
    fn a_default_file_that_others_may_write_is_ignored() {
        let (_dir, path) = env_file("QJOB_API_URL=http://elsewhere\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let (env, warnings) = Env::load_default(&path);
        assert!(env.file.is_empty());
        assert_eq!(
            warnings,
            [format!(
                "{} can be written by other users; the file is ignored (name it with \
                 --env-file to use it)",
                path.display()
            )]
        );
        // Naming the file is a decision of the user.
        assert_eq!(Env::load(&path).unwrap().file.len(), 1);
    }

    #[test]
    fn a_default_file_of_ones_own_is_read() {
        let (_dir, path) = env_file("A=1\n");
        for mode in [0o600, 0o644, 0o664] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let (env, warnings) = Env::load_default(&path);
            assert_eq!(warnings, [""; 0], "{mode:o}");
            assert_eq!(env.file.len(), 1, "{mode:o}");
        }
    }

    #[test]
    fn default_files_are_trusted_by_owner_and_mode() {
        const ME: Identity = Identity {
            uid: 1000,
            gid: 1000,
        };
        let distrust = |uid, gid, mode| distrust(Identity { uid, gid }, mode, ME);
        assert_eq!(distrust(1000, 1000, 0o644), None);
        assert_eq!(distrust(0, 0, 0o644), None);
        // The user's own group may write: with a group per user, 0664 is what a umask of 002
        // gives.
        assert_eq!(distrust(1000, 1000, 0o664), None);
        assert_eq!(distrust(1001, 1000, 0o600), Some(OTHER_OWNER));
        assert_eq!(distrust(1001, 1001, 0o644), Some(OTHER_OWNER));
        assert_eq!(distrust(1000, 2000, 0o664), Some(OTHER_WRITERS));
        assert_eq!(distrust(1000, 1000, 0o646), Some(OTHER_WRITERS));
        assert_eq!(distrust(0, 0, 0o666), Some(OTHER_WRITERS));
        assert_eq!(distrust(0, 50, 0o664), Some(OTHER_WRITERS));
        // Root reads only what root controls.
        let root = Identity { uid: 0, gid: 0 };
        assert_eq!(super::distrust(ME, 0o600, root), Some(OTHER_OWNER));
        assert_eq!(super::distrust(root, 0o644, root), None);
    }

    #[test]
    fn a_missing_default_file_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let (env, warnings) = Env::load_default(&dir.path().join(".env"));
        assert!(env.file.is_empty());
        assert_eq!(warnings, Vec::<String>::new());
    }

    /// The parsed file, which must have no bad line.
    fn parsed(text: &str) -> HashMap<String, OsString> {
        let (entries, bad) = parse(text.as_bytes());
        assert!(bad.is_empty(), "bad lines {bad:?} in {text:?}");
        entries
    }

    /// What the README says about dotenvy's syntax.
    #[test]
    fn dotenvy_syntax_differs_from_python_dotenv() {
        // `$NAME` is expanded also without braces (python-dotenv expands only `${NAME}`), also
        // in double quotes; the name ends before the first character that is not a letter or
        // digit.
        let env = parsed("QA=x\nB=$QA-y\nC=${QA}z\nD=\"$QA y\"\nE=$QA_y\nF=p$QJOBNOSUCHNAME\n");
        assert_eq!(env["B"], "x-y");
        assert_eq!(env["C"], "xz");
        assert_eq!(env["D"], "x y");
        assert_eq!(env["E"], "x_y");
        assert_eq!(env["F"], "p");
        // dotenvy takes the closing quote right after `$NAME` for part of the value.
        assert_eq!(parse(b"QA=x\nD=\"$QA\"\n").1, [2]);
        // An unquoted value must not contain spaces.
        assert_eq!(parse(b"A=my run\n").1, [1]);
        // Single quotes keep `$`, spaces and backslashes as they are.
        let env = parsed("QA=x\nG='p$QA ${QA} a\\b'\n");
        assert_eq!(env["G"], "p$QA ${QA} a\\b");
        // Outside single quotes, `\` must start an escape that dotenvy knows.
        assert_eq!(parse(b"A=a\\b\n").1, [1]);
        assert_eq!(parse(b"A=\"a\\b\"\n").1, [1]);
        // A single-quoted value must not end with `\`: the lines after it are read into it, and
        // the entry fails with them.
        let (entries, bad) = parse(b"A='x\\'\nB=2\n");
        assert_eq!((entries.len(), bad), (0, vec![1]));
    }
}
