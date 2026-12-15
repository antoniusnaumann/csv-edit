mod table;
mod view;
mod visibility;

use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use table::{Position, Result, Table, TableFile};
use unicode_segmentation::UnicodeSegmentation;
use visibility::Visibility;

const HELP: &str = "Usage: csv [--delimiter comma|tab|semicolon] FILE

Move        h/j/k/l or arrows
Jump        H/J/K/L or Shift+arrows
            gg goes to A1
            gc LABEL or gc NUMBER, then Enter (column)
            gr NUMBER, then Enter (1-based row)
            R jumps right to the next non-blank cell · C jumps down
            Page Up/Down scrolls an expanded cell if it exceeds the screen
Header      The first row is pinned if it has no numbers and a later row does
Delete      dr row · dc column
Add after   ar row · ac column
Add before  Ar row · Ac column
Edit        i edit · c clear and edit
            Enter/Esc commit · Alt+Enter add newline · Ctrl+C cancel
Hide        Ctrl+h c/r hides the selected column/row
            Ctrl+h h hides blank rows and columns in the visible table
            A detected header label alone does not keep a column visible
Unhide      Ctrl+Shift+h c/r unhides the next hidden column/row
            Ctrl+Shift+h h unhides all
            If Ctrl+Shift+h acts like Ctrl+h, use Ctrl+h C/R/H to unhide
History     z/u undo · Z/U redo
Clipboard   y copy · p paste over the selected cell (macOS clipboard)
Commands    :x or :wa save and exit · :q quit · :q! discard and quit

.tsv and .tab files default to tabs. Other files default to commas.";

#[derive(Default)]
enum Mode {
    #[default]
    Normal,
    Prefix(char),
    Visibility {
        unhide: bool,
    },
    Insert(Editor),
    Command(String),
    Jump {
        target: JumpTarget,
        input: String,
    },
}

#[derive(Clone, Copy)]
enum JumpTarget {
    Column,
    Row,
}

impl JumpTarget {
    fn name(self) -> &'static str {
        match self {
            Self::Column => "column",
            Self::Row => "row",
        }
    }

    fn prompt(self) -> &'static str {
        match self {
            Self::Column => "gc ",
            Self::Row => "gr ",
        }
    }

    fn accepts(self, ch: char) -> bool {
        ch.is_ascii_digit() || (matches!(self, Self::Column) && ch.is_ascii_alphabetic())
    }

    fn index(self, input: &str) -> Option<usize> {
        let number = if matches!(self, Self::Column)
            && input.bytes().all(|byte| byte.is_ascii_alphabetic())
        {
            input.bytes().try_fold(0usize, |total, byte| {
                let digit = usize::from(byte.to_ascii_uppercase() - b'A' + 1);
                total.checked_mul(26)?.checked_add(digit)
            })?
        } else {
            input.parse::<usize>().ok()?
        };
        number.checked_sub(1)
    }
}

struct Editor {
    text: String,
    cursor: usize,
}

impl Editor {
    fn new(text: String) -> Self {
        Self {
            cursor: text.len(),
            text,
        }
    }

    fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    fn left(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn right(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    fn key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left => self.cursor = self.left(),
            KeyCode::Right => self.cursor = self.right(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Backspace => {
                let left = self.left();
                self.text.drain(left..self.cursor);
                self.cursor = left;
            }
            KeyCode::Delete => {
                self.text.drain(self.cursor..self.right());
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => self.insert("\n"),
            KeyCode::Tab => self.insert("\t"),
            KeyCode::Char(ch)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                self.insert(ch.encode_utf8(&mut [0; 4]))
            }
            _ => {}
        }
    }
}

struct Version {
    table: Table,
    pos: Position,
    id: usize,
}

struct App {
    file: TableFile,
    current: Version,
    undo: Vec<Version>,
    redo: Vec<Version>,
    revision: usize,
    first_new_id: usize,
    visibility: Visibility,
    mode: Mode,
    message: Option<String>,
}

impl App {
    fn dirty(&self) -> bool {
        self.current.id != 0
    }

    fn refresh_visibility(&mut self) {
        self.visibility
            .refresh(&self.current.table, &mut self.current.pos);
    }

    fn change(&mut self, edit: impl FnOnce(&mut Table, &mut Position, usize) -> bool) {
        let mut table = self.current.table.clone();
        let mut pos = self.current.pos;
        if edit(&mut table, &mut pos, self.first_new_id + self.revision) {
            self.revision += 1;
            pos.row = pos.row.min(table.height().saturating_sub(1));
            pos.col = pos.col.min(table.width().saturating_sub(1));
            let previous = std::mem::replace(
                &mut self.current,
                Version {
                    table,
                    pos,
                    id: self.revision,
                },
            );
            self.undo.push(previous);
            self.redo.clear();
            self.refresh_visibility();
        }
    }

