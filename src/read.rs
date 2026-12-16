//! Reading a spreadsheet's rows on a blocking thread, keyed by the heading row.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Seek};
use std::rc::Rc;

use calamine::{Data, Reader, Xlsx, open_workbook_from_rs};
use tokio::sync::mpsc;

use crate::cell::serial_text;
use crate::error::ExcelError;
use crate::format::{Format, sniff};
use crate::source::Input;
use crate::write::column_letter;

/// One row of an imported sheet.
///
/// Its cells are keyed by the heading row's headings in snake_case (`Order Number` becomes
/// `order_number`), or as the file writes them with
/// [`Import::keep_headings`](crate::Import::keep_headings), or by lowercase column letter (`a`,
/// `b`, ...) for a file without headings. Cells are trimmed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    number: u64,
    values: Vec<(String, String)>,
}

impl Row {
    /// A row with the given number and cells, such as for testing a validation function.
    #[must_use]
    pub fn new<K: Into<String>, V: Into<String>>(number: u64, values: impl IntoIterator<Item = (K, V)>) -> Self {
        Self {
            number,
            values: values
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }
    }

    /// The row's number in the sheet, as a spreadsheet shows it, counting the heading row and any
    /// rows above it.
    #[must_use]
    pub const fn number(&self) -> u64 {
        self.number
    }

    /// The cell under `heading`, written as the row keys it or in snake_case, or `None` when the
    /// row has no such column.
    #[must_use]
    pub fn find(&self, heading: &str) -> Option<&str> {
        let exact = self.values.iter().find(|(key, _)| key == heading);
        let found = exact.or_else(|| {
            let wanted = normalize(heading);
            self.values.iter().find(|(key, _)| normalize(key) == wanted)
        });

        found.map(|(_, value)| value.as_str())
    }

    /// The cell under `heading`, or an empty string when the row has no such column.
    #[must_use]
    pub fn get(&self, heading: &str) -> &str {
        self.find(heading).unwrap_or("")
    }

    /// The row's headings and cells, in column order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values.iter().map(|(key, value)| (key.as_str(), value.as_str()))
    }

    /// The row's cells by heading.
    #[must_use]
    pub fn to_map(&self) -> BTreeMap<String, String> {
        self.values.iter().cloned().collect()
    }

    /// The row's headings and cells, in column order.
    #[must_use]
    pub fn into_values(self) -> Vec<(String, String)> {
        self.values
    }
}

/// A row of cells and its number in the sheet, as the blocking reader sends it.
#[derive(Debug)]
pub(crate) struct Line {
    pub(crate) number: u64,
    pub(crate) cells: Vec<String>,
}

/// How the blocking reader reads a file.
#[derive(Debug, Clone)]
pub(crate) struct ReadOptions {
    pub(crate) format: Option<Format>,
    pub(crate) sheet: Option<String>,
    pub(crate) raw_values: bool,
    pub(crate) delimiter: u8,
}

/// The heading row and how to key cells.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeadingOptions {
    /// The row that holds the headings, or `None` for a file without headings.
    pub(crate) row: Option<u64>,
    pub(crate) keep: bool,
}

/// Reads the input's lines on a blocking thread and returns the receiving end.
pub(crate) fn spawn_reader(input: Input, options: ReadOptions) -> mpsc::Receiver<Result<Line, ExcelError>> {
    let (sender, receiver) = mpsc::channel(64);

    drop(laravel::task::spawn_blocking(move || {
        let mut emit = |line: Line| sender.blocking_send(Ok(line)).is_ok();
        if let Err(error) = read_lines(input, &options, &mut emit) {
            let _ = sender.blocking_send(Err(error));
        }
    }));

    receiver
}

/// Turns the reader's lines into rows keyed by the heading row.
#[derive(Debug)]
pub(crate) struct Rows {
    lines: mpsc::Receiver<Result<Line, ExcelError>>,
    headings: HeadingOptions,
    keys: Option<Vec<String>>,
    done: bool,
}

