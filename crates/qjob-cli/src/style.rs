//! Colors in the output, in the style of cargo.
//!
//! Styled text goes through `anstream`, which drops the styles when the stream is not a
//! terminal or `NO_COLOR` is set, and keeps them when `CLICOLOR_FORCE` is set.

use std::fmt::{self, Display};

use anstyle::{AnsiColor, Style};
use clap::builder::Styles;

/// The prefix of an error message.
pub const ERROR: Style = AnsiColor::Red.on_default().bold();
/// The prefix of a warning.
pub const WARNING: Style = AnsiColor::Yellow.on_default().bold();
/// The status word of a success message.
pub const SUCCESS: Style = AnsiColor::Green.on_default().bold();

const LITERAL: Style = AnsiColor::Cyan.on_default().bold();
const PLACEHOLDER: Style = AnsiColor::Cyan.on_default();

/// The colors of the help and usage errors, with cargo's palette.
pub const STYLES: Styles = Styles::styled()
    .header(SUCCESS)
    .usage(SUCCESS)
    .literal(LITERAL)
    .placeholder(PLACEHOLDER)
    .error(ERROR)
    .valid(LITERAL)
    .invalid(WARNING);

/// Prints `error: <message>` to stderr; only the prefix is styled.
pub fn error(message: impl Display) {
    anstream::eprintln!("{ERROR}error:{ERROR:#} {message}");
}

/// Prints `warning: <message>` to stderr; only the prefix is styled.
pub fn warning(message: impl Display) {
    anstream::eprintln!("{WARNING}warning:{WARNING:#} {message}");
}

/// `word` in the success style, for use inside a line printed with
/// [`println_styled`](crate::cmd::println_styled).
pub fn success(word: &str) -> impl Display {
    paint(SUCCESS, word)
}

/// Displays `text` wrapped in `style`.
fn paint(style: Style, text: &str) -> impl Display {
    fmt::from_fn(move |f| write!(f, "{style}{text}{style:#}"))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use anstream::{AutoStream, ColorChoice};

    use super::*;

    fn line(choice: ColorChoice) -> String {
        let mut out = AutoStream::new(Vec::new(), choice);
        writeln!(out, "{} job j1", success("Submitted")).unwrap();
        String::from_utf8(out.into_inner()).unwrap()
    }

    #[test]
    fn the_status_word_is_styled_when_colors_are_on() {
        assert_eq!(
            line(ColorChoice::Always),
            format!("{SUCCESS}Submitted{SUCCESS:#} job j1\n")
        );
    }

    #[test]
    fn the_line_is_plain_when_colors_are_off() {
        assert_eq!(line(ColorChoice::Never), "Submitted job j1\n");
    }
}