    fn set_cell(&mut self, value: &str) {
        self.change(|table, pos, id| table.set(*pos, value, id));
    }

    fn apply_prefix(&mut self, prefix: char, key: KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return false;
        }
        match (prefix, key.code) {
            ('g', KeyCode::Char('g')) => self.jump_first(),
            ('g', KeyCode::Char(ch @ ('c' | 'r'))) => {
                let target = if ch == 'c' {
                    JumpTarget::Column
                } else {
                    JumpTarget::Row
                };
                self.mode = Mode::Jump {
                    target,
                    input: String::new(),
                };
            }
            ('d', KeyCode::Char('r')) if !self.visibility.rows.visible().is_empty() => {
                self.change(|table, pos, _| {
                    table.delete_row(pos.row);
                    true
                });
            }
            ('d', KeyCode::Char('c')) if !self.visibility.columns.visible().is_empty() => {
                self.change(|table, pos, _| {
                    table.delete_column(pos.col);
                    true
                });
            }
            ('a' | 'A', KeyCode::Char('r')) => {
                self.change(|table, pos, id| {
                    pos.row = (pos.row + usize::from(prefix == 'a')).min(table.height());
                    table.add_row(pos.row, id);
                    true
                });
            }
            ('a' | 'A', KeyCode::Char('c')) => {
                self.change(|table, pos, id| {
                    pos.col = (pos.col + usize::from(prefix == 'a')).min(table.width());
                    table.add_column(pos.col, id);
                    true
                });
            }
            ('d', KeyCode::Char('r' | 'c')) => {}
            _ => return false,
        }
        true
    }