impl Rows {
    pub(crate) fn new(lines: mpsc::Receiver<Result<Line, ExcelError>>, headings: HeadingOptions) -> Self {
        Self {
            lines,
            headings,
            keys: None,
            done: false,
        }
    }

    /// The next data row, skipping blank rows, or `None` at the end of the file.
    pub(crate) async fn next(&mut self) -> Option<Result<Row, ExcelError>> {
        while !self.done {
            let Some(line) = self.lines.recv().await else {
                self.done = true;
                return match (self.headings.row, &self.keys) {
                    (Some(row), None) => Some(Err(ExcelError::unreadable(format!(
                        "The file has no heading row: row {row} is missing."
                    )))),
                    _ => None,
                };
            };
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    self.done = true;
                    return Some(Err(error));
                }
            };
            if let Some(heading_row) = self.headings.row
                && self.keys.is_none()
            {
                if line.number >= heading_row && !blank(&line.cells) {
                    self.keys = Some(heading_keys(&line.cells, self.headings.keep));
                }
                continue;
            }
            if blank(&line.cells) {
                continue;
            }

            return Some(Ok(self.row(line)));
        }

        None
    }

    fn row(&self, line: Line) -> Row {
        let keys = self.keys.as_deref().unwrap_or_default();
        let width = keys.len().max(line.cells.len());
        let mut values = Vec::with_capacity(width);
        let mut cells = line.cells.into_iter();
        for index in 0..width {
            let key = keys
                .get(index)
                .cloned()
                .unwrap_or_else(|| column_letter(index).to_ascii_lowercase());
            let cell = cells.next().map(|cell| cell.trim().to_owned()).unwrap_or_default();
            values.push((key, cell));
        }

        Row {
            number: line.number,
            values,
        }
    }
}

/// The keys of the heading cells. A blank heading is keyed by its column letter, and a repeated
/// one gets a `_2`, `_3` suffix.
fn heading_keys(cells: &[String], keep: bool) -> Vec<String> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();

    cells
        .iter()
        .enumerate()
        .map(|(index, heading)| {
            let heading = heading.trim_start_matches('\u{FEFF}').trim();
            let mut key = if keep { heading.to_owned() } else { normalize(heading) };
            if key.is_empty() {
                key = column_letter(index).to_ascii_lowercase();
            }
            let count = seen.entry(key.clone()).or_default();
            *count += 1;
            if *count > 1 {
                key = format!("{key}_{count}");
            }
            key
        })
        .collect()
}

fn blank(cells: &[String]) -> bool {
    cells.iter().all(|cell| cell.trim().is_empty())
}

/// A heading in snake_case: `Order Number`, `orderNumber`, and `order-number` all become
/// `order_number`.
pub(crate) fn normalize(heading: &str) -> String {
    let characters: Vec<char> = heading.trim_start_matches('\u{FEFF}').trim().chars().collect();
    let mut key = String::with_capacity(heading.len());
    let mut pending = false;

    for (index, &character) in characters.iter().enumerate() {
        if !character.is_alphanumeric() {
            pending = true;
            continue;
        }
        if character.is_uppercase() && index > 0 && !key.is_empty() && !pending {
            let previous = characters[index - 1];
            let next_is_lower = characters.get(index + 1).is_some_and(|next| next.is_lowercase());
            if previous.is_lowercase() || previous.is_numeric() || (previous.is_uppercase() && next_is_lower) {
                pending = true;
            }
        }
        if pending && !key.is_empty() {
            key.push('_');
        }
        pending = false;
        key.extend(character.to_lowercase());
    }

    key
}

fn unreadable_file(error: &std::io::Error) -> ExcelError {
    ExcelError::unreadable(format!("The file can't be opened: {error}"))
}

