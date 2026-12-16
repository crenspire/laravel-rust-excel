//! Writing exports as XLSX, CSV, and TSV: downloads, disks, and bytes.

use std::collections::{HashMap, HashSet};

use futures_util::{StreamExt as _, TryStreamExt as _, future, stream};
use laravel::http::Download;
use laravel::storage::{Bytes, Disk};
use laravel::stream::BoxStream;
use rust_xlsxwriter::{Format as XlsxFormat, Workbook, Worksheet};
use tokio::sync::mpsc;

use crate::cell::{Cell, date_serial, datetime_serial};
use crate::config::ExcelConfig;
use crate::error::ExcelError;
use crate::export::{Export, Layout, Sheet};
use crate::format::{Format, formats};

/// A stream of a file's bytes, in chunks. An error ends the file early.
pub type ByteStream = BoxStream<'static, laravel::Result<Bytes>>;

/// How many bytes of CSV to gather before sending them on.
const CSV_CHUNK_BYTES: usize = 64 * 1024;

/// Answers a request with `export` as a file download named `name`, whose extension (`.xlsx`,
/// `.csv`, or `.tsv`) chooses the format:
///
/// ```ignore
/// use crenspire_excel::Table;
///
/// pub async fn export() -> laravel::Result<laravel::http::Download> {
///     crenspire_excel::download(Table::query(Order::query()), "orders.csv")
/// }
/// ```
///
/// The export runs as the response is sent, reading its rows as it goes, so check what you need
/// (such as whether the user may export the orders) before returning the download. Because the
/// status and headers are sent before the rows are read, a query that fails part way ends the
/// download early and is reported, rather than becoming an error page. A CSV download streams row
/// by row; an XLSX workbook is built in memory and sent once it's complete.
///
/// # Errors
///
/// Returns [`ExcelError::UnknownFormat`] when `name` has no known extension.
///
/// # Panics
///
/// Panics outside an application context.
pub fn download(export: impl Into<Export>, name: &str) -> laravel::Result<Download> {
    let format = Format::from_path(name)?;

    Ok(Download::try_stream(name, stream(export, format)).content_type(format.content_type()))
}

/// Writes `export` to `path` on the disk that `EXCEL_DISK` names, or on the default disk, and
/// returns how many rows it wrote, not counting heading rows. The path's extension (`.xlsx`,
/// `.csv`, or `.tsv`) chooses the format.
///
/// ```ignore
/// let rows = crenspire_excel::store(Table::query(Order::query()), "exports/orders.xlsx").await?;
/// ```
///
/// # Errors
///
/// Fails when the path has no known extension, the disk isn't configured or can't be written, or
/// the export fails. A local disk then keeps any file that was at `path` before.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn store(export: impl Into<Export>, path: &str) -> laravel::Result<u64> {
    let disk = ExcelConfig::current().resolve_disk(None)?;

    store_on(&disk, export, path).await
}

/// Writes `export` to `path` on `disk`, and returns how many rows it wrote, not counting heading
/// rows. The path's extension (`.xlsx`, `.csv`, or `.tsv`) chooses the format:
///
/// ```ignore
/// let s3 = laravel::storage::disk("s3")?;
///
/// crenspire_excel::store_on(&s3, orders, "exports/orders.csv").await?;
/// ```
///
/// The file is streamed to the disk as it's written. A local disk replaces the file only once the
/// whole export is written, so a failed export never leaves a partial file behind.
///
/// # Errors
///
/// Fails when the path has no known extension, the disk can't be written, or the export fails.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn store_on(disk: &Disk, export: impl Into<Export>, path: &str) -> laravel::Result<u64> {
    let format = Format::from_path(path)?;
    let config = ExcelConfig::current();
    let export = export.into();
    let (sender, receiver) = mpsc::channel(8);

    let (produced, written) = future::join(
        produce_into(export, format, config, sender),
        disk.write_stream(path, receiver_stream(receiver)),
    )
    .await;

    match (produced, written) {
        (Ok(rows), Ok(())) => Ok(rows),
        // The disk stopped reading, so the export's own error only says that it was cut short...
        (Err(produced), Err(written)) if is_aborted(&produced) => Err(written),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

/// Writes `export` in `format` and returns the file's bytes, such as for a mail attachment.
///
/// # Errors
///
/// Fails when the export fails.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn to_bytes(export: impl Into<Export>, format: Format) -> laravel::Result<Vec<u8>> {
    let config = ExcelConfig::current();
    let (sender, receiver) = mpsc::channel(8);

    let (produced, collected) = future::join(
        produce_into(export.into(), format, config, sender),
        receiver_stream(receiver).try_fold(Vec::new(), |mut bytes, chunk| async move {
            bytes.extend_from_slice(&chunk);
            Ok(bytes)
        }),
    )
    .await;
    produced?;

    collected
}

