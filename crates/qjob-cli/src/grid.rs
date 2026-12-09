//! Tables drawn in boxes with rounded corners.
//!
//! A [`Grid`] is columns and rows of [`Cell`]s; [`Grid::render`] draws it with Unicode box
//! characters, sized to the widest cell of each column. Cells may carry a style: the text then
//! holds ANSI escapes, which `anstream` drops when the output is not a terminal, so the text
//! must be printed through it. Widths are measured in terminal columns, so that wide characters
//! such as Japanese keep the borders aligned.

use std::fmt::Write as _;

use anstyle::{AnsiColor, Style};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The style of the box.
const BORDER: Style = AnsiColor::BrightBlack.on_default();
/// The style of the column titles.
const TITLE: Style = Style::new().bold();
/// The narrowest a column that gives way to a narrow terminal becomes.
const MIN_FLEX_WIDTH: usize = 12;

/// Where a cell's text sits in its column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    /// Against the left border.
    Left,
    /// Against the right border, as for numbers.
    Right,
}

/// What a column does when the grid is wider than the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    /// Stays as wide as its widest cell.
    Keep,
    /// Narrows; a longer text loses its start to `…`, as a path keeps its file name.
    CutStart,
    /// Narrows; a longer text continues on the next lines of the row.
    Wrap,
}

/// One column: its title, alignment and behavior in a narrow terminal.
#[derive(Clone, Debug)]
pub struct Column {
    title: String,
    align: Align,
    overflow: Overflow,
}

impl Column {
    /// A left-aligned column that keeps its width.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            align: Align::Left,
            overflow: Overflow::Keep,
        }
    }

    /// The column with its text against the right border.
    #[must_use]
    pub fn right(mut self) -> Self {
        self.align = Align::Right;
        self
    }

    /// The column with the given behavior in a narrow terminal.
    #[must_use]
    pub fn overflow(mut self, overflow: Overflow) -> Self {
        self.overflow = overflow;
        self
    }
}

/// The text of one cell and its style.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cell {
    text: String,
    style: Style,
}

impl Cell {
    /// `text` in `style`.
    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

impl From<String> for Cell {
    fn from(text: String) -> Self {
        Self::styled(text, Style::new())
    }
}

impl From<&str> for Cell {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

#[derive(Clone, Debug)]
enum Row {
    /// One cell per column.
    Cells(Vec<Cell>),
    /// One text across all columns, without the lines between them.
    Note(Cell),
    /// A horizontal line.
    Rule,
}

impl Row {
    /// Whether the lines between the columns run through this row.
    fn divided(&self) -> bool {
        matches!(self, Self::Cells(_))
    }
}

/// A table to draw in a box.
#[derive(Clone, Debug)]
pub struct Grid {
    columns: Vec<Column>,
    header: bool,
    rows: Vec<Row>,
}

impl Grid {
    /// A grid with the titles of `columns` as its first row.
    pub fn new(columns: Vec<Column>) -> Self {
        Self {
            columns,
            header: true,
            rows: Vec::new(),
        }
    }

    /// A grid without a title row, as for `label │ value` lines.
    pub fn headless(columns: Vec<Column>) -> Self {
        Self {
            header: false,
            ..Self::new(columns)
        }
    }

    /// Adds a row; missing cells are blank, and cells beyond the columns are dropped.
    pub fn row(&mut self, cells: impl IntoIterator<Item = impl Into<Cell>>) {
        let mut cells: Vec<Cell> = cells.into_iter().map(Into::into).collect();
        cells.resize_with(self.columns.len(), Cell::default);
        self.rows.push(Row::Cells(cells));
    }

    /// Adds a text that spans all columns, below the row it belongs to.
    pub fn note(&mut self, cell: impl Into<Cell>) {
        self.rows.push(Row::Note(cell.into()));
    }

    /// Adds a horizontal line, to set the rows above apart from those below.
    pub fn rule(&mut self) {
        self.rows.push(Row::Rule);
    }