/// Reads every line of the input, calling `emit` for each until it returns `false`.
fn read_lines(input: Input, options: &ReadOptions, emit: &mut dyn FnMut(Line) -> bool) -> Result<(), ExcelError> {
    match input {
        Input::Upload(file) => {
            let opened = File::open(file.path()).map_err(|error| unreadable_file(&error))?;
            read_seekable(BufReader::new(opened), options, emit)
        }
        Input::Path(path) => {
            let opened = File::open(&path).map_err(|error| unreadable_file(&error))?;
            read_seekable(BufReader::new(opened), options, emit)
        }
        Input::Bytes(bytes) => read_seekable(Cursor::new(bytes), options, emit),
        Input::Reader(reader) => {
            let mut reader = BufReader::new(reader);
            let format = match options.format {
                Some(format) => format,
                None => sniff(reader.fill_buf().map_err(|error| unreadable_file(&error))?),
            };
            if format == Format::Xlsx {
                let mut bytes = Vec::new();
                reader
                    .read_to_end(&mut bytes)
                    .map_err(|error| unreadable_file(&error))?;
                return read_xlsx(Cursor::new(bytes), options, emit);
            }

            read_csv(reader, delimiter(format, options), emit)
        }
    }
}

fn read_seekable<R: BufRead + Seek>(
    mut reader: R,
    options: &ReadOptions,
    emit: &mut dyn FnMut(Line) -> bool,
) -> Result<(), ExcelError> {
    let format = match options.format {
        Some(format) => format,
        None => sniff(reader.fill_buf().map_err(|error| unreadable_file(&error))?),
    };
    match format {
        Format::Xlsx => read_xlsx(reader, options, emit),
        Format::Csv | Format::Tsv => read_csv(reader, delimiter(format, options), emit),
    }
}

fn delimiter(format: Format, options: &ReadOptions) -> u8 {
    if format == Format::Tsv {
        b'\t'
    } else {
        options.delimiter
    }
}

/// Reads CSV records, numbering them as a spreadsheet would show them: blank lines count as
/// rows, and a record whose quoted cells span several lines counts as one row.
///
/// The csv reader skips blank lines and records a record's position before skipping them, so the
/// lines are counted here as the reader pulls bytes in.
fn read_csv<R: Read>(reader: R, delimiter: u8, emit: &mut dyn FnMut(Line) -> bool) -> Result<(), ExcelError> {
    let lines = Rc::new(RefCell::new(LineIndex::default()));
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(CountLines {
            inner: reader,
            lines: Rc::clone(&lines),
        });
    let mut extra_lines: u64 = 0;
    let mut last_number: u64 = 0;

    for record in csv.records() {
        let record = record
            .map_err(|_| ExcelError::unreadable(format!("Row {} of the file can't be read.", last_number + 1)))?;
        let cells: Vec<String> = record.iter().map(str::to_owned).collect();
        let line = record.position().map_or(last_number + extra_lines + 1, |position| {
            lines.borrow().first_line_from(position.byte())
        });
        let number = line.saturating_sub(extra_lines).max(last_number + 1);
        extra_lines += cells.iter().map(|cell| cell.matches('\n').count() as u64).sum::<u64>();
        last_number = number;
        if !emit(Line { number, cells }) {
            return Ok(());
        }
    }

    Ok(())
}

/// Where each line of the input ends, and whether it was blank.
#[derive(Default)]
struct LineIndex {
    /// The byte offset of each `\n`.
    newlines: Vec<u64>,
    /// Whether each line (ended by the `\n` at the same index) held nothing but a `\r`.
    blank: Vec<bool>,
    /// Whether the current line has held anything else yet.
    content: bool,
    offset: u64,
}

impl LineIndex {
    fn scan(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                self.newlines.push(self.offset);
                self.blank.push(!self.content);
                self.content = false;
            } else if byte != b'\r' {
                self.content = true;
            }
            self.offset += 1;
        }
    }

    /// The 1-based line of the first line with content at or after byte `offset`.
    fn first_line_from(&self, mut offset: u64) -> u64 {
        // A `\r\n` terminator can leave the position on the `\n`, which ends the previous line.
        if self.newlines.binary_search(&offset).is_ok() {
            offset += 1;
        }
        let mut index = self.newlines.partition_point(|&newline| newline < offset);
        while self.blank.get(index) == Some(&true) {
            index += 1;
        }

        index as u64 + 1
    }
}

