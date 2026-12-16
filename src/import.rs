//! Imports: reading rows, validating them, and handing valid rows to your code in chunks.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::{self, BoxFuture};
use futures_util::stream;
use futures_util::{FutureExt as _, StreamExt as _};
use laravel::db::{self, Transaction, Values};
use laravel::errors::Status;
use laravel::stream::BoxStream;
use laravel::validation::{InvalidInput, Validate, ValidationError};
use serde::de::DeserializeOwned;

use crate::config::ExcelConfig;
use crate::decode::{DecodeError, from_row};
use crate::format::Format;
use crate::read::{HeadingOptions, ReadOptions, Row, Rows, spawn_reader};
use crate::source::Source;

/// The most values [`Import::into_table`] binds in one `INSERT` statement.
const MAX_BINDINGS: usize = 30_000;

type RowValidator = Box<dyn Fn(&Row) -> InvalidInput + Send + Sync>;
type Decoder<R> = fn(&Row) -> Result<R, DecodeError>;
type Validator<R> = for<'a> fn(&'a R) -> BoxFuture<'a, Result<(), ValidationError>>;

/// An import of a spreadsheet's rows. Build one with [`Import::new`], chain its options, then
/// finish it with [`chunks`](Import::chunks), [`validated_chunks`](Import::validated_chunks),
/// [`into_table`](Import::into_table), or [`rows`](Import::rows):
///
/// ```ignore
/// #[derive(Deserialize, Validate)]
/// struct ImportedContact {
///     #[serde(rename = "Full Name")]
///     #[validate(required, max_length(255))]
///     name: String,
///     #[validate(required, email, unique(Contact::email))]
///     email: String,
/// }
///
/// let result = Import::new(Source::upload(form.file))
///     .validated_chunks(|rows: Vec<ImportedContact>| async move {
///         // Insert the contacts...
///         Ok(())
///     })
///     .await?;
///
/// if let Some(failures) = result.error() {
///     return Err(failures.invalid_input().into()); // rows.7.email: "Row 7: ..."
/// }
/// ```
///
/// By default the first sheet is read, headings come from row 1, and valid rows are handed to
/// your code `EXCEL_CHUNK_SIZE` at a time, each chunk in its own database transaction.
#[must_use = "an import does nothing until it's awaited"]
pub struct Import {
    source: Source,
    format: Option<Format>,
    sheet: Option<String>,
    heading_row: Option<u64>,
    keep_headings: bool,
    raw_values: bool,
    chunk_size: Option<u64>,
    validate: Option<RowValidator>,
    stop_on_failure: bool,
    all_or_nothing: bool,
    transactions: bool,
}

impl fmt::Debug for Import {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Import")
            .field("source", &self.source)
            .field("format", &self.format)
            .field("sheet", &self.sheet)
            .field("heading_row", &self.heading_row)
            .field("chunk_size", &self.chunk_size)
            .field("all_or_nothing", &self.all_or_nothing)
            .finish_non_exhaustive()
    }
}

impl Import {
    /// An import of `source`.
    pub fn new(source: Source) -> Self {
        Self {
            source,
            format: None,
            sheet: None,
            heading_row: Some(1),
            keep_headings: false,
            raw_values: false,
            chunk_size: None,
            validate: None,
            stop_on_failure: false,
            all_or_nothing: false,
            transactions: true,
        }
    }

    /// Reads the file as `format`, instead of detecting it from its first bytes.
    pub fn format(mut self, format: Format) -> Self {
        self.format = Some(format);
        self
    }

    /// Reads the XLSX sheet named `sheet`, instead of the first.
    pub fn sheet(mut self, sheet: impl Into<String>) -> Self {
        self.sheet = Some(sheet.into());
        self
    }

    /// Takes the headings from row `row` (counting from 1), skipping the rows above it.
    pub fn heading_row(mut self, row: u64) -> Self {
        self.heading_row = Some(row.max(1));
        self
    }

    /// Reads a file without a heading row, keying cells by lowercase column letter (`a`, `b`,
    /// ...).
    pub fn without_headings(mut self) -> Self {
        self.heading_row = None;
        self
    }

    /// Keys cells by their headings exactly as the file writes them, instead of in snake_case.
    /// Struct fields match either way.
    pub fn keep_headings(mut self) -> Self {
        self.keep_headings = true;
        self
    }

    /// Reads XLSX dates as Excel serial numbers, instead of as `2026-12-15` text.
    pub fn raw_values(mut self) -> Self {
        self.raw_values = true;
        self
    }

    /// Hands `size` valid rows to your code at a time, instead of `EXCEL_CHUNK_SIZE`.
    pub fn chunk_size(mut self, size: u64) -> Self {
        self.chunk_size = Some(size.max(1));
        self
    }

