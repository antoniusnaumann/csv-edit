use std::io::{self, IsTerminal, Stdout, Write};

use crossterm::cursor::{Hide, MoveTo, SetCursorStyle, Show};
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::style::{
    Attribute, Attributes, Color, Colored, Print, SetAttribute, SetAttributes, SetForegroundColor,
};
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode, size,
};
use crossterm::{execute, queue};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{App, Editor, Mode, Position, table::Table};

const BASE_COLUMN_WIDTH: usize = 32;
const COLUMN_CHROME: usize = 3;

#[derive(Default)]
struct Viewport {
    row: usize,
    col: usize,
}

#[derive(Default)]
struct Preview {
    key: Option<(usize, usize, usize, usize)>,
    lines: Vec<String>,
    offset: usize,
    height: usize,
}

impl Preview {
    fn prepare(
        &mut self,
        version: usize,
        pos: Position,
        width: usize,
        value: &str,
        editor: Option<&Editor>,
        body_height: usize,
    ) -> Option<(usize, usize)> {
        let key = (version, pos.row, pos.col, width);
        let mut caret = None;
        if let Some(editor) = editor {
            if self.key.is_some() {
                self.offset = 0;
            }
            self.key = None;
            (self.lines, caret) = wrap_cell(&editor.text, width, Some(editor.cursor));
        } else if self.key != Some(key) {
            self.key = Some(key);
            (self.lines, _) = wrap_cell(value, width, None);
            self.offset = 0;
        }
        self.height = body_height.min(self.lines.len());
        self.offset = self.offset.min(self.lines.len() - self.height);
        if let Some((line, col)) = caret {
            self.offset = self
                .offset
                .clamp((line + 1).saturating_sub(self.height), line);
            return Some((line - self.offset, col));
        }
        None
    }

    fn scroll_hint(&self) -> Option<String> {
        (self.height > 0 && self.lines.len() > self.height).then(|| {
            format!(
                "Lines {}–{} of {}  ·  PgUp/PgDn scroll cell",
                self.offset + 1,
                self.offset + self.height,
                self.lines.len(),
            )
        })
    }
}

struct Column {
    index: usize,
    width: usize,
    natural: usize,
    separator: char,
}

pub struct Screen {
    out: Stdout,
    viewport: Viewport,
    widths_version: Option<usize>,
    natural_widths: Vec<usize>,
    has_header: bool,
    preview: Preview,
}