    /// The box, without a trailing newline.
    ///
    /// With `max_width`, columns that may overflow narrow, the widest first, until the box fits
    /// or they reach their least width; notes wrap within the box.
    #[must_use]
    pub fn render(&self, max_width: Option<usize>) -> String {
        let widths = self.widths(max_width);
        // `│ a │ b │`: a border and a blank on both sides of each cell, shared between cells.
        let inner = widths
            .iter()
            .map(|w| w + 3)
            .sum::<usize>()
            .saturating_sub(3);

        let mut sequence: Vec<Row> = Vec::new();
        if self.header {
            let titles = self
                .columns
                .iter()
                .map(|c| Cell::styled(c.title.clone(), TITLE));
            sequence.push(Row::Cells(titles.collect()));
            if !self.rows.is_empty() {
                sequence.push(Row::Rule);
            }
        }
        sequence.extend(self.rows.iter().cloned());

        let mut lines = Vec::new();
        let mut above: Option<&Row> = None;
        for (at, row) in sequence.iter().enumerate() {
            match row {
                Row::Rule => {
                    let below = sequence[at + 1..].iter().find(|r| !matches!(r, Row::Rule));
                    lines.push(line('├', '┤', &widths, above, below));
                }
                Row::Cells(cells) => {
                    if above.is_none() {
                        lines.push(line('╭', '╮', &widths, None, Some(row)));
                    }
                    lines.extend(self.cell_lines(cells, &widths));
                    above = Some(row);
                }
                Row::Note(cell) => {
                    if above.is_none() {
                        lines.push(line('╭', '╮', &widths, None, Some(row)));
                    }
                    for piece in wrap(&cell.text, inner) {
                        let pad = inner - piece.width();
                        lines.push(format!(
                            "{BORDER}│{BORDER:#} {}{} {BORDER}│{BORDER:#}",
                            paint(&piece, cell.style),
                            " ".repeat(pad)
                        ));
                    }
                    above = Some(row);
                }
            }
        }
        if above.is_none() {
            lines.push(line('╭', '╮', &widths, None, None));
        }
        lines.push(line('╰', '╯', &widths, above, None));
        lines.join("\n")
    }

    /// The width of each column: its widest cell, narrowed to fit `max_width`, the last one
    /// widened for the notes when there is room.
    fn widths(&self, max_width: Option<usize>) -> Vec<usize> {
        let mut widths: Vec<usize> = self
            .columns
            .iter()
            .map(|c| if self.header { c.title.width() } else { 0 })
            .collect();
        for row in &self.rows {
            if let Row::Cells(cells) = row {
                for (width, cell) in widths.iter_mut().zip(cells) {
                    *width = (*width).max(cell.text.width());
                }
            }
        }
        let total = |widths: &[usize]| widths.iter().map(|w| w + 3).sum::<usize>() + 1;
        if let Some(max) = max_width {
            let mut excess = total(&widths).saturating_sub(max);
            let mut flexible: Vec<usize> = (0..widths.len())
                .filter(|&i| self.columns[i].overflow != Overflow::Keep)
                .collect();
            flexible.sort_by_key(|&i| std::cmp::Reverse(widths[i]));
            for i in flexible {
                let least = if self.header {
                    self.columns[i].title.width().max(MIN_FLEX_WIDTH)
                } else {
                    MIN_FLEX_WIDTH
                };
                let cut = excess.min(widths[i].saturating_sub(least));
                widths[i] -= cut;
                excess -= cut;
            }
        }
        let note = self
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Note(cell) => Some(cell.text.width()),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let inner = total(&widths).saturating_sub(4);
        if note > inner
            && let Some(last) = widths.last_mut()
        {
            let room = max_width.map_or(usize::MAX, |max| max.saturating_sub(inner + 4));
            *last += (note - inner).min(room);
        }
        widths
    }