/// A reader that records the lines of what passes through it.
struct CountLines<R> {
    inner: R,
    lines: Rc<RefCell<LineIndex>>,
}

impl<R: Read> Read for CountLines<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.lines.borrow_mut().scan(&buffer[..read]);

        Ok(read)
    }
}

fn read_xlsx<R: Read + Seek>(
    reader: R,
    options: &ReadOptions,
    emit: &mut dyn FnMut(Line) -> bool,
) -> Result<(), ExcelError> {
    let mut book: Xlsx<R> = open_workbook_from_rs(reader)
        .map_err(|_| ExcelError::unreadable("The file isn't a readable XLSX workbook."))?;
    let name = match &options.sheet {
        Some(sheet) => sheet.clone(),
        None => book
            .sheet_names()
            .first()
            .cloned()
            .ok_or_else(|| ExcelError::unreadable("The workbook has no sheets."))?,
    };
    let range = book
        .worksheet_range(&name)
        .map_err(|_| ExcelError::unreadable(format!("The workbook has no sheet named `{name}`.")))?;
    let (first_row, first_column) = range.start().unwrap_or((0, 0));

    for (offset, row) in range.rows().enumerate() {
        let mut cells = vec![String::new(); first_column as usize];
        cells.extend(row.iter().map(|cell| cell_text(cell, options.raw_values)));
        let number = u64::from(first_row) + offset as u64 + 1;
        if !emit(Line { number, cells }) {
            return Ok(());
        }
    }

    Ok(())
}

/// A cell's text. Whole numbers are written without a decimal point, and dates as
/// `2026-12-15` or `2026-12-15 09:30:00`, unless `raw` asks for Excel's serial number.
fn cell_text(cell: &Data, raw: bool) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(text) | Data::DateTimeIso(text) | Data::DurationIso(text) => text.clone(),
        Data::Int(number) => number.to_string(),
        Data::Float(number) => float_text(*number),
        Data::Bool(value) => if *value { "TRUE" } else { "FALSE" }.to_owned(),
        Data::DateTime(datetime) => {
            let serial = datetime.as_f64();
            if raw {
                float_text(serial)
            } else {
                serial_text(serial).unwrap_or_else(|| float_text(serial))
            }
        }
        other => other.to_string(),
    }
}

fn float_text(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{number:.0}")
    } else {
        number.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_become_snake_case() {
        assert_eq!(normalize("Order Number"), "order_number");
        assert_eq!(normalize("orderNumber"), "order_number");
        assert_eq!(normalize("\u{FEFF}E-mail Address "), "e_mail_address");
        assert_eq!(normalize("HTTPStatus"), "http_status");
        assert_eq!(normalize("Total (₹)"), "total");
    }

    #[test]
    fn blank_and_repeated_headings_get_keys() {
        let cells = ["Name", "", "name"].map(str::to_owned);
        assert_eq!(heading_keys(&cells, false), ["name", "b", "name_2"]);
    }

    #[test]
    fn csv_rows_are_numbered_as_a_spreadsheet_shows_them() {
        let file = "a,b\n1,\"two\nlines\"\n\n3,4\n";
        let mut lines = Vec::new();
        read_csv(file.as_bytes(), b',', &mut |line| {
            lines.push((line.number, line.cells));
            true
        })
        .unwrap();
        let numbers: Vec<u64> = lines.iter().map(|(number, _)| *number).collect();
        assert_eq!(numbers, [1, 2, 4]);
    }

    #[test]
    fn blank_lines_count_as_rows() {
        for file in [
            "Title\n\nName,Email\nTaylor,t@example.com\n",
            "Title\r\n\r\nName,Email\r\nTaylor,t@example.com",
        ] {
            let mut numbers = Vec::new();
            read_csv(file.as_bytes(), b',', &mut |line| {
                numbers.push(line.number);
                true
            })
            .unwrap();
            assert_eq!(numbers, [1, 3, 4], "{file:?}");
        }
    }
}