impl Screen {
    pub fn enter() -> io::Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::other("a terminal is required"));
        }
        enable_raw_mode()?;
        let mut screen = Self {
            out: io::stdout(),
            viewport: Viewport::default(),
            widths_version: None,
            natural_widths: Vec::new(),
            has_header: false,
            preview: Preview::default(),
        };
        execute!(
            screen.out,
            EnterAlternateScreen,
            EnableBracketedPaste,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
            Hide,
        )?;
        Ok(screen)
    }

    pub fn draw(&mut self, app: &App) -> io::Result<()> {
        let (width, height) = size()?;
        let width = usize::from(width.saturating_sub(1));
        queue!(self.out, Hide, Clear(ClearType::All), MoveTo(0, 0))?;
        if width < 12 || height < 4 {
            self.preview.height = 0;
            queue!(self.out, Print(clip("Terminal too small", width)))?;
            return self.out.flush();
        }

        let table = &app.current.table;
        let row_axis = &app.visibility.rows;
        let col_axis = &app.visibility.columns;
        let visible_rows = row_axis.visible();
        let visible_cols = col_axis.visible();
        let filename = app
            .file
            .path
            .file_name()
            .unwrap_or(app.file.path.as_os_str());
        let filename = readable(&filename.to_string_lossy());

        let footer_y = height - 1;
        let mut cursor = self.draw_grid(app, width, footer_y)?;
        let hidden_hint = match (visible_rows.is_empty(), visible_cols.is_empty()) {
            (true, true) if table.height() > 0 => {
                Some("All rows and columns hidden  ·  Ctrl+Shift+h h unhide all")
            }
            (true, false) => Some("All rows hidden  ·  Ctrl+Shift+h h unhide all"),
            (false, true) => Some("All columns hidden  ·  Ctrl+Shift+h h unhide all"),
            _ => None,
        };

        let (hint, prompt) = match &app.mode {
            Mode::Insert(_) => (
                "Enter/Esc commit  ·  Ctrl+C cancel  ·  Alt+Enter newline",
                None,
            ),
            Mode::Command(command) => (
                ":x / :wa save and exit  ·  :q quit  ·  :q! discard",
                Some((":", command.as_str())),
            ),
            Mode::Jump { target, input } => (
                "Enter jump  ·  Esc cancel",
                Some((target.prompt(), input.as_str())),
            ),
            Mode::Prefix('g') => ("gg A1  ·  gc column  ·  gr row", None),
            Mode::Prefix('d') => ("d  ·  r delete row  ·  c delete column", None),
            Mode::Prefix('a') => ("a  ·  r add row after  ·  c add column after", None),
            Mode::Prefix('A') => ("A  ·  r add row before  ·  c add column before", None),
            Mode::Visibility { unhide: true } => (
                "Unhide  ·  r next hidden row  ·  c next hidden column  ·  h all",
                None,
            ),
            Mode::Visibility { unhide: false } => (
                "Hide  ·  r row  ·  c column  ·  h empty  ·  R/C/H unhide",
                None,
            ),
            _ => (
                hidden_hint.unwrap_or("hjkl move · g goto · i edit · Ctrl+h hide · : commands"),
                None,
            ),
        };
        let left_width = match prompt {
            Some((label, text)) => (label.len() + readable(text).width() + 1).clamp(6, width / 2),
            None => filename.width().min(width / 2),
        };
        let hint_width = width - left_width - 2;
        let scroll_hint = if matches!(app.mode, Mode::Normal) {
            self.preview.scroll_hint()
        } else {
            None
        };
        let hint = clip(
            &readable(
                app.message
                    .as_deref()
                    .or(scroll_hint.as_deref())
                    .unwrap_or(hint),
            ),
            hint_width,
        );
        let hint_x = width - hint.width();
        queue!(
            self.out,
            MoveTo(hint_x as u16, footer_y),
            SetAttribute(Attribute::Dim),
            Print(hint),
            SetAttribute(Attribute::Reset),
        )?;
        if let Some((prompt, text)) = prompt {
            let x = self.input_line(footer_y, prompt, text, text.len(), hint_x - 2)?;
            cursor = Some((x, footer_y));
        } else {
            queue!(
                self.out,
                MoveTo(0, footer_y),
                Print(clip(&filename, hint_x - 2))
            )?;
        }
        let shape = if matches!(app.mode, Mode::Insert(_)) {
            SetCursorStyle::SteadyBar
        } else {
            SetCursorStyle::DefaultUserShape
        };
        queue!(self.out, shape)?;
        if let Some((x, y)) = cursor {
            queue!(self.out, MoveTo(x, y), Show)?;
        }
        self.out.flush()
    }

    pub fn scroll_cell(&mut self, event: &Event) -> bool {
        let Event::Key(key) = event else { return false };
        let preview = &mut self.preview;
        if key.kind == KeyEventKind::Release
            || preview.height == 0
            || preview.height >= preview.lines.len()
        {
            return false;
        }
        let step = preview.height.saturating_sub(1).max(1);
        match key.code {
            KeyCode::PageUp => preview.offset = preview.offset.saturating_sub(step),
            KeyCode::PageDown => {
                preview.offset = (preview.offset + step).min(preview.lines.len() - preview.height);
            }
            _ => return false,
        }
        true
    }

    fn draw_grid(
        &mut self,
        app: &App,
        width: usize,
        footer_y: u16,
    ) -> io::Result<Option<(u16, u16)>> {
        let table = &app.current.table;
        let editor = match &app.mode {
            Mode::Insert(editor) => Some(editor),
            _ => None,
        };
        let empty = table.height() == 0;
        if empty && editor.is_none() {
            self.preview = Preview::default();
            self.viewport = Viewport::default();
            queue!(
                self.out,
                MoveTo(2, 2),
                Print(clip(
                    "Empty table  ·  i to edit or ar to add a row",
                    width - 2
                ))
            )?;
            return Ok(None);
        }

        if self.widths_version != Some(app.current.id) {
            self.natural_widths = natural_widths(table);
            self.has_header = table.has_header();
            self.widths_version = Some(app.current.id);
        }

        let pos = app.current.pos;
        let row_axis = &app.visibility.rows;
        let col_axis = &app.visibility.columns;
        let (rows, visible_columns, committed_widths): (&[usize], &[usize], &[usize]) = if empty {
            (&[0], &[0], &[12])
        } else {
            (row_axis.visible(), col_axis.visible(), &self.natural_widths)
        };
        let draft_width = editor.map(|editor| cell_width(&editor.text).max(8));
        let gutter = (table.height().max(1).ilog10() as usize + 3).min(width - 6);
        let end_gap = col_axis.gap_at_end(table.width());
        let grid_width = width - gutter - usize::from(end_gap);
        let slot = col_axis.selected(pos.col);
        let (start, end) = column_window(
            committed_widths,
            visible_columns,
            self.viewport.col,
            slot,
            grid_width,
        );
        self.viewport.col = start;

        let mut columns: Vec<_> = (start..end)
            .map(|slot| {
                let index = visible_columns[slot];
                let committed = committed_widths[index];
                let natural = if index == pos.col {
                    committed.max(draft_width.unwrap_or(0))
                } else {
                    committed
                };
                Column {
                    index,
                    width: base_width(committed, grid_width),
                    natural,
                    separator: if !empty && col_axis.gap_before(slot) {
                        '…'
                    } else {
                        '│'
                    },
                }
            })
            .collect();
        grow_columns(&mut columns, grid_width);
        let trailing_gap = end == visible_columns.len() && end_gap;

        let pinned = self.has_header && rows.first() == Some(&0);
        let pinned_count = usize::from(pinned);
        let header_selected = pinned && pos.row == 0;
        let reserve_header = pinned && !header_selected && rows.len() > 1;
        let grid_start = if pinned && rows.len() > 1 && footer_y == 3 {
            1
        } else {
            2
        };
        let grid_height = usize::from(footer_y - grid_start);
        let reserved_lines = if reserve_header {
            1 + usize::from(grid_height >= 3)
        } else {
            0
        };
        let selected_column = columns.iter().position(|column| column.index == pos.col);
        let caret = if !rows.is_empty()
            && let Some(slot) = selected_column
        {
            self.preview
                .prepare(
                    app.current.id,
                    pos,
                    columns[slot].width,
                    table.cell(pos),
                    editor,
                    grid_height - reserved_lines,
                )
                .map(|(line, col)| {
                    let left: usize = columns[..slot]
                        .iter()
                        .map(|column| column.width + COLUMN_CHROME)
                        .sum();
                    (line, (gutter + left + 2 + col) as u16)
                })
        } else {
            self.preview = Preview::default();
            None
        };

        let preview_height = self.preview.height.max(1);
        let header_height = if header_selected {
            preview_height
        } else {
            pinned_count
        };
        let body = &rows[pinned_count..];
        let remaining_lines = grid_height - header_height;
        let header_gap = pinned && remaining_lines >= 2 && !body.is_empty();
        let body_height = remaining_lines - usize::from(header_gap);
        let body_row_height = if header_selected { 1 } else { preview_height };
        let rows_fit = if body_height < body_row_height {
            0
        } else {
            1 + (body_height - body_row_height) / 2
        };
        self.viewport.row = self.viewport.row.min(body.len().saturating_sub(rows_fit));
        if header_selected {
            self.viewport.row = 0;
        } else if rows_fit > 0 {
            let selected_slot = row_axis.selected(pos.row).saturating_sub(pinned_count);
            self.viewport.row = self
                .viewport
                .row
                .clamp((selected_slot + 1).saturating_sub(rows_fit), selected_slot);
        }

        let out = &mut self.out;
        queue!(out, MoveTo(gutter as u16, 0))?;
        draw_cells(out, &columns, trailing_gap, true, |column| {
            (column_name(column.index), Attribute::Dim.into())
        })?;
        let rule = separator_rule(&columns);
        if grid_start > 1 && !rule.is_empty() {
            draw_rule(out, gutter as u16, 1, &rule)?;
        }

        let visible = pinned.then_some((0, 0)).into_iter().chain(
            body.iter()
                .enumerate()
                .skip(self.viewport.row)
                .take(rows_fit)
                .map(|(slot, &row)| (slot + pinned_count, row)),
        );
        let mut y = grid_start;
        let mut cursor = None;
        for (drawn, (row_slot, row)) in visible.enumerate() {
            let more_above = pinned && drawn == 1 && self.viewport.row > 0;
            if more_above && header_gap {
                queue!(
                    out,
                    MoveTo((gutter - 1) as u16, y),
                    SetAttribute(Attribute::Dim),
                    Print('↑'),
                    SetAttribute(Attribute::Reset)
                )?;
            }
            if drawn > 0 && (!pinned || drawn > 1 || header_gap) {
                if !rule.is_empty() {
                    draw_rule(out, gutter as u16, y, &rule)?;
                }
                y += 1;
            }
            let line_count = if row == pos.row { preview_height } else { 1 };
            let has_gap = !empty
                && (row_axis.gap_before(row_slot)
                    || (row_slot + 1 == rows.len() && row_axis.gap_at_end(table.height())));
            if row == pos.row
                && let Some((line, x)) = caret
            {
                cursor = Some((x, y + line as u16));
            }
            for line in 0..line_count {
                queue!(out, MoveTo(0, y))?;
                if line == 0 {
                    let marker = if has_gap { '⋮' } else { ' ' };
                    let scroll = if more_above && !header_gap {
                        '↑'
                    } else {
                        ' '
                    };
                    queue!(
                        out,
                        SetAttribute(Attribute::Dim),
                        Print(format!(
                            "{scroll}{:>width$}{marker}",
                            row + 1,
                            width = gutter - 2
                        )),
                        SetAttribute(Attribute::Reset)
                    )?;
                } else {
                    queue!(out, MoveTo(gutter as u16, y))?;
                }
                draw_cells(out, &columns, trailing_gap, false, |column| {
                    let col = column.index;
                    let mut style = if pinned && row == 0 {
                        Attribute::Bold.into()
                    } else {
                        Attributes::default()
                    };
                    let value = if row == pos.row && col == pos.col {
                        if editor.is_none() {
                            style.set(Attribute::Reverse);
                        }
                        self.preview.lines[self.preview.offset + line].clone()
                    } else if line == 0 {
                        readable(table.cell(Position { row, col }))
                    } else {
                        String::new()
                    };
                    (value, style)
                })?;
                y += 1;
            }
        }
        Ok(cursor)
    }

    fn input_line(
        &mut self,
        y: u16,
        prompt: &str,
        text: &str,
        cursor: usize,
        width: usize,
    ) -> io::Result<u16> {
        let before = readable(&text[..cursor]);
        let after = readable(&text[cursor..]);
        let before = tail(&before, width - prompt.len() - 1);
        let available = width - prompt.len() - before.width();
        queue!(
            self.out,
            MoveTo(0, y),
            Print(prompt),
            Print(before),
            Print(clip(&after, available))
        )?;
        Ok((prompt.len() + before.width()) as u16)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            self.out,
            SetAttribute(Attribute::Reset),
            PopKeyboardEnhancementFlags,
            DisableBracketedPaste,
            SetCursorStyle::DefaultUserShape,
            Show,
            LeaveAlternateScreen,
        );
        let _ = disable_raw_mode();
    }
}