/// Returns a stream of `export`'s bytes in `format`. The export starts right away, in a task of
/// its own, and stops when the stream is dropped.
///
/// # Panics
///
/// Panics outside an application context.
pub fn stream(export: impl Into<Export>, format: Format) -> ByteStream {
    let config = ExcelConfig::current();
    let export = export.into();
    let (sender, receiver) = mpsc::channel(8);

    // A dropped handle detaches the task, which ends once the stream stops reading...
    drop(laravel::task::spawn(produce_into(export, format, config, sender)));

    receiver_stream(receiver)
}

type Sender = mpsc::Sender<laravel::Result<Bytes>>;

/// Writes the export into `sender`, sends its error there too, and returns how many rows it
/// wrote. Dropping `sender` at the end ends the receiving stream.
async fn produce_into(export: Export, format: Format, config: ExcelConfig, sender: Sender) -> laravel::Result<u64> {
    let produced = produce(export, format, &config, &sender).await;
    if let Err(error) = &produced
        && !is_aborted(error)
    {
        let _ = sender.send(Err(error.clone())).await;
    }

    produced
}

fn receiver_stream(receiver: mpsc::Receiver<laravel::Result<Bytes>>) -> ByteStream {
    stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    })
    .boxed()
}

fn is_aborted(error: &laravel::Error) -> bool {
    matches!(error.downcast_ref::<ExcelError>(), Some(ExcelError::Aborted))
}

async fn send(sender: &Sender, bytes: Vec<u8>) -> laravel::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }

    sender
        .send(Ok(Bytes::from(bytes)))
        .await
        .map_err(|_| ExcelError::Aborted.into())
}

async fn produce(export: Export, format: Format, config: &ExcelConfig, sender: &Sender) -> laravel::Result<u64> {
    let mut sheets = export.into_sheets();
    if sheets.is_empty() {
        return Err(ExcelError::NoSheets.into());
    }

    match format {
        Format::Xlsx => write_xlsx(sheets, config.chunk(), sender).await,
        Format::Csv | Format::Tsv => {
            if sheets.len() > 1 {
                return Err(ExcelError::TooManySheets {
                    format: if format == Format::Csv { "CSV" } else { "TSV" },
                    sheets: sheets.len(),
                }
                .into());
            }
            let delimiter = if format == Format::Tsv {
                b'\t'
            } else {
                config.delimiter()
            };
            let sheet = sheets.remove(0);

            write_csv(sheet, config.chunk(), delimiter, config.csv_bom, sender).await
        }
    }
}

/// Gathers CSV records into chunks of bytes.
struct CsvBuffer {
    delimiter: u8,
    writer: Option<csv::Writer<Vec<u8>>>,
    pending: usize,
}

impl CsvBuffer {
    fn new(delimiter: u8) -> Self {
        Self {
            delimiter,
            writer: None,
            pending: 0,
        }
    }

