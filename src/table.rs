use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Default)]
pub struct Position {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone)]
struct Row {
    id: usize,
    cells: Arc<Vec<Arc<str>>>,
}

#[derive(Clone, Default)]
pub struct Table {
    rows: Vec<Row>,
    columns: Vec<usize>,
}

impl Table {
    pub fn width(&self) -> usize {
        self.columns.len()
    }

    pub fn height(&self) -> usize {
        self.rows.len()
    }

    pub fn row_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter().map(|row| row.id)
    }

    pub fn column_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.columns.iter().copied()
    }

    pub fn cells(&self, row: usize) -> impl Iterator<Item = &str> {
        self.rows[row].cells.iter().map(AsRef::as_ref)
    }

    pub fn has_header(&self) -> bool {
        let Some((first, rest)) = self.rows.split_first() else {
            return false;
        };
        let contains_number = |row: &Row| {
            row.cells
                .iter()
                .any(|value| value.chars().any(char::is_numeric))
        };
        !contains_number(first) && rest.iter().any(contains_number)
    }

    pub fn cell(&self, pos: Position) -> &str {
        self.rows
            .get(pos.row)
            .and_then(|row| row.cells.get(pos.col))
            .map_or("", AsRef::as_ref)
    }

    pub fn set(&mut self, pos: Position, value: &str, id: usize) -> bool {
        if self.cell(pos) == value {
            return false;
        }
        if self.rows.is_empty() {
            self.add_row(0, id);
        }
        let row = Arc::make_mut(&mut self.rows[pos.row].cells);
        if row.len() <= pos.col {
            row.resize_with(pos.col + 1, blank);
        }
        row[pos.col] = value.into();
        true
    }

    pub fn add_row(&mut self, index: usize, id: usize) {
        if self.columns.is_empty() {
            self.columns.push(id);
        }
        let cells = Arc::new(vec![blank(); self.width()]);
        self.rows.insert(index, Row { id, cells });
    }

    pub fn add_column(&mut self, index: usize, id: usize) {
        if self.rows.is_empty() {
            self.add_row(0, id);
            return;
        }
        for row in &mut self.rows {
            if index <= row.cells.len() {
                Arc::make_mut(&mut row.cells).insert(index, blank());
            }
        }
        self.columns.insert(index, id);
    }

    pub fn delete_row(&mut self, index: usize) {
        self.rows.remove(index);
        let width = self
            .rows
            .iter()
            .map(|row| row.cells.len())
            .max()
            .unwrap_or(0);
        self.columns.truncate(width);
    }

    pub fn delete_column(&mut self, index: usize) {
        if self.width() == 1 {
            *self = Self::default();
            return;
        }
        for row in &mut self.rows {
            if index < row.cells.len() {
                let cells = Arc::make_mut(&mut row.cells);
                cells.remove(index);
                if cells.is_empty() {
                    cells.push(blank());
                }
            }
        }
        self.columns.remove(index);
    }
}

fn blank() -> Arc<str> {
    Arc::from("")
}

pub struct TableFile {
    pub path: PathBuf,
    delimiter: u8,
    bom: bool,
    terminator: csv::Terminator,
}

impl TableFile {
    pub fn open(path: &Path, delimiter: Option<u8>) -> Result<(Self, Table)> {
        let delimiter =
            delimiter.unwrap_or_else(|| match path.extension().and_then(|ext| ext.to_str()) {
                Some(ext) if ext.eq_ignore_ascii_case("tsv") || ext.eq_ignore_ascii_case("tab") => {
                    b'\t'
                }
                _ => b',',
            });
        let path = path.canonicalize()?;
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .has_headers(false)
            .flexible(true)
            .from_reader(BufReader::new(File::open(&path)?));
        let mut table = Table::default();
        for row in reader.records() {
            let row = row?;
            table.columns.extend(table.width()..row.len());
            table.rows.push(Row {
                id: table.height(),
                cells: Arc::new(row.iter().map(Arc::from).collect()),
            });
        }
        let (bom, terminator) = file_style(&path, delimiter)?;
        Ok((
            Self {
                path,
                delimiter,
                bom,
                terminator,
            },
            table,
        ))
    }

    pub fn save(&self, table: &Table) -> Result<()> {
        let permissions = fs::metadata(&self.path)?.permissions();
        let mut temp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        {
            let mut output = BufWriter::new(temp.as_file_mut());
            if self.bom {
                output.write_all(&[0xEF, 0xBB, 0xBF])?;
            }
            let mut writer = csv::WriterBuilder::new()
                .delimiter(self.delimiter)
                .terminator(self.terminator)
                .flexible(true)
                .from_writer(output);
            for row in &table.rows {
                writer.write_record(row.cells.iter().map(AsRef::<str>::as_ref))?;
            }
            writer.flush()?;
        }
        temp.as_file().set_permissions(permissions)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path)?;
        Ok(())
    }
}

fn file_style(path: &Path, delimiter: u8) -> Result<(bool, csv::Terminator)> {
    use std::io::{BufRead, Read};

    let mut reader = BufReader::new(File::open(path)?);
    let bom = reader.fill_buf()?.starts_with(&[0xEF, 0xBB, 0xBF]);
    if bom {
        reader.consume(3);
    }
    let mut bytes = reader.bytes();
    let mut quoted = false;
    let mut field_start = true;
    while let Some(byte) = bytes.next() {
        let byte = byte?;
        match byte {
            b'"' if quoted || field_start => {
                quoted = !quoted;
                field_start = quoted;
            }
            b'\n' if !quoted => break,
            b'\r' if !quoted => {
                let terminator = if bytes.next().transpose()? == Some(b'\n') {
                    csv::Terminator::CRLF
                } else {
                    csv::Terminator::Any(b'\r')
                };
                return Ok((bom, terminator));
            }
            _ => field_start = !quoted && byte == delimiter,
        }
    }
    Ok((bom, csv::Terminator::Any(b'\n')))
}