fn base_width(natural: usize, grid_width: usize) -> usize {
    natural
        .min(BASE_COLUMN_WIDTH)
        .min(grid_width - COLUMN_CHROME)
}

fn natural_widths(table: &Table) -> Vec<usize> {
    let mut widths: Vec<_> = (0..table.width())
        .map(|col| column_name(col).len().max(2))
        .collect();
    for row in 0..table.height() {
        for (col, value) in table.cells(row).enumerate() {
            widths[col] = widths[col].max(cell_width(value));
        }
    }
    widths
}

fn column_window(
    natural: &[usize],
    visible: &[usize],
    previous_start: usize,
    selected: usize,
    available: usize,
) -> (usize, usize) {
    if visible.is_empty() {
        return (0, 0);
    }
    let stride = |slot: usize| base_width(natural[visible[slot]], available) + COLUMN_CHROME;
    let mut start = selected;
    let mut spare = available - stride(selected);
    while start > previous_start && stride(start - 1) <= spare {
        start -= 1;
        spare -= stride(start);
    }
    let mut end = selected + 1;
    while end < visible.len() && stride(end) <= spare {
        spare -= stride(end);
        end += 1;
    }
    if end == visible.len() {
        while start > 0 && stride(start - 1) <= spare {
            start -= 1;
            spare -= stride(start);
        }
    }
    (start, end)
}