    fn write<'a>(&mut self, fields: impl IntoIterator<Item = &'a str>) -> laravel::Result<()> {
        let delimiter = self.delimiter;
        let writer = self.writer.get_or_insert_with(|| {
            csv::WriterBuilder::new()
                .delimiter(delimiter)
                .terminator(csv::Terminator::Any(b'\n'))
                .from_writer(Vec::new())
        });
        let fields: Vec<&str> = fields.into_iter().collect();
        self.pending += fields.iter().map(|field| field.len() + 1).sum::<usize>();
        writer
            .write_record(fields.iter().map(|field| field.as_bytes()))
            .map_err(|error| ExcelError::Csv(error.to_string()).into())
    }

    fn take(&mut self) -> laravel::Result<Vec<u8>> {
        self.pending = 0;
        match self.writer.take() {
            Some(writer) => writer
                .into_inner()
                .map_err(|error| ExcelError::Csv(error.to_string()).into()),
            None => Ok(Vec::new()),
        }
    }
}

async fn write_csv(
    sheet: Box<dyn Sheet>,
    chunk_size: u64,
    delimiter: u8,
    bom: bool,
    sender: &Sender,
) -> laravel::Result<u64> {
    let open = sheet.open(chunk_size).await?;
    let mut buffer = CsvBuffer::new(delimiter);
    if bom {
        send(sender, "\u{FEFF}".as_bytes().to_vec()).await?;
    }
    if !open.layout.headings.is_empty() {
        buffer.write(open.layout.headings.iter().map(String::as_str))?;
    }

    let mut rows = open.rows;
    let mut count = 0;
    while let Some(row) = rows.try_next().await? {
        let texts: Vec<_> = row.iter().map(Cell::to_text).collect();
        buffer.write(texts.iter().map(AsRef::as_ref))?;
        count += 1;
        if buffer.pending >= CSV_CHUNK_BYTES {
            send(sender, buffer.take()?).await?;
        }
    }
    send(sender, buffer.take()?).await?;

    Ok(count)
}

/// What the async side sends the thread that builds an XLSX workbook.
enum XlsxMessage {
    Sheet(Layout),
    Row(Vec<Cell>),
    Finish,
}

/// Reads the sheets' rows and hands them to a blocking thread, which builds the workbook with
/// `rust_xlsxwriter` and returns its bytes.
async fn write_xlsx(sheets: Vec<Box<dyn Sheet>>, chunk_size: u64, sender: &Sender) -> laravel::Result<u64> {
    let (rows, received) = mpsc::channel(256);
    let builder = laravel::task::spawn_blocking(move || build_workbook(received));

    let fed = feed(sheets, chunk_size, &rows).await;
    drop(rows);
    let built = builder.await?;

    let count = match (fed, &built) {
        // The builder stopped reading, so its own error says why...
        (Err(error), Err(_)) if is_aborted(&error) => 0,
        (fed, _) => fed?,
    };
    let bytes = built?;
    send(sender, bytes).await?;

    Ok(count)
}

async fn feed(sheets: Vec<Box<dyn Sheet>>, chunk_size: u64, rows: &mpsc::Sender<XlsxMessage>) -> laravel::Result<u64> {
    let aborted = |_| laravel::Error::from(ExcelError::Aborted);
    let mut count = 0;
    for sheet in sheets {
        let open = sheet.open(chunk_size).await?;
        rows.send(XlsxMessage::Sheet(open.layout)).await.map_err(aborted)?;
        let mut stream = open.rows;
        while let Some(row) = stream.try_next().await? {
            rows.send(XlsxMessage::Row(row)).await.map_err(aborted)?;
            count += 1;
        }
    }
    rows.send(XlsxMessage::Finish).await.map_err(aborted)?;

    Ok(count)
}

fn xlsx_error(error: rust_xlsxwriter::XlsxError) -> ExcelError {
    ExcelError::Xlsx(error.to_string())
}

