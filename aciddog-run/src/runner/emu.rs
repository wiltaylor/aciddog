use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode, test::TermSize};
use alacritty_terminal::vte::ansi;
use serde::Serialize;

/// alacritty_terminal-backed virtual screen. All access goes through a Mutex
/// owned by the session. This wrapper is the seam that isolates the rest of
/// the runner from the emulator choice.
pub struct Emulator {
    term: Term<VoidListener>,
    parser: ansi::Processor,
    seq: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScreenSnapshot {
    pub seq: u64,
    pub rows: u16,
    pub cols: u16,
    pub alt_screen: bool,
    pub cursor: Cursor,
    pub lines: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cells: Option<Vec<Vec<CellInfo>>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CellInfo {
    pub c: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fg: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub inverse: bool,
}

impl Emulator {
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Self {
        let config = Config {
            scrolling_history: scrollback,
            ..Default::default()
        };
        let size = TermSize::new(cols as usize, rows as usize);
        Emulator {
            term: Term::new(config, &size, VoidListener),
            parser: ansi::Processor::new(),
            seq: 0,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> u64 {
        self.parser.advance(&mut self.term, bytes);
        self.seq += 1;
        self.seq
    }

    #[allow(dead_code)]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.term
            .resize(TermSize::new(cols as usize, rows as usize));
    }

    /// True when the child has enabled application cursor keys (DECCKM).
    pub fn application_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    fn line_text(&self, line: Line) -> String {
        let grid = self.term.grid();
        let cols = grid.columns();
        let mut out = String::with_capacity(cols);
        for col in 0..cols {
            let cell = &grid[line][Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            out.push(cell.c);
        }
        out.truncate(out.trim_end().len());
        out
    }

    /// Visible screen, optionally scrolled back `scrollback` history lines.
    pub fn snapshot(&mut self, scrollback: usize, with_cells: bool) -> ScreenSnapshot {
        let grid = self.term.grid();
        let rows = grid.screen_lines();
        let cols = grid.columns();
        let history = grid.history_size();
        let back = scrollback.min(history) as i32;

        let lines: Vec<String> = (0..rows)
            .map(|r| self.line_text(Line(r as i32 - back)))
            .collect();
        let cells = with_cells.then(|| {
            let grid = self.term.grid();
            (0..rows)
                .map(|r| {
                    (0..cols)
                        .map(|c| cell_info(&grid[Line(r as i32 - back)][Column(c)]))
                        .collect()
                })
                .collect()
        });

        let grid = self.term.grid();
        let cursor = grid.cursor.point;
        ScreenSnapshot {
            seq: self.seq,
            rows: rows as u16,
            cols: cols as u16,
            alt_screen: self.term.mode().contains(TermMode::ALT_SCREEN),
            cursor: Cursor {
                row: cursor.line.0.max(0) as u16,
                col: cursor.column.0 as u16,
                visible: self.term.mode().contains(TermMode::SHOW_CURSOR),
            },
            lines,
            cells,
        }
    }

    /// The bottom `n` rows of the live screen as text — the region state
    /// heuristics scan (prompts, spinners, dialogs live there).
    pub fn bottom_rows(&self, n: u16) -> Vec<String> {
        let rows = self.term.grid().screen_lines();
        let start = rows.saturating_sub(n as usize);
        (start..rows)
            .map(|r| self.line_text(Line(r as i32)))
            .collect()
    }

    /// Fetch `lines` history lines, skipping the newest `offset` lines.
    /// History = scrollback + live screen, oldest first. Returns
    /// (lines, total_scrollback_available).
    pub fn scrollback_lines(&mut self, lines: usize, offset: usize) -> (Vec<String>, usize) {
        let grid = self.term.grid();
        let history = grid.history_size();
        let rows = grid.screen_lines();

        let total = history + rows;
        let end = total.saturating_sub(offset);
        let start = end.saturating_sub(lines);
        let out = (start..end)
            .map(|idx| self.line_text(Line(idx as i32 - history as i32)))
            .collect();
        (out, history)
    }
}

fn cell_info(cell: &alacritty_terminal::term::cell::Cell) -> CellInfo {
    use alacritty_terminal::vte::ansi::Color;
    let color_json = |c: &Color| -> Option<serde_json::Value> {
        match c {
            Color::Named(ansi::NamedColor::Foreground | ansi::NamedColor::Background) => None,
            Color::Named(n) => Some(serde_json::json!(*n as u8)),
            Color::Indexed(i) => Some(serde_json::json!(i)),
            Color::Spec(rgb) => Some(serde_json::json!([rgb.r, rgb.g, rgb.b])),
        }
    };
    CellInfo {
        c: if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            String::new()
        } else {
            cell.c.to_string()
        },
        fg: color_json(&cell.fg),
        bg: color_json(&cell.bg),
        bold: cell.flags.contains(Flags::BOLD),
        italic: cell.flags.contains(Flags::ITALIC),
        underline: cell.flags.contains(Flags::UNDERLINE),
        inverse: cell.flags.contains(Flags::INVERSE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_and_snapshot() {
        let mut emu = Emulator::new(4, 20, 100);
        emu.feed(b"hello\r\nworld\r\n");
        let snap = emu.snapshot(0, false);
        assert_eq!(snap.lines[0], "hello");
        assert_eq!(snap.lines[1], "world");
        assert_eq!(snap.rows, 4);
        assert!(snap.seq > 0);
        assert!(!snap.alt_screen);
    }

    #[test]
    fn scrollback_returns_history() {
        let mut emu = Emulator::new(4, 20, 100);
        for i in 0..20 {
            emu.feed(format!("line-{i}\r\n").as_bytes());
        }
        let (lines, total) = emu.scrollback_lines(10, 0);
        assert_eq!(lines.len(), 10);
        assert!(total >= 16, "expected >=16 scrollback lines, got {total}");
        let last_nonempty = lines.iter().rev().find(|l| !l.is_empty()).unwrap();
        assert_eq!(last_nonempty, "line-19");
        // Deep offset reaches the oldest lines without panicking.
        let (old, _) = emu.scrollback_lines(3, total + 4 - 3);
        assert_eq!(old[0], "line-0");
    }

    #[test]
    fn snapshot_scrolled_back() {
        let mut emu = Emulator::new(4, 20, 100);
        for i in 0..20 {
            emu.feed(format!("line-{i}\r\n").as_bytes());
        }
        let snap = emu.snapshot(5, false);
        // Scrolled 5 back from the live view.
        assert!(snap.lines[0].starts_with("line-"), "got {:?}", snap.lines);
        let live = emu.snapshot(0, false);
        assert_ne!(snap.lines[0], live.lines[0]);
    }

    #[test]
    fn bottom_rows_returns_tail() {
        let mut emu = Emulator::new(6, 20, 0);
        emu.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf");
        let tail = emu.bottom_rows(2);
        assert_eq!(tail, vec!["e".to_string(), "f".to_string()]);
    }

    #[test]
    fn alt_screen_detected() {
        let mut emu = Emulator::new(4, 20, 0);
        emu.feed(b"\x1b[?1049h");
        assert!(emu.snapshot(0, false).alt_screen);
        emu.feed(b"\x1b[?1049l");
        assert!(!emu.snapshot(0, false).alt_screen);
    }

    #[test]
    fn app_cursor_mode_tracked() {
        let mut emu = Emulator::new(4, 20, 0);
        assert!(!emu.application_cursor());
        emu.feed(b"\x1b[?1h");
        assert!(emu.application_cursor());
    }
}