fn grow_columns(columns: &mut [Column], available: usize) {
    let used: usize = columns
        .iter()
        .map(|column| column.width + COLUMN_CHROME)
        .sum();
    let mut spare = available - used;
    let mut cropped = columns
        .iter()
        .filter(|column| column.width < column.natural)
        .count();
    while spare > 0 && cropped > 0 {
        let share = spare.div_ceil(cropped);
        cropped = 0;
        for column in columns.iter_mut() {
            let growth = (column.natural - column.width).min(share).min(spare);
            column.width += growth;
            spare -= growth;
            cropped += usize::from(column.width < column.natural);
        }
    }
}

fn separator_rule(columns: &[Column]) -> String {
    let mut rule = String::new();
    for (i, column) in columns.iter().enumerate() {
        rule.push(if i == 0 { '├' } else { '┼' });
        rule.extend(std::iter::repeat_n('─', column.width + COLUMN_CHROME - 1));
    }
    rule
}

fn draw_cells(
    out: &mut Stdout,
    columns: &[Column],
    trailing_gap: bool,
    right_aligned: bool,
    mut field: impl FnMut(&Column) -> (String, Attributes),
) -> io::Result<()> {
    for column in columns {
        dim_divider(out)?;
        queue!(out, Print(column.separator), SetAttribute(Attribute::Reset))?;
        let (value, style) = field(column);
        let value = clip(&value, column.width);
        let padding = " ".repeat(column.width - value.width() + 1);
        let field = if right_aligned {
            format!("{padding}{value} ")
        } else {
            format!(" {value}{padding}")
        };
        queue!(
            out,
            SetAttributes(style),
            Print(field),
            SetAttribute(Attribute::Reset)
        )?;
    }
    if trailing_gap {
        dim_divider(out)?;
        queue!(out, Print("…"), SetAttribute(Attribute::Reset))?;
    }
    Ok(())
}