/// Builds the workbook from the messages, on a blocking thread. Returns
/// [`ExcelError::Aborted`] when the messages stop before [`XlsxMessage::Finish`].
fn build_workbook(mut received: mpsc::Receiver<XlsxMessage>) -> Result<Vec<u8>, ExcelError> {
    let mut workbook = Workbook::new();
    let bold = XlsxFormat::new().set_bold();
    let mut styles = Styles::default();
    let mut used = HashSet::new();
    let mut current: Option<SheetWriter> = None;
    let mut index = 0;

    while let Some(message) = received.blocking_recv() {
        match message {
            XlsxMessage::Sheet(layout) => {
                if let Some(sheet) = current.take() {
                    workbook.push_worksheet(sheet.worksheet);
                }
                current = Some(SheetWriter::new(&layout, index, &mut used, &bold)?);
                index += 1;
            }
            XlsxMessage::Row(cells) => {
                let sheet = current.as_mut().ok_or(ExcelError::Aborted)?;
                sheet.write_row(&cells, &mut styles)?;
            }
            XlsxMessage::Finish => {
                if let Some(sheet) = current.take() {
                    workbook.push_worksheet(sheet.worksheet);
                }
                return workbook.save_to_buffer().map_err(xlsx_error);
            }
        }
    }

    Err(ExcelError::Aborted)
}

/// One cell format per number format code.
#[derive(Default)]
struct Styles(HashMap<String, XlsxFormat>);

impl Styles {
    fn of(&mut self, code: &str) -> &XlsxFormat {
        self.0
            .entry(code.to_owned())
            .or_insert_with(|| XlsxFormat::new().set_num_format(code))
    }
}

struct SheetWriter {
    worksheet: Worksheet,
    formats: HashMap<u16, String>,
    next_row: u32,
}

impl SheetWriter {
    fn new(layout: &Layout, index: usize, used: &mut HashSet<String>, bold: &XlsxFormat) -> Result<Self, ExcelError> {
        let name = sheet_name(layout.title.as_deref().unwrap_or(""), index, used);
        let mut worksheet = Worksheet::new();
        worksheet.set_name(&name).map_err(xlsx_error)?;

        let mut formats = HashMap::new();
        for (letter, column) in &layout.columns {
            let Some(index) = column_index(letter) else {
                return Err(ExcelError::InvalidColumn {
                    sheet: name,
                    column: letter.clone(),
                });
            };
            if let Some(width) = column.width.filter(|width| *width > 0.0) {
                worksheet.set_column_width(index, width).map_err(xlsx_error)?;
            }
            if let Some(format) = &column.format {
                formats.insert(index, format.clone());
            }
        }

        let mut next_row = 0;
        if !layout.headings.is_empty() {
            for (column, heading) in layout.headings.iter().enumerate() {
                worksheet
                    .write_string_with_format(0, column_number(column)?, heading, bold)
                    .map_err(xlsx_error)?;
            }
            next_row = 1;
        }

        Ok(Self {
            worksheet,
            formats,
            next_row,
        })
    }

    fn write_row(&mut self, cells: &[Cell], styles: &mut Styles) -> Result<(), ExcelError> {
        let row = self.next_row;
        for (column, cell) in cells.iter().enumerate() {
            let column = column_number(column)?;
            let format = self.formats.get(&column).map(String::as_str);
            let sheet = &mut self.worksheet;
            let written = match (cell, format) {
                (Cell::Empty, _) => continue,
                (Cell::String(text), None) => sheet.write_string(row, column, text),
                (Cell::String(text), Some(code)) => sheet.write_string_with_format(row, column, text, styles.of(code)),
                (Cell::Bool(value), None) => sheet.write_boolean(row, column, *value),
                (Cell::Bool(value), Some(code)) => {
                    sheet.write_boolean_with_format(row, column, *value, styles.of(code))
                }
                (Cell::Int(number), format) => number_cell(sheet, row, column, *number as f64, format, styles),
                (Cell::UInt(number), format) => number_cell(sheet, row, column, *number as f64, format, styles),
                (Cell::Float(number), format) => number_cell(sheet, row, column, *number, format, styles),
                (Cell::Date(date), format) => {
                    let code = format.unwrap_or(formats::DATE);
                    number_cell(sheet, row, column, date_serial(*date), Some(code), styles)
                }
                (Cell::DateTime(datetime), format) => {
                    let code = format.unwrap_or(formats::DATE_TIME);
                    number_cell(sheet, row, column, datetime_serial(*datetime), Some(code), styles)
                }
            };
            written.map_err(xlsx_error)?;
        }
        self.next_row += 1;

        Ok(())
    }
}

