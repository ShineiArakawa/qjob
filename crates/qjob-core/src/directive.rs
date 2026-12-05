//! Parsing of `#QJOB` directives from job scripts.

use std::path::Path;

use crate::units::{parse_mem_mb, parse_priority, parse_py_int, parse_walltime_sec, py_repr};

/// Resources and options requested by a job script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directives {
    /// Job name, if given.
    pub name: Option<String>,
    /// CPU cores (at least 1).
    pub cpus: u32,
    /// GPU count.
    pub gpus: u32,
    /// Memory in megabytes.
    pub mem_mb: u32,
    /// Walltime limit in seconds; `None` means unlimited.
    pub walltime_sec: Option<u32>,
    /// Priority from 0 to 100.
    pub priority: u8,
    /// Environment variable names to carry into the job.
    pub env_keys: Vec<String>,
}

impl Default for Directives {
    fn default() -> Self {
        Self {
            name: None,
            cpus: 1,
            gpus: 0,
            mem_mb: 1024,
            walltime_sec: None,
            priority: 50,
            env_keys: Vec::new(),
        }
    }
}

/// Why directive parsing failed. The message is shown to users verbatim.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirectiveError {
    /// The script is missing or cannot be read.
    #[error("{0}")]
    NotFound(String),
    /// A directive is malformed.
    #[error("{0}")]
    Invalid(String),
}

/// Reads a script, parses its leading `#QJOB` block, then applies `overrides` on top.
///
/// # Errors
///
/// [`DirectiveError::NotFound`] if the path does not exist or cannot be read as a file,
/// [`DirectiveError::Invalid`] for a malformed directive.
pub fn parse_script(path: &Path, overrides: &[String]) -> Result<Directives, DirectiveError> {
    if !path.exists() {
        return Err(script_not_found(path));
    }
    let bytes = std::fs::read(path).map_err(|e| script_read_error(path, &e))?;
    parse_text(&String::from_utf8_lossy(&bytes), overrides)
}

/// The error for a script path that does not exist.
#[must_use]
pub fn script_not_found(path: &Path) -> DirectiveError {
    DirectiveError::NotFound(format!("Script not found: {}", path.display()))
}

/// The error for a script that exists but cannot be read, worded like Python's `OSError`.
#[must_use]
pub fn script_read_error(path: &Path, error: &std::io::Error) -> DirectiveError {
    let reason = error.to_string();
    let reason = reason.split(" (os error").next().unwrap_or(&reason);
    let errno = error
        .raw_os_error()
        .map_or_else(String::new, |n| format!("[Errno {n}] "));
    DirectiveError::NotFound(format!(
        "{errno}{reason}: {}",
        py_repr(&path.display().to_string())
    ))
}

/// Parses script text like [`parse_script`], without touching the filesystem.
///
/// # Errors
///
/// [`DirectiveError::Invalid`] for a malformed directive.
pub fn parse_text(text: &str, overrides: &[String]) -> Result<Directives, DirectiveError> {
    let combined = extract_directive_lines(text).join(" ");
    let mut argv = split_words(&combined)?;
    argv.extend(overrides.iter().cloned());
    parse_argv(&argv)
}

/// Splits text into words exactly like Python's `shlex.split(s)` (POSIX mode, no comments).
fn split_words(s: &str) -> Result<Vec<String>, DirectiveError> {
    let is_space = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            c if is_space(c) => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\\' => {
                let escaped = chars
                    .next()
                    .ok_or_else(|| invalid("No escaped character"))?;
                word.push(escaped);
                in_word = true;
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err(invalid("No closing quotation")),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('"' | '\\')) => word.push(e),
                            Some(e) => {
                                word.push('\\');
                                word.push(e);
                            }
                            None => return Err(invalid("No escaped character")),
                        },
                        Some(c) => word.push(c),
                        None => return Err(invalid("No closing quotation")),
                    }
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

fn invalid(message: &str) -> DirectiveError {
    DirectiveError::Invalid(message.to_owned())
}

/// Collects the arguments of `#QJOB` lines in the leading comment block.
fn extract_directive_lines(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    for line in text.split('\n') {
        if line.starts_with("#!") {
            continue;
        }
        if !line.starts_with('#') {
            break;
        }
        if let Some(args) = directive_args(line) {
            lines.push(args.to_owned());
        }
    }
    lines
}

/// Returns the text after `#QJOB` plus whitespace, if the line is a directive line.
fn directive_args(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("#QJOB")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let args = rest.trim_start();
    (!args.is_empty()).then_some(args)
}