    fn event(&mut self, event: Event) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.message = None;
                return self.key(key);
            }
            Event::Paste(text) => match &mut self.mode {
                Mode::Insert(editor) => {
                    let text = text.replace("\r\n", "\n").replace('\r', "\n");
                    editor.insert(&text);
                }
                Mode::Jump { target, input }
                    if text.trim().chars().all(|ch| target.accepts(ch)) =>
                {
                    input.push_str(text.trim());
                }
                _ => {}
            },
            _ => {}
        }
        false
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        let cancel =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        match std::mem::take(&mut self.mode) {
            Mode::Insert(mut editor) => {
                if !cancel {
                    match key.code {
                        KeyCode::Esc => self.set_cell(&editor.text),
                        KeyCode::Enter if !key.modifiers.contains(KeyModifiers::ALT) => {
                            self.set_cell(&editor.text);
                        }
                        _ => {
                            editor.key(key);
                            self.mode = Mode::Insert(editor);
                        }
                    }
                }
            }
            Mode::Command(mut command) => {
                if !cancel {
                    match key.code {
                        KeyCode::Esc => {}
                        KeyCode::Enter => return self.command(command.trim()),
                        KeyCode::Backspace if command.is_empty() => {}
                        _ => {
                            match key.code {
                                KeyCode::Backspace => {
                                    command.pop();
                                }
                                KeyCode::Char(ch)
                                    if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                                {
                                    command.push(ch);
                                }
                                _ => {}
                            }
                            self.mode = Mode::Command(command);
                        }
                    }
                }
            }
            Mode::Jump { target, mut input } if !cancel => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => self.jump(target, &input),
                _ => {
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
                    {
                        match key.code {
                            KeyCode::Char(ch) if target.accepts(ch) => input.push(ch),
                            KeyCode::Backspace => {
                                input.pop();
                            }
                            _ => {}
                        }
                    }
                    self.mode = Mode::Jump { target, input };
                }
            },
            Mode::Prefix(prefix) if !cancel => {
                if !self.apply_prefix(prefix, key) {
                    self.normal(key);
                }
            }
            Mode::Visibility { unhide } if !cancel => {
                if !self.change_visibility(unhide, key) {
                    self.normal(key);
                }
            }
            Mode::Normal if !cancel => self.normal(key),
            _ => {}
        }
        false
    }

    fn jump_first(&mut self) {
        let table = &self.current.table;
        if let Some(id) = table.row_ids().next() {
            self.visibility.rows.reveal(id);
        }
        if let Some(id) = table.column_ids().next() {
            self.visibility.columns.reveal(id);
        }
        self.current.pos = Position::default();
        self.refresh_visibility();
    }

    fn jump(&mut self, target: JumpTarget, input: &str) {
        let table = &self.current.table;
        let pos = &mut self.current.pos;
        let (axis, coordinate, total) = match target {
            JumpTarget::Column => (&mut self.visibility.columns, &mut pos.col, table.width()),
            JumpTarget::Row => (&mut self.visibility.rows, &mut pos.row, table.height()),
        };
        let Some(index) = target.index(input).filter(|&index| index < total) else {
            let dimension = target.name();
            self.message = Some(if total == 0 {
                format!("This table has no {dimension}s")
            } else if matches!(target, JumpTarget::Column) {
                format!("Enter a column label or number from 1 to {total}")
            } else {
                format!("Enter a row number from 1 to {total}")
            });
            return;
        };
        let id = match target {
            JumpTarget::Column => table.column_ids().nth(index),
            JumpTarget::Row => table.row_ids().nth(index),
        };
        *coordinate = index;
        if let Some(id) = id
            && axis.reveal(id)
        {
            self.refresh_visibility();
        }
    }

    fn change_visibility(&mut self, unhide: bool, key: KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return false;
        }
        let KeyCode::Char(ch @ ('r' | 'c' | 'h' | 'R' | 'C' | 'H')) = key.code else {
            return false;
        };
        let table = &self.current.table;
        let pos = self.current.pos;
        let unhide = unhide || ch.is_ascii_uppercase();
        match ch.to_ascii_lowercase() {
            'h' if unhide => self.visibility.unhide_all(),
            'h' => self.visibility.hide_empty(table),
            axis => {
                let (changed, dimension) = if axis == 'r' {
                    (
                        self.visibility
                            .rows
                            .change(pos.row, table.row_ids(), unhide),
                        "row",
                    )
                } else {
                    (
                        self.visibility
                            .columns
                            .change(pos.col, table.column_ids(), unhide),
                        "column",
                    )
                };
                if !changed {
                    self.message = Some(if unhide {
                        format!("No hidden {dimension} after the selection")
                    } else {
                        format!("No visible {dimension}")
                    });
                }
            }
        }
        self.refresh_visibility();
        true
    }

    fn move_selection(&mut self, key: KeyEvent) -> bool {
        let pos = &mut self.current.pos;
        let (axis, coordinate, forward) = match key.code {
            KeyCode::Left | KeyCode::Char('h' | 'H') => {
                (&self.visibility.columns, &mut pos.col, false)
            }
            KeyCode::Right | KeyCode::Char('l' | 'L') => {
                (&self.visibility.columns, &mut pos.col, true)
            }
            KeyCode::Up | KeyCode::Char('k' | 'K') => (&self.visibility.rows, &mut pos.row, false),
            KeyCode::Down | KeyCode::Char('j' | 'J') => (&self.visibility.rows, &mut pos.row, true),
            _ => return false,
        };
        let jump = key.modifiers.contains(KeyModifiers::SHIFT)
            || matches!(key.code, KeyCode::Char('H' | 'J' | 'K' | 'L'));
        let current = axis.selected(*coordinate);
        let last = axis.visible().len().saturating_sub(1);
        let next = match (forward, jump) {
            (false, true) => 0,
            (true, true) => last,
            (false, false) => current.saturating_sub(1),
            (true, false) => (current + 1).min(last),
        };
        if let Some(index) = axis.visible().get(next) {
            *coordinate = *index;
        }
        true
    }

    fn jump_nonblank(&mut self, right: bool) {
        let rows = self.visibility.rows.visible();
        let columns = self.visibility.columns.visible();
        if rows.is_empty() || columns.is_empty() {
            return;
        }

        let pos = self.current.pos;
        let (axis, coordinate) = if right {
            (columns, pos.col)
        } else {
            (rows, pos.row)
        };
        let start = axis.partition_point(|&index| index <= coordinate);
        let table = &self.current.table;
        if let Some(next) = axis[start..]
            .iter()
            .copied()
            .map(|index| {
                if right {
                    Position { col: index, ..pos }
                } else {
                    Position { row: index, ..pos }
                }
            })
            .find(|&next| !table.cell(next).trim().is_empty())
        {
            self.current.pos = next;
        }
    }

    fn normal(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('h' | 'H'))
        {
            self.mode = Mode::Visibility {
                unhide: key.code == KeyCode::Char('H')
                    || key.modifiers.contains(KeyModifiers::SHIFT),
            };
            return;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            || self.move_selection(key)
        {
            return;
        }
        let pos = self.current.pos;
        let has_cell = self.current.table.height() == 0
            || (!self.visibility.rows.visible().is_empty()
                && !self.visibility.columns.visible().is_empty());
        match key.code {
            KeyCode::Char('i' | 'c' | 'y' | 'p') if !has_cell => {
                self.message = Some("Unhide a row and column to select a cell".into());
            }
            KeyCode::Char(ch @ ('r' | 'R' | 'c' | 'C'))
                if ch.is_ascii_uppercase() || key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.jump_nonblank(ch.eq_ignore_ascii_case(&'r'));
            }
            KeyCode::Char(prefix @ ('d' | 'a' | 'A' | 'g')) => self.mode = Mode::Prefix(prefix),
            KeyCode::Char('i') => {
                self.mode = Mode::Insert(Editor::new(self.current.table.cell(pos).to_owned()));
            }
            KeyCode::Char('c') => self.mode = Mode::Insert(Editor::new(String::new())),
            KeyCode::Char(':') => self.mode = Mode::Command(String::new()),
            KeyCode::Char('z' | 'u') => {
                if let Some(previous) = self.undo.pop() {
                    self.redo
                        .push(std::mem::replace(&mut self.current, previous));
                    self.refresh_visibility();
                } else {
                    self.message = Some("Nothing to undo".into());
                }
            }
            KeyCode::Char('Z' | 'U') => {
                if let Some(next) = self.redo.pop() {
                    self.undo.push(std::mem::replace(&mut self.current, next));
                    self.refresh_visibility();
                } else {
                    self.message = Some("Nothing to redo".into());
                }
            }
            KeyCode::Char('y') => {
                self.message = Some(match copy(self.current.table.cell(pos)) {
                    Ok(()) => "Copied cell".into(),
                    Err(error) => format!("Copy failed: {error}"),
                });
            }
            KeyCode::Char('p') => match paste() {
                Ok(value) => self.set_cell(&value),
                Err(error) => self.message = Some(format!("Paste failed: {error}")),
            },
            _ => {}
        }
    }

    fn command(&mut self, command: &str) -> bool {
        match command {
            "x" | "wa" => {
                if self.dirty()
                    && let Err(error) = self.file.save(&self.current.table)
                {
                    self.message = Some(format!("Save failed: {error}"));
                    return false;
                }
                return true;
            }
            "q!" => return true,
            "q" if !self.dirty() => return true,
            "q" => self.message = Some("Unsaved changes. :x saves · :q! discards".into()),
            "" => {}
            _ => self.message = Some(format!("Unknown command: :{command}")),
        }
        false
    }
}