fn number_cell<'a>(
    sheet: &'a mut Worksheet,
    row: u32,
    column: u16,
    number: f64,
    format: Option<&str>,
    styles: &mut Styles,
) -> Result<&'a mut Worksheet, rust_xlsxwriter::XlsxError> {
    match format {
        Some(code) => sheet.write_number_with_format(row, column, number, styles.of(code)),
        None => sheet.write_number(row, column, number),
    }
}

/// The XLSX column number of the zero-based `index`.
fn column_number(index: usize) -> Result<u16, ExcelError> {
    u16::try_from(index).map_err(|_| ExcelError::Xlsx(format!("a row has more than {} columns", u16::MAX)))
}

/// The zero-based index of a column letter such as `"C"`, or `None` when `letter` isn't one.
pub(crate) fn column_index(letter: &str) -> Option<u16> {
    let letter = letter.trim();
    if letter.is_empty() || letter.len() > 3 {
        return None;
    }
    let mut number: u32 = 0;
    for byte in letter.bytes() {
        let byte = byte.to_ascii_uppercase();
        if !byte.is_ascii_uppercase() {
            return None;
        }
        number = number * 26 + u32::from(byte - b'A' + 1);
    }

    u16::try_from(number - 1).ok()
}

/// The spreadsheet letter of the zero-based column `index`: A, B, ..., Z, AA, AB, and so on.
pub(crate) fn column_letter(index: usize) -> String {
    let mut letters = Vec::new();
    let mut number = index + 1;
    while number > 0 {
        let remainder = (number - 1) % 26;
        letters.push(b'A' + remainder as u8);
        number = (number - 1) / 26;
    }
    letters.reverse();

    String::from_utf8(letters).unwrap_or_default()
}

/// A valid, unused tab name for the sheet at `index`: at most 31 characters, without
/// `: \ / ? * [ ]`, and not starting or ending with an apostrophe.
fn sheet_name(title: &str, index: usize, used: &mut HashSet<String>) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|character| if r":\/?*[]".contains(character) { '-' } else { character })
        .collect();
    let cleaned = cleaned.trim_matches('\'');
    let mut name = if cleaned.is_empty() {
        format!("Sheet{}", index + 1)
    } else {
        cleaned.chars().take(31).collect()
    };

    let base = name.clone();
    let mut number = 2;
    while used.contains(&name.to_lowercase()) {
        let suffix = format!(" ({number})");
        let keep = 31 - suffix.chars().count();
        name = base.chars().take(keep).collect::<String>() + &suffix;
        number += 1;
    }
    used.insert(name.to_lowercase());

    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_letters_and_indexes_match() {
        assert_eq!(column_index("A"), Some(0));
        assert_eq!(column_index("c"), Some(2));
        assert_eq!(column_index("AA"), Some(26));
        assert_eq!(column_index("1"), None);
        assert_eq!(column_letter(0), "A");
        assert_eq!(column_letter(27), "AB");
    }

    #[test]
    fn sheet_names_are_valid_and_unique() {
        let mut used = HashSet::new();
        assert_eq!(sheet_name("Orders: 2026/Q1", 0, &mut used), "Orders- 2026-Q1");
        assert_eq!(sheet_name("", 1, &mut used), "Sheet2");
        assert_eq!(sheet_name("orders- 2026-q1", 2, &mut used), "orders- 2026-q1 (2)");
        assert_eq!(sheet_name(&"x".repeat(40), 3, &mut used).chars().count(), 31);
    }
}