fn parse_argv(argv: &[String]) -> Result<Directives, DirectiveError> {
    let invalid = |message: String| Err(DirectiveError::Invalid(message));
    let mut d = Directives::default();
    let mut it = argv.iter();

    while let Some(token) = it.next() {
        if !token.starts_with("--") {
            return invalid(format!("Unexpected token: {}", py_repr(token)));
        }
        let key = token.trim_start_matches('-');
        let Some(val) = it.next().filter(|v| !v.starts_with("--")) else {
            return invalid(format!("--{key} requires a value"));
        };
        match key {
            "name" => d.name = Some(val.clone()),
            "cpus" => d.cpus = parse_count(key, val, 1)?,
            "gpus" => d.gpus = parse_count(key, val, 0)?,
            "mem" => d.mem_mb = parse_mem_mb(val)?,
            "walltime" => d.walltime_sec = Some(parse_walltime_sec(val)?),
            "priority" => d.priority = parse_priority(val)?,
            "env" => {
                d.env_keys = val
                    .split(',')
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            _ => return invalid(format!("Unknown directive: --{key}")),
        }
    }
    Ok(d)
}

/// Parses an integer option that must be at least `min`.
fn parse_count(key: &str, val: &str, min: u32) -> Result<u32, DirectiveError> {
    let Some(n) = parse_py_int(val) else {
        return Err(DirectiveError::Invalid(format!(
            "--{key} must be an integer, got {}",
            py_repr(val)
        )));
    };
    if n < i128::from(min) {
        let bound = if min == 0 { ">=" } else { ">" };
        return Err(DirectiveError::Invalid(format!(
            "--{key} must be {bound} 0, got {n}"
        )));
    }
    u32::try_from(n)
        .map_err(|_| DirectiveError::Invalid(format!("--{key} must be <= {}, got {n}", u32::MAX)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `content` to a temp `job.sh` and parses it with `overrides`.
    fn run(content: &str, overrides: &[&str]) -> Result<Directives, DirectiveError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.sh");
        std::fs::write(&path, content).unwrap();
        let overrides: Vec<String> = overrides.iter().map(|s| (*s).to_owned()).collect();
        parse_script(&path, &overrides)
    }

    fn parse(content: &str) -> Directives {
        run(content, &[]).unwrap()
    }

    fn parse_err(content: &str) -> String {
        run(content, &[]).unwrap_err().to_string()
    }

    const PLAIN: &str = "#!/bin/bash\npython x.py\n";

    mod full_directives {
        use super::*;

        #[test]
        fn name() {
            let d = parse("#!/bin/bash\n#QJOB --name train-resnet\npython train.py\n");
            assert_eq!(d.name.as_deref(), Some("train-resnet"));
        }

        #[test]
        fn cpus() {
            assert_eq!(
                parse("#!/bin/bash\n#QJOB --cpus 8\npython train.py\n").cpus,
                8
            );
        }

        #[test]
        fn gpus() {
            assert_eq!(
                parse("#!/bin/bash\n#QJOB --gpus 2\npython train.py\n").gpus,
                2
            );
        }

        #[test]
        fn walltime_hhmmss() {
            let d = parse("#!/bin/bash\n#QJOB --walltime 02:30:00\npython train.py\n");
            assert_eq!(d.walltime_sec, Some(9000));
        }

        #[test]
        fn walltime_mmss() {
            let d = parse("#!/bin/bash\n#QJOB --walltime 50:00\npython train.py\n");
            assert_eq!(d.walltime_sec, Some(3000));
        }

        #[test]
        fn priority_word_low() {
            assert_eq!(parse("#QJOB --priority low\npython x.py\n").priority, 20);
        }

        #[test]
        fn priority_word_normal() {
            assert_eq!(parse("#QJOB --priority normal\npython x.py\n").priority, 50);
        }

        #[test]
        fn priority_word_high() {
            assert_eq!(parse("#QJOB --priority high\npython x.py\n").priority, 80);
        }

        #[test]
        fn priority_numeric() {
            assert_eq!(parse("#QJOB --priority 75\npython x.py\n").priority, 75);
        }

        #[test]
        fn env_keys() {
            let d =
                parse("#!/bin/bash\n#QJOB --env CUDA_VISIBLE_DEVICES,HOME,PATH\npython train.py\n");
            assert_eq!(d.env_keys, ["CUDA_VISIBLE_DEVICES", "HOME", "PATH"]);
        }

        #[test]
        fn all_directives_combined() {
            let d = parse(
                "#!/bin/bash\n#QJOB --name train-resnet\n#QJOB --cpus 4\n#QJOB --gpus 2\n\
                 #QJOB --mem 16G\n#QJOB --walltime 02:30:00\n#QJOB --priority high\n\
                 #QJOB --env CUDA_VISIBLE_DEVICES,HOME\npython train.py\n",
            );
            assert_eq!(
                d,
                Directives {
                    name: Some("train-resnet".to_owned()),
                    cpus: 4,
                    gpus: 2,
                    mem_mb: 16384,
                    walltime_sec: Some(9000),
                    priority: 80,
                    env_keys: vec!["CUDA_VISIBLE_DEVICES".to_owned(), "HOME".to_owned()],
                }
            );
        }
    }

    mod defaults {
        use super::*;

        #[test]
        fn cpus_default() {
            assert_eq!(parse(PLAIN).cpus, 1);
        }

        #[test]
        fn gpus_default() {
            assert_eq!(parse(PLAIN).gpus, 0);
        }

        #[test]
        fn mem_mb_default() {
            assert_eq!(parse(PLAIN).mem_mb, 1024);
        }

        #[test]
        fn priority_default() {
            assert_eq!(parse(PLAIN).priority, 50);
        }

        #[test]
        fn walltime_default_is_none() {
            assert_eq!(parse(PLAIN).walltime_sec, None);
        }

        #[test]
        fn name_default_is_none() {
            assert_eq!(parse(PLAIN).name, None);
        }

        #[test]
        fn env_keys_default_is_empty() {
            assert_eq!(parse(PLAIN).env_keys, Vec::<String>::new());
        }
    }

    mod mem_parsing {
        use super::*;

        fn mem(value: &str) -> u32 {
            parse(&format!("#QJOB --mem {value}\npython x.py\n")).mem_mb
        }

        #[test]
        fn megabytes() {
            assert_eq!(mem("512M"), 512);
        }

        #[test]
        fn gigabytes() {
            assert_eq!(mem("4G"), 4096);
        }

        #[test]
        fn gigabytes_decimal() {
            assert_eq!(mem("1.5G"), 1536);
        }

        #[test]
        fn kilobytes() {
            assert_eq!(mem("2048K"), 2);
        }

        #[test]
        fn terabytes() {
            assert_eq!(mem("1T"), 1024 * 1024);
        }

        #[test]
        fn case_insensitive() {
            assert_eq!(mem("8g"), 8192);
        }

        #[test]
        fn with_b_suffix() {
            assert_eq!(mem("4GB"), 4096);
        }
    }

    mod directive_block_boundary {
        use super::*;

        #[test]
        fn stops_at_non_comment_line() {
            let d = parse("#QJOB --cpus 4\necho hello\n#QJOB --gpus 99\npython x.py\n");
            assert_eq!((d.cpus, d.gpus), (4, 0));
        }

        #[test]
        fn stops_at_blank_line() {
            let d = parse("#QJOB --cpus 4\n\n#QJOB --gpus 99\npython x.py\n");
            assert_eq!((d.cpus, d.gpus), (4, 0));
        }

        #[test]
        fn shebang_is_skipped() {
            assert_eq!(parse("#!/bin/bash\n#QJOB --cpus 4\npython x.py\n").cpus, 4);
        }

        #[test]
        fn non_qjob_comments_are_ignored() {
            assert_eq!(
                parse("# This is a regular comment.\n#QJOB --cpus 4\npython x.py\n").cpus,
                4
            );
        }

        #[test]
        fn crlf_line_endings_are_accepted() {
            assert_eq!(
                parse("#!/bin/bash\r\n#QJOB --cpus 4\r\npython x.py\r\n").cpus,
                4
            );
        }
    }

    mod file_errors {
        use super::*;

        #[test]
        fn missing_file() {
            let err = parse_script(Path::new("/nonexistent/path/job.sh"), &[]).unwrap_err();
            assert_eq!(
                err,
                DirectiveError::NotFound("Script not found: /nonexistent/path/job.sh".to_owned())
            );
        }

        #[test]
        fn path_as_string() {
            assert_eq!(run("#QJOB --cpus 2\npython x.py\n", &[]).unwrap().cpus, 2);
        }

        #[test]
        fn directory_is_not_a_script() {
            let dir = tempfile::tempdir().unwrap();
            let err = parse_script(dir.path(), &[]).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("[Errno 21] Is a directory: '{}'", dir.path().display())
            );
            assert!(matches!(err, DirectiveError::NotFound(_)));
        }
    }

    mod invalid_values {
        use super::*;

        #[test]
        fn cpus_zero() {
            assert_eq!(
                parse_err("#QJOB --cpus 0\npython x.py\n"),
                "--cpus must be > 0, got 0"
            );
        }

        #[test]
        fn cpus_negative() {
            assert_eq!(
                parse_err("#QJOB --cpus -1\npython x.py\n"),
                "--cpus must be > 0, got -1"
            );
        }

        #[test]
        fn cpus_non_integer() {
            assert_eq!(
                parse_err("#QJOB --cpus two\npython x.py\n"),
                "--cpus must be an integer, got 'two'"
            );
        }

        #[test]
        fn gpus_negative() {
            assert_eq!(
                parse_err("#QJOB --gpus -1\npython x.py\n"),
                "--gpus must be >= 0, got -1"
            );
        }

        #[test]
        fn mem_unknown_unit() {
            assert_eq!(
                parse_err("#QJOB --mem 16X\npython x.py\n"),
                "Invalid --mem value: '16X'  (e.g. 8G, 512M, 2048)"
            );
        }

        #[test]
        fn mem_empty_string() {
            assert_eq!(
                parse_err("#QJOB --mem \"\"\npython x.py\n"),
                "Invalid --mem value: ''  (e.g. 8G, 512M, 2048)"
            );
        }

        #[test]
        fn walltime_bad_format() {
            assert_eq!(
                parse_err("#QJOB --walltime 2hours\npython x.py\n"),
                "Invalid --walltime: '2hours'  (e.g. 02:30:00)"
            );
        }

        #[test]
        fn walltime_invalid_minutes() {
            assert_eq!(
                parse_err("#QJOB --walltime 01:99:00\npython x.py\n"),
                "Invalid --walltime value: '01:99:00'. Minutes and seconds must be 0\u{2013}59."
            );
        }

        #[test]
        fn walltime_invalid_seconds() {
            assert_eq!(
                parse_err("#QJOB --walltime 01:00:99\npython x.py\n"),
                "Invalid --walltime value: '01:00:99'. Minutes and seconds must be 0\u{2013}59."
            );
        }

        #[test]
        fn priority_out_of_range() {
            assert_eq!(
                parse_err("#QJOB --priority 101\npython x.py\n"),
                "--priority must be 0\u{2013}100, got 101"
            );
        }

        #[test]
        fn priority_negative() {
            assert_eq!(
                parse_err("#QJOB --priority -1\npython x.py\n"),
                "--priority must be 0\u{2013}100, got -1"
            );
        }

        #[test]
        fn priority_unknown_word() {
            assert_eq!(
                parse_err("#QJOB --priority urgent\npython x.py\n"),
                "--priority must be low/normal/high or 0\u{2013}100, got 'urgent'"
            );
        }

        #[test]
        fn unknown_directive() {
            assert_eq!(
                parse_err("#QJOB --unknown value\npython x.py\n"),
                "Unknown directive: --unknown"
            );
        }

        #[test]
        fn directive_missing_value() {
            assert_eq!(
                parse_err("#QJOB --cpus\npython x.py\n"),
                "--cpus requires a value"
            );
        }

        #[test]
        fn bare_token_without_dashes() {
            assert_eq!(
                parse_err("#QJOB cpus 4\npython x.py\n"),
                "Unexpected token: 'cpus'"
            );
        }

        #[test]
        fn unterminated_quote() {
            assert_eq!(
                parse_err("#QJOB --name \"abc\npython x.py\n"),
                "No closing quotation"
            );
        }

        #[test]
        fn cpus_above_u32() {
            assert_eq!(
                parse_err("#QJOB --cpus 4294967296\npython x.py\n"),
                "--cpus must be <= 4294967295, got 4294967296"
            );
        }
    }

    mod overrides {
        use super::*;

        #[test]
        fn override_beats_script_directive() {
            let d = run(
                "#!/bin/bash\n#QJOB --name from-script --cpus 2\npython x.py\n",
                &["--cpus", "4", "--name", "from-cli"],
            )
            .unwrap();
            assert_eq!(d.cpus, 4);
            assert_eq!(d.name.as_deref(), Some("from-cli"));
        }

        #[test]
        fn override_without_script_directives() {
            let d = run(PLAIN, &["--gpus", "2", "--mem", "8G"]).unwrap();
            assert_eq!((d.gpus, d.mem_mb), (2, 8192));
        }

        #[test]
        fn script_directive_kept_when_not_overridden() {
            let d = run("#QJOB --cpus 2 --gpus 1\npython x.py\n", &["--cpus", "4"]).unwrap();
            assert_eq!((d.cpus, d.gpus), (4, 1));
        }

        #[test]
        fn invalid_override_value() {
            let err = run("#QJOB --cpus 2\npython x.py\n", &["--cpus", "0"]).unwrap_err();
            assert_eq!(err.to_string(), "--cpus must be > 0, got 0");
        }

        #[test]
        fn unknown_override_key() {
            let err = run("#QJOB --cpus 2\npython x.py\n", &["--bogus", "1"]).unwrap_err();
            assert_eq!(err.to_string(), "Unknown directive: --bogus");
        }
    }

    mod return_type {
        use super::*;

        #[test]
        fn returns_job_directives() {
            let d: Directives = parse(PLAIN);
            assert_eq!(d, Directives::default());
        }
    }

    mod tokenizer {
        use super::*;
        use rstest::rstest;

        /// Expected values come from `python3 -I -c 'import shlex,sys; print(shlex.split(sys.argv[1]))'`.
        #[rstest]
        #[case(r"--name #1 --cpus 4", &["--name", "#1", "--cpus", "4"])]
        #[case(r"--cpus 2 #x --gpus 1", &["--cpus", "2", "#x", "--gpus", "1"])]
        #[case(r#"--name "a b""#, &["--name", "a b"])]
        #[case(r#"--name 'a "b"'"#, &["--name", r#"a "b""#])]
        #[case(r#"--name "a\$b""#, &["--name", r"a\$b"])]
        #[case(r"--name a\ b", &["--name", "a b"])]
        #[case(r#"--name """#, &["--name", ""])]
        #[case(r#""a\\b" x"#, &[r"a\b", "x"])]
        #[case(r#""a\"b""#, &[r#"a"b"#])]
        #[case(r#"a"b c"d"#, &["ab cd"])]
        #[case("a'b c'd", &["ab cd"])]
        #[case("a\\\nb", &["a\nb"])]
        #[case("  x\ty  ", &["x", "y"])]
        #[case(r#""a\nb""#, &[r"a\nb"])]
        #[case("", &[])]
        fn matches_python(#[case] input: &str, #[case] expected: &[&str]) {
            assert_eq!(split_words(input).unwrap(), expected);
        }

        #[rstest]
        #[case(r"a\", "No escaped character")]
        #[case(r#""a\"#, "No escaped character")]
        #[case(r#""abc"#, "No closing quotation")]
        #[case("'abc", "No closing quotation")]
        fn errors_match_python(#[case] input: &str, #[case] message: &str) {
            assert_eq!(split_words(input).unwrap_err().to_string(), message);
        }
    }

    mod quoting_in_scripts {
        use super::*;

        #[test]
        fn hash_token_is_a_value_not_a_comment() {
            let d = parse("#QJOB --name #1\n#QJOB --cpus 4\npython x.py\n");
            assert_eq!((d.name.as_deref(), d.cpus), (Some("#1"), 4));
        }

        #[test]
        fn hash_token_is_an_unexpected_token() {
            assert_eq!(
                parse_err("#QJOB --cpus 2 #x\n#QJOB --gpus 1\npython x.py\n"),
                "Unexpected token: '#x'"
            );
        }

        #[test]
        fn lines_are_joined() {
            let d = parse("#QJOB --cpus 2\n#QJOB --gpus 1\npython x.py\n");
            assert_eq!((d.cpus, d.gpus), (2, 1));
        }

        #[test]
        fn quoted_names() {
            assert_eq!(parse("#QJOB --name \"a b\"\n").name.as_deref(), Some("a b"));
            assert_eq!(
                parse("#QJOB --name 'a \"b\"'\n").name.as_deref(),
                Some("a \"b\"")
            );
            assert_eq!(
                parse("#QJOB --name \"a\\$b\"\n").name.as_deref(),
                Some("a\\$b")
            );
            assert_eq!(parse("#QJOB --name a\\ b\n").name.as_deref(), Some("a b"));
            assert_eq!(parse("#QJOB --name \"\"\n").name.as_deref(), Some(""));
        }

        #[test]
        fn trailing_backslash() {
            assert_eq!(
                parse_err("#QJOB --name a\\\npython x.py\n"),
                "No escaped character"
            );
        }
    }

    #[test]
    fn parse_text_needs_no_file() {
        let d = parse_text("#QJOB --gpus 1\n", &["--cpus".to_owned(), "3".to_owned()]).unwrap();
        assert_eq!((d.gpus, d.cpus), (1, 3));
    }
}