fn copy(value: &str) -> Result<()> {
    let mut child = Command::new("/usr/bin/pbcopy")
        .env("LC_CTYPE", "UTF-8")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let write = child.stdin.take().unwrap().write_all(value.as_bytes());
    let output = child.wait_with_output()?;
    write?;
    if !output.status.success() {
        return Err(format!("pbcopy exited with {}", output.status).into());
    }
    Ok(())
}

fn paste() -> Result<String> {
    let output = Command::new("/usr/bin/pbpaste")
        .env("LC_CTYPE", "UTF-8")
        .output()?;
    if !output.status.success() {
        return Err(format!("pbpaste exited with {}", output.status).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut file = None;
    let mut delimiter = None;
    let mut options = true;
    while let Some(arg) = args.next() {
        match arg.to_str().filter(|_| options) {
            Some("-h" | "--help") => {
                println!("{HELP}");
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("csv {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--") => options = false,
            Some("--delimiter") => {
                delimiter = Some(match args.next().as_deref().and_then(OsStr::to_str) {
                    Some("comma" | ",") => b',',
                    Some("tab" | "\t") => b'\t',
                    Some("semicolon" | ";") => b';',
                    _ => return Err("--delimiter expects comma, tab, or semicolon".into()),
                });
            }
            Some(arg) if arg.starts_with('-') => {
                return Err(format!("unknown option {arg}; see csv --help").into());
            }
            _ if file.is_none() => file = Some(arg),
            _ => return Err("expected one file; see csv --help".into()),
        }
    }
    let file = file.ok_or("usage: csv [--delimiter comma|tab|semicolon] FILE")?;
    let path = Path::new(&file);
    let (file, table) =
        TableFile::open(path, delimiter).map_err(|error| format!("{}: {error}", path.display()))?;
    let first_new_id = table.height().max(table.width());
    let mut app = App {
        file,
        current: Version {
            table,
            pos: Position::default(),
            id: 0,
        },
        undo: Vec::new(),
        redo: Vec::new(),
        revision: 0,
        first_new_id,
        visibility: Visibility::default(),
        mode: Mode::Normal,
        message: None,
    };
    app.refresh_visibility();
    let mut screen = view::Screen::enter()?;
    loop {
        screen.draw(&app)?;
        let event = event::read()?;
        if matches!(app.mode, Mode::Normal) && screen.scroll_cell(&event) {
            app.message = None;
        } else if app.event(event) {
            return Ok(());
        }
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        let _ = writeln!(io::stderr(), "csv: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