fn draw_rule(out: &mut Stdout, x: u16, y: u16, rule: &str) -> io::Result<()> {
    dim_divider(out)?;
    queue!(
        out,
        MoveTo(x, y),
        Print(rule),
        SetAttribute(Attribute::Reset)
    )
}

fn dim_divider(out: &mut Stdout) -> io::Result<()> {
    if Colored::ansi_color_disabled_memoized() {
        queue!(out, SetAttribute(Attribute::Dim))
    } else {
        queue!(out, SetForegroundColor(Color::DarkGrey))
    }
}

fn cell_lines(value: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let value = rest.take()?;
        if let Some(index) = value.find(['\r', '\n']) {
            let (line, ending) = value.split_at(index);
            rest = Some(ending.strip_prefix("\r\n").unwrap_or(&ending[1..]));
            Some(line)
        } else {
            Some(value)
        }
    })
}

fn cell_width(value: &str) -> usize {
    cell_lines(value)
        .map(|line| readable(line).width())
        .max()
        .unwrap_or(0)
}

fn wrap_cell(
    value: &str,
    width: usize,
    cursor: Option<usize>,
) -> (Vec<String>, Option<(usize, usize)>) {
    let mut wrapped = Vec::new();
    let mut caret = None;
    let mut logical_start = 0;
    for line in cell_lines(value) {
        let mut start = 0;
        let mut used = 0;
        for (index, grapheme) in line.grapheme_indices(true) {
            let size = if grapheme.chars().any(char::is_control) {
                readable(grapheme).width()
            } else {
                grapheme.width()
            };
            if used > 0 && used + size > width {
                wrapped.push(readable(&line[start..index]));
                start = index;
                used = 0;
            }
            let byte = logical_start + index;
            if let Some(cursor) =
                cursor.filter(|&cursor| (byte..byte + grapheme.len()).contains(&cursor))
            {
                let before = readable(&grapheme[..cursor - byte]).width();
                caret = Some((wrapped.len(), (used + before).min(width)));
            }
            used += size;
        }
        let end = logical_start + line.len();
        let remaining = &value[end..];
        let break_len = if remaining.starts_with("\r\n") {
            2
        } else {
            usize::from(!remaining.is_empty())
        };
        if let Some(cursor) = cursor
            && cursor >= end
            && cursor - end < break_len.max(1)
        {
            caret = Some((wrapped.len(), used.min(width)));
        }
        wrapped.push(readable(&line[start..]));
        logical_start = end + break_len;
    }
    (wrapped, caret)
}

fn column_name(mut col: usize) -> String {
    let mut name = Vec::new();
    loop {
        name.push(char::from(b'A' + (col % 26) as u8));
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    name.into_iter().rev().collect()
}

fn readable(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' => '↵',
            '\r' => '␍',
            '\t' => '⇥',
            ch if ch.is_control() => '�',
            ch => ch,
        })
        .collect()
}

fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut used = 0;
    let mut clipped = String::new();
    for grapheme in text.graphemes(true) {
        used += grapheme.width();
        if used >= width {
            break;
        }
        clipped.push_str(grapheme);
    }
    clipped.push('…');
    clipped
}

fn tail(text: &str, width: usize) -> &str {
    let mut used = 0;
    let mut start = text.len();
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        used += grapheme.width();
        if used > width {
            break;
        }
        start = index;
    }
    &text[start..]
}