    /// Checks each row before it is decoded, alongside the row type's rules. Return the failing
    /// columns, or an empty [`InvalidInput`] for a valid row:
    ///
    /// ```ignore
    /// Import::new(source).validate_with(|row| {
    ///     let mut errors = InvalidInput::new();
    ///     if row.get("sku").is_empty() && row.get("barcode").is_empty() {
    ///         errors.add("sku", "Give each product a SKU or a barcode.");
    ///     }
    ///     errors
    /// })
    /// ```
    pub fn validate_with(mut self, validate: impl Fn(&Row) -> InvalidInput + Send + Sync + 'static) -> Self {
        self.validate = Some(Box::new(validate));
        self
    }

    /// Stops reading at the first invalid row. Valid rows read before it are still imported,
    /// unless the import is [all or nothing](Import::all_or_nothing).
    pub fn stop_on_failure(mut self) -> Self {
        self.stop_on_failure = true;
        self
    }

    /// Runs the whole import in one transaction and rolls it back when any row is invalid, so
    /// either every row is imported or none. The import then fails with a [`FailuresError`].
    pub fn all_or_nothing(mut self) -> Self {
        self.all_or_nothing = true;
        self
    }

    /// Hands chunks to your code without wrapping each in a database transaction, for imports
    /// that don't write to the database.
    pub fn without_transactions(mut self) -> Self {
        self.transactions = false;
        self
    }

    /// Streams the file's data rows, skipping blank rows, without validating or chunking them.
    ///
    /// # Errors
    ///
    /// Fails when the source can't be opened, such as [`ExcelError::NoFile`](crate::ExcelError).
    /// The stream yields an error for a file that can't be read.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn rows(self) -> laravel::Result<BoxStream<'static, laravel::Result<Row>>> {
        let rows = self.open().await?;

        Ok(stream::unfold(rows, |mut rows| async move {
            let row = rows.next().await?;
            Some((row.map_err(Into::into), rows))
        })
        .boxed())
    }

    /// Reads each row into `R` and calls `handle` with chunks of rows that decoded, each chunk in
    /// its own transaction. `R` is a `serde` struct, whose fields take the cells under the
    /// headings that their names (or `#[serde(rename)]`) give, matched regardless of case and
    /// punctuation, or a map such as `BTreeMap<String, String>`.
    ///
    /// Integers, floats (`1,234.50` too), and booleans (`yes`, `1`, ...) are parsed from the
    /// cells, an empty cell is `None` for an `Option` field, and other types deserialize from the
    /// cell's text, such as `laravel::time::civil::Date` from `2026-12-15`. A cell that doesn't
    /// parse fails its row.
    ///
    /// # Errors
    ///
    /// Returns what stopped the import: an unreadable file, a failed query, or an error from
    /// `handle`. Chunks handled before it stay imported, unless the import is
    /// [all or nothing](Import::all_or_nothing).
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn chunks<R, F, Fut>(self, handle: F) -> laravel::Result<ImportResult>
    where
        R: DeserializeOwned + Send + 'static,
        F: FnMut(Vec<R>) -> Fut + Send,
        Fut: Future<Output = laravel::Result<()>> + Send,
    {
        self.run(from_row::<R>, no_rules::<R>, handle).await
    }

    /// Like [`chunks`](Import::chunks), but also checks each decoded row against the rules that
    /// `R` declares with `#[derive(Validate)]`, as a form would be. `unique` and `exists` rules
    /// query the database.
    ///
    /// # Errors
    ///
    /// Returns what stopped the import, as [`chunks`](Import::chunks) does, or the error of a rule
    /// that couldn't run.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn validated_chunks<R, F, Fut>(self, handle: F) -> laravel::Result<ImportResult>
    where
        R: DeserializeOwned + Validate + Send + Sync + 'static,
        F: FnMut(Vec<R>) -> Fut + Send,
        Fut: Future<Output = laravel::Result<()>> + Send,
    {
        self.run(from_row::<R>, rules::<R>, handle).await
    }

    /// Inserts each row into `table` with its cells under their snake_case headings as columns,
    /// so use it only for files whose headings you trust to be the table's columns.
    ///
    /// # Errors
    ///
    /// Returns what stopped the import, as [`chunks`](Import::chunks) does.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn into_table(self, table: &str) -> laravel::Result<ImportResult> {
        self.into_table_with(table, |row| {
            row.iter().fold(Values::new(), |values, (column, cell)| {
                values.set(column, cell.to_owned())
            })
        })
        .await
    }

    /// Inserts the [`Values`] that `values` builds from each row into `table`, in chunks inside
    /// transactions:
    ///
    /// ```ignore
    /// Import::new(Source::disk("imports/contacts.csv"))
    ///     .into_table_with("contacts", |row| {
    ///         Values::new().set("name", row.get("full_name").to_owned()).set("email", row.get("email").to_owned())
    ///     })
    ///     .await?;
    /// ```
    ///
    /// # Errors
    ///
    /// Returns what stopped the import, as [`chunks`](Import::chunks) does.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn into_table_with(
        self,
        table: &str,
        values: impl Fn(&Row) -> Values + Send + Sync + 'static,
    ) -> laravel::Result<ImportResult> {
        let table: Arc<str> = Arc::from(table);
        let values = Arc::new(values);

        self.run(clone_row, no_rules::<Row>, move |rows: Vec<Row>| {
            let table = Arc::clone(&table);
            let values = Arc::clone(&values);
            async move {
                // Stay under every database's limit of bound parameters...
                let columns = rows.iter().map(|row| row.iter().count()).max().unwrap_or(1).max(1);
                let per_insert = (MAX_BINDINGS / columns).max(1);
                let all: Vec<Values> = rows.iter().map(values.as_ref()).collect();
                for chunk in all.chunks(per_insert) {
                    db::table(&*table).insert(chunk.to_vec()).await?;
                }
                Ok(())
            }
        })
        .await
    }

    async fn open(self) -> laravel::Result<Rows> {
        let config = ExcelConfig::current();
        let options = ReadOptions {
            format: self.format,
            sheet: self.sheet,
            raw_values: self.raw_values,
            delimiter: config.delimiter(),
        };
        let input = self.source.open(&config).await?;

        Ok(Rows::new(
            spawn_reader(input, options),
            HeadingOptions {
                row: self.heading_row,
                keep: self.keep_headings,
            },
        ))
    }

    async fn run<R, F, Fut>(
        mut self,
        decode: Decoder<R>,
        rules: Validator<R>,
        mut handle: F,
    ) -> laravel::Result<ImportResult>
    where
        R: Send + 'static,
        F: FnMut(Vec<R>) -> Fut + Send,
        Fut: Future<Output = laravel::Result<()>> + Send,
    {
        let size = self.chunk_size.unwrap_or_else(|| ExcelConfig::current().chunk()).max(1);
        let checks = Checks {
            decode,
            rules,
            validate: self.validate.take(),
            stop_on_failure: self.stop_on_failure,
            size: usize::try_from(size).unwrap_or(usize::MAX),
        };
        let all_or_nothing = self.all_or_nothing;
        let transactions = self.transactions && !all_or_nothing;
        let mut rows = self.open().await?;

        if !all_or_nothing {
            let mut result = ImportResult::default();
            checks
                .process(&mut rows, &mut handle, transactions, &mut result)
                .await?;
            return Ok(result);
        }

        db::transaction(async |_tx: &mut Transaction<'_>| {
            let mut result = ImportResult::default();
            checks.process(&mut rows, &mut handle, false, &mut result).await?;
            if result.failed() {
                return Err(FailuresError {
                    failures: result.failures,
                }
                .into());
            }
            Ok(result)
        })
        .await
    }
}