    /// The lines of one row: as many as its tallest cell needs.
    fn cell_lines(&self, cells: &[Cell], widths: &[usize]) -> Vec<String> {
        let pieces: Vec<Vec<String>> = cells
            .iter()
            .zip(&self.columns)
            .zip(widths)
            .map(|((cell, column), &width)| match column.overflow {
                _ if cell.text.width() <= width => vec![cell.text.clone()],
                Overflow::Wrap => wrap(&cell.text, width),
                Overflow::CutStart => vec![cut_start(&cell.text, width)],
                Overflow::Keep => vec![cell.text.clone()],
            })
            .collect();
        let height = pieces.iter().map(Vec::len).max().unwrap_or(1);
        (0..height)
            .map(|line| {
                let mut text = format!("{BORDER}│{BORDER:#}");
                for (((piece, cell), column), &width) in
                    pieces.iter().zip(cells).zip(&self.columns).zip(widths)
                {
                    let piece = piece.get(line).map_or("", String::as_str);
                    let pad = " ".repeat(width.saturating_sub(piece.width()));
                    let piece = paint(piece, cell.style);
                    let _ = match column.align {
                        Align::Left => write!(text, " {piece}{pad} "),
                        Align::Right => write!(text, " {pad}{piece} "),
                    };
                    let _ = write!(text, "{BORDER}│{BORDER:#}");
                }
                text
            })
            .collect()
    }
}

/// A horizontal line between `above` and `below`, with a junction where the lines between the
/// columns of either row meet it.
fn line(
    left: char,
    right: char,
    widths: &[usize],
    above: Option<&Row>,
    below: Option<&Row>,
) -> String {
    let up = above.is_some_and(Row::divided);
    let down = below.is_some_and(Row::divided);
    let junction = match (up, down) {
        (true, true) => '┼',
        (true, false) => '┴',
        (false, true) => '┬',
        (false, false) => '─',
    };
    let parts: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
    format!(
        "{BORDER}{left}{}{right}{BORDER:#}",
        parts.join(&junction.to_string())
    )
}

/// `text` in `style`; plain text as it is.
fn paint(text: &str, style: Style) -> String {
    if text.is_empty() || style == Style::new() {
        text.to_owned()
    } else {
        format!("{style}{text}{style:#}")
    }
}

/// `text` cut at the end to at most `width` columns, with `…` in place of what is cut.
pub fn cut_end(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// `text` cut at the start to at most `width` columns, with `…` in place of what is cut.
fn cut_start(text: &str, width: usize) -> String {
    let mut kept = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        kept.push(c);
        used += w;
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

/// `text` in pieces of at most `width` columns; one empty piece for an empty text.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut pieces = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width && used > 0 {
            pieces.push(String::new());
            used = 0;
        }
        if let Some(last) = pieces.last_mut() {
            last.push(c);
        }
        used += w;
    }
    pieces
}

/// `text` without its ANSI escapes, as it shows where colors are off.
#[cfg(test)]
pub fn plain(text: &str) -> String {
    anstream::adapter::strip_str(text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Grid {
        let mut grid = Grid::new(vec![
            Column::new("NAME"),
            Column::new("SIZE").right(),
            Column::new("PATH").overflow(Overflow::CutStart),
        ]);
        grid.row(["alpha", "1", "/home/alice/work/run.sh"]);
        grid.row(["β", "1024", "/srv/x.sh"]);
        grid
    }

    #[test]
    fn a_grid_with_a_header() {
        assert_eq!(
            plain(&sample().render(None)),
            "\
╭───────┬──────┬─────────────────────────╮
│ NAME  │ SIZE │ PATH                    │
├───────┼──────┼─────────────────────────┤
│ alpha │    1 │ /home/alice/work/run.sh │
│ β     │ 1024 │ /srv/x.sh               │
╰───────┴──────┴─────────────────────────╯"
        );
    }

    #[test]
    fn a_narrow_terminal_cuts_the_start_of_a_path() {
        let text = plain(&sample().render(Some(34)));
        assert_eq!(
            text,
            "\
╭───────┬──────┬─────────────────╮
│ NAME  │ SIZE │ PATH            │
├───────┼──────┼─────────────────┤
│ alpha │    1 │ …ce/work/run.sh │
│ β     │ 1024 │ /srv/x.sh       │
╰───────┴──────┴─────────────────╯"
        );
        assert!(text.lines().all(|l| l.width() <= 34), "{text}");
    }

    #[test]
    fn a_column_that_keeps_its_width_lets_the_box_overflow() {
        let mut grid = Grid::new(vec![Column::new("A")]);
        grid.row(["a fairly long cell"]);
        assert_eq!(
            plain(&grid.render(Some(10))).lines().nth(3).unwrap(),
            "│ a fairly long cell │"
        );
    }

    #[test]
    fn wrapped_cells_make_a_row_taller() {
        let mut grid = Grid::headless(vec![
            Column::new(""),
            Column::new("").overflow(Overflow::Wrap),
        ]);
        grid.row(["Script", "/a/very/long/path/to/a/script.sh"]);
        grid.row(["User", "bob"]);
        assert_eq!(
            plain(&grid.render(Some(28))),
            "\
╭────────┬─────────────────╮
│ Script │ /a/very/long/pa │
│        │ th/to/a/script. │
│        │ sh              │
│ User   │ bob             │
╰────────┴─────────────────╯"
        );
    }

    #[test]
    fn notes_span_the_columns() {
        let mut grid = Grid::new(vec![Column::new("A"), Column::new("B")]);
        grid.row(["1", "2"]);
        grid.note("a note wider than both");
        grid.rule();
        grid.row(["3", "4"]);
        assert_eq!(
            plain(&grid.render(None)),
            "\
╭───┬────────────────────╮
│ A │ B                  │
├───┼────────────────────┤
│ 1 │ 2                  │
│ a note wider than both │
├───┬────────────────────┤
│ 3 │ 4                  │
╰───┴────────────────────╯"
        );
    }

    #[test]
    fn notes_wrap_in_a_narrow_terminal() {
        let mut grid = Grid::new(vec![Column::new("A"), Column::new("B")]);
        grid.row(["1", "2"]);
        grid.note("a note wider than both");
        assert_eq!(
            plain(&grid.render(Some(16))),
            "\
╭───┬──────────╮
│ A │ B        │
├───┼──────────┤
│ 1 │ 2        │
│ a note wider │
│  than both   │
╰──────────────╯"
        );
    }

    #[test]
    fn wide_characters_keep_the_borders_aligned() {
        let mut grid = Grid::new(vec![Column::new("NAME"), Column::new("N").right()]);
        grid.row(["学習ジョブ", "1"]);
        grid.row(["eval", "22"]);
        let text = plain(&grid.render(None));
        let widths: Vec<usize> = text.lines().map(UnicodeWidthStr::width).collect();
        assert!(widths.iter().all(|&w| w == widths[0]), "{text}");
        assert!(text.contains("│ 学習ジョブ │  1 │"), "{text}");
    }

    #[test]
    fn styles_wrap_the_text_and_not_the_padding() {
        let mut grid = Grid::headless(vec![Column::new("")]);
        let red = AnsiColor::Red.on_default();
        grid.row([Cell::styled("failed", red)]);
        grid.row(["cancelled"]);
        let row = grid.render(None).lines().nth(1).unwrap().to_owned();
        assert!(row.contains(&format!(" {red}failed{red:#}    ")), "{row:?}");
    }

    #[test]
    fn an_empty_grid_is_a_closed_box() {
        let grid = Grid::new(vec![Column::new("ID"), Column::new("NAME")]);
        assert_eq!(
            plain(&grid.render(None)),
            "\
╭────┬──────╮
│ ID │ NAME │
╰────┴──────╯"
        );
    }

    #[test]
    fn cutting() {
        assert_eq!(cut_end("train-a-very-long-job-name", 10), "train-a-v…");
        assert_eq!(cut_end("short", 10), "short");
        assert_eq!(cut_end("学習ジョブです", 7), "学習ジ…");
        assert_eq!(cut_start("/home/alice/run.sh", 8), "…/run.sh");
    }
}