fn clone_row(row: &Row) -> Result<Row, DecodeError> {
    Ok(row.clone())
}

fn no_rules<R>(_: &R) -> BoxFuture<'_, Result<(), ValidationError>> {
    future::ready(Ok(())).boxed()
}

fn rules<R: Validate + Sync>(value: &R) -> BoxFuture<'_, Result<(), ValidationError>> {
    value.validate().boxed()
}

/// How each row is decoded and validated.
struct Checks<R> {
    decode: Decoder<R>,
    rules: Validator<R>,
    validate: Option<RowValidator>,
    stop_on_failure: bool,
    size: usize,
}

impl<R: Send + 'static> Checks<R> {
    async fn process<F, Fut>(
        &self,
        rows: &mut Rows,
        handle: &mut F,
        transactions: bool,
        result: &mut ImportResult,
    ) -> laravel::Result<()>
    where
        F: FnMut(Vec<R>) -> Fut + Send,
        Fut: Future<Output = laravel::Result<()>> + Send,
    {
        let mut batch = Vec::new();
        while let Some(row) = rows.next().await {
            let row = row?;
            let (value, problems) = self.check(&row).await?;
            if !problems.is_empty() {
                let values = row.to_map();
                result
                    .failures
                    .extend(problems.into_iter().map(|(column, messages)| Failure {
                        row: row.number(),
                        column,
                        messages,
                        values: values.clone(),
                    }));
                if self.stop_on_failure {
                    break;
                }
                continue;
            }
            if let Some(value) = value {
                batch.push(value);
            }
            if batch.len() >= self.size {
                flush(std::mem::take(&mut batch), handle, transactions, result).await?;
            }
        }

        flush(batch, handle, transactions, result).await
    }

    /// Decodes and validates a row, returning its value and the failing columns' messages.
    async fn check(&self, row: &Row) -> laravel::Result<(Option<R>, Vec<(String, Vec<String>)>)> {
        let mut problems: Vec<(String, Vec<String>)> = Vec::new();
        let mut add = |column: &str, message: &str| match problems.iter_mut().find(|(key, _)| key == column) {
            Some((_, messages)) => {
                if !messages.iter().any(|existing| existing == message) {
                    messages.push(message.to_owned());
                }
            }
            None => problems.push((column.to_owned(), vec![message.to_owned()])),
        };

        if let Some(validate) = &self.validate {
            for (column, messages) in validate(row).errors() {
                for message in messages {
                    add(column.as_str(), message.as_str());
                }
            }
        }

        let value = match (self.decode)(row) {
            Ok(value) => value,
            Err(error) => {
                add(error.column.as_deref().unwrap_or("row"), &error.message);
                return Ok((None, problems));
            }
        };

        match (self.rules)(&value).await {
            Ok(()) => {}
            Err(ValidationError::Invalid(errors)) => {
                for (column, messages) in errors.errors() {
                    for message in messages {
                        add(column.as_str(), message.as_str());
                    }
                }
            }
            Err(ValidationError::Failed(error)) => return Err(error),
        }

        Ok((Some(value), problems))
    }
}

async fn flush<R, F, Fut>(
    batch: Vec<R>,
    handle: &mut F,
    transaction: bool,
    result: &mut ImportResult,
) -> laravel::Result<()>
where
    F: FnMut(Vec<R>) -> Fut + Send,
    Fut: Future<Output = laravel::Result<()>> + Send,
{
    if batch.is_empty() {
        return Ok(());
    }
    let count = batch.len() as u64;
    let handled = handle(batch);
    if transaction {
        db::transaction(async move |_tx: &mut Transaction<'_>| handled.await).await?;
    } else {
        handled.await?;
    }
    result.imported += count;

    Ok(())
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ImportResult {
    /// How many rows were handed to your code and committed.
    pub imported: u64,
    /// The invalid rows, which weren't imported, one entry per failing column, in order.
    pub failures: Vec<Failure>,
}

impl ImportResult {
    /// Whether any row was invalid.
    #[must_use]
    pub fn failed(&self) -> bool {
        !self.failures.is_empty()
    }

    /// A [`FailuresError`] listing the invalid rows, or `None` when every row was valid.
    #[must_use]
    pub fn error(&self) -> Option<FailuresError> {
        self.failed().then(|| FailuresError {
            failures: self.failures.clone(),
        })
    }

    /// The failures as lines such as `Row 7: email: The email field must be a valid email
    /// address.`, for logs and console output.
    #[must_use]
    pub fn summary(&self) -> Vec<String> {
        self.failures
            .iter()
            .map(|failure| {
                format!(
                    "Row {}: {}: {}",
                    failure.row,
                    failure.column,
                    failure.messages.join(" ")
                )
            })
            .collect()
    }
}

/// A column of a row that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Failure {
    /// The row's number in the sheet, as a spreadsheet shows it.
    pub row: u64,
    /// The failing column or field, such as `email`.
    pub column: String,
    /// Why the column is invalid.
    pub messages: Vec<String>,
    /// All of the row's cells, by heading.
    pub values: BTreeMap<String, String>,
}

/// The invalid rows of an import, which responds with `422 Unprocessable Content`. To send the
/// failures back to a form, return [`invalid_input`](FailuresError::invalid_input).
///
/// An [all-or-nothing](Import::all_or_nothing) import with invalid rows fails with this error;
/// find it with `error.downcast_ref::<FailuresError>()`.
#[derive(Debug, Clone, PartialEq, Eq, Status)]
#[status(422)]
pub struct FailuresError {
    /// The failing columns of the invalid rows.
    pub failures: Vec<Failure>,
}

impl FailuresError {
    /// The failures keyed `rows.<row>.<column>`, such as `rows.7.email`, with each message
    /// prefixed by its row number: `Row 7: The email field must be a valid email address.`
    #[must_use]
    pub fn invalid_input(&self) -> InvalidInput {
        let mut errors = InvalidInput::new();
        for failure in &self.failures {
            for message in &failure.messages {
                errors.add(
                    format!("rows.{}.{}", failure.row, failure.column),
                    format!("Row {}: {message}", failure.row),
                );
            }
        }

        errors
    }
}

impl From<FailuresError> for InvalidInput {
    fn from(failures: FailuresError) -> Self {
        failures.invalid_input()
    }
}

impl fmt::Display for FailuresError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rows: Vec<u64> = self.failures.iter().map(|failure| failure.row).collect();
        rows.dedup();
        match self.failures.first() {
            Some(first) => write!(
                f,
                "{} rows are invalid; row {}: {}",
                rows.len(),
                first.row,
                first.messages.join(" ")
            ),
            None => f.write_str("No rows are invalid."),
        }
    }
}

impl std::error::Error for FailuresError {}
