//! Exports: sheets of rows, and the tables that build them from queries, vectors, and streams.

use std::collections::BTreeMap;
use std::fmt;

use futures_util::future::BoxFuture;
use futures_util::{FutureExt as _, StreamExt as _, TryStreamExt as _, stream};
use laravel::db::Builder;
use laravel::model::Model;
use laravel::stream::BoxStream;
use serde::Serialize;

use crate::cell::Cell;

/// A stream of a sheet's rows, one [`Cell`] per column. An error stops the export.
pub type RowStream = BoxStream<'static, laravel::Result<Vec<Cell>>>;

/// A sheet that is ready to write: its layout and its rows.
#[non_exhaustive]
pub struct OpenSheet {
    /// The sheet's title, headings, and column options.
    pub layout: Layout,
    /// The sheet's rows.
    pub rows: RowStream,
}

impl OpenSheet {
    /// A sheet with `layout` and `rows`, for [`Sheet`] implementations of your own.
    #[must_use]
    pub fn new(layout: Layout, rows: RowStream) -> Self {
        Self { layout, rows }
    }
}

impl fmt::Debug for OpenSheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenSheet")
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

/// One sheet of an [`Export`]. [`Table`] implements it for queries, vectors, and streams;
/// implement it yourself for any other source.
///
/// A sheet is written once: [`open`](Sheet::open) consumes it.
pub trait Sheet: Send + 'static {
    /// Opens the sheet, returning its layout and a stream of its rows. `chunk_size` is how many
    /// records to read from a database at a time (`EXCEL_CHUNK_SIZE` unless the sheet sets its
    /// own).
    fn open(self: Box<Self>, chunk_size: u64) -> BoxFuture<'static, laravel::Result<OpenSheet>>;
}

/// A sheet's title, headings, and column options.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Layout {
    /// Names the sheet's tab in an XLSX workbook. Sheets without a title are named `Sheet1`,
    /// `Sheet2`, and so on. CSV files ignore it.
    pub title: Option<String>,
    /// The heading row, written first, in bold in an XLSX workbook. Empty for a sheet without a
    /// heading row.
    pub headings: Vec<String>,
    /// Number formats and widths by column letter, such as `"C"`. CSV files ignore them.
    pub columns: BTreeMap<String, Column>,
}

impl Layout {
    /// A layout with the given headings, no title, and no column options.
    #[must_use]
    pub fn new<H: Into<String>>(headings: impl IntoIterator<Item = H>) -> Self {
        Self {
            headings: headings.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// Sets the sheet's tab name.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets a column's options by its letter, such as `"C"`.
    #[must_use]
    pub fn column(mut self, letter: impl Into<String>, column: Column) -> Self {
        self.columns.insert(letter.into().to_ascii_uppercase(), column);
        self
    }
}

/// An XLSX column's options.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Column {
    /// An Excel number format code for the column's cells, such as
    /// [`formats::NUMBER_2`](crate::formats::NUMBER_2) or `"#,##0.00 [$€-1]"`.
    pub format: Option<String>,
    /// The column's width in characters. `None` keeps Excel's default.
    pub width: Option<f64>,
}

impl Column {
    /// A column with no options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the column's number format code.
    #[must_use]
    pub fn format(mut self, format: impl Into<String>) -> Self {
        self.format = Some(format.into());
        self
    }

    /// Sets the column's width in characters.
    #[must_use]
    pub fn width(mut self, width: f64) -> Self {
        self.width = Some(width);
        self
    }
}

/// Something to write as a spreadsheet: one or more sheets.
///
/// A [`Table`], or any other [`Sheet`], converts into an export of one sheet. Combine several
/// into one workbook, with a tab for each, with [`Export::sheets`] or [`Export::add`]:
///
/// ```ignore
/// let sales = Export::sheets([orders.with_title("Orders"), refunds.with_title("Refunds")]);
///
/// crenspire_excel::download(sales, "sales.xlsx")
/// ```
///
/// A CSV file holds a single sheet, so writing an export of several sheets as CSV fails.
#[must_use = "an export does nothing until it's written"]
#[derive(Default)]
pub struct Export {
    sheets: Vec<Box<dyn Sheet>>,
}

impl Export {
    /// An export without sheets.
    pub fn new() -> Self {
        Self::default()
    }

    /// An export of the given sheets, in order.
    pub fn sheets<S: Sheet>(sheets: impl IntoIterator<Item = S>) -> Self {
        Self {
            sheets: sheets
                .into_iter()
                .map(|sheet| Box::new(sheet) as Box<dyn Sheet>)
                .collect(),
        }
    }

    /// Adds a sheet after the others.
    pub fn add(mut self, sheet: impl Sheet) -> Self {
        self.sheets.push(Box::new(sheet));
        self
    }

    /// How many sheets the export has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sheets.len()
    }

    /// Whether the export has no sheets.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sheets.is_empty()
    }

    pub(crate) fn into_sheets(self) -> Vec<Box<dyn Sheet>> {
        self.sheets
    }
}

impl<S: Sheet> From<S> for Export {
    fn from(sheet: S) -> Self {
        Self::new().add(sheet)
    }
}

impl fmt::Debug for Export {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Export").field("sheets", &self.sheets.len()).finish()
    }
}

type Source<T> = Box<dyn FnOnce(u64, bool) -> BoxStream<'static, laravel::Result<T>> + Send>;
type Mapper<T> = Box<dyn Fn(T) -> Vec<Cell> + Send + Sync>;

/// A sheet whose rows come from a model query, a vector, or a stream of `T`. Build one with
/// [`Table::query`], [`Table::new`], [`Table::stream`], or [`Table::cells`], then chain its
/// `with_` methods.
///
/// Without [`with_map`](Table::with_map), each record is serialized with `serde`, and a record
/// that serializes as a map or a struct writes its values in order, under headings taken from its
/// keys (unless [`with_headings`](Table::with_headings) sets them). Use `#[serde(skip)]` and
/// `#[serde(rename = "..")]` to choose the columns, or a map function for typed cells such as
/// dates, which `serde` writes as text.
#[must_use = "a table does nothing until it's written"]
pub struct Table<T> {
    title: Option<String>,
    headings: Option<Vec<String>>,
    map: Option<Mapper<T>>,
    columns: BTreeMap<String, Column>,
    chunk_size: Option<u64>,
    in_query_order: bool,
    source: Source<T>,
}

impl<T> fmt::Debug for Table<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Table")
            .field("title", &self.title)
            .field("headings", &self.headings)
            .field("columns", &self.columns)
            .field("chunk_size", &self.chunk_size)
            .field("in_query_order", &self.in_query_order)
            .finish_non_exhaustive()
    }
}

impl<T: Send + 'static> Table<T> {
    fn from_source(source: Source<T>) -> Self {
        Self {
            title: None,
            headings: None,
            map: None,
            columns: BTreeMap::new(),
            chunk_size: None,
            in_query_order: false,
            source,
        }
    }

    /// A table of `items`.
    pub fn new(items: impl IntoIterator<Item = T, IntoIter: Send + 'static>) -> Self {
        let items = items.into_iter();

        Self::from_source(Box::new(move |_, _| stream::iter(items.map(Ok)).boxed()))
    }

    /// A table of the items a stream yields, such as a query's
    /// [`cursor`](laravel::db::Builder::cursor) or a stream of your own that reads an API page by
    /// page. The export stops at the first error.
    pub fn stream(items: impl laravel::stream::Stream<Item = laravel::Result<T>> + Send + 'static) -> Self {
        Self::from_source(Box::new(move |_, _| items.boxed()))
    }

    /// Sets the sheet's tab name in an XLSX workbook.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the heading row. Pass an empty list for a sheet without a heading row.
    pub fn with_headings<H: Into<String>>(mut self, headings: impl IntoIterator<Item = H>) -> Self {
        self.headings = Some(headings.into_iter().map(Into::into).collect());
        self
    }

    /// Sets the function that turns each record into the row's cells.
    pub fn with_map(mut self, map: impl Fn(T) -> Vec<Cell> + Send + Sync + 'static) -> Self {
        self.map = Some(Box::new(map));
        self
    }

    /// Sets the Excel number format of the column with the given letter, such as `"C"`.
    pub fn with_format(mut self, column: impl Into<String>, format: impl Into<String>) -> Self {
        let column = self.columns.entry(column.into().to_ascii_uppercase()).or_default();
        column.format = Some(format.into());
        self
    }

    /// Sets the width in characters of the column with the given letter, such as `"C"`.
    pub fn with_width(mut self, column: impl Into<String>, width: f64) -> Self {
        let column = self.columns.entry(column.into().to_ascii_uppercase()).or_default();
        column.width = Some(width);
        self
    }

    /// Reads this table's query `size` records at a time, instead of `EXCEL_CHUNK_SIZE`.
    pub fn with_chunk_size(mut self, size: u64) -> Self {
        self.chunk_size = Some(size.max(1));
        self
    }
}

impl Table<Vec<Cell>> {
    /// A table of rows of cells.
    ///
    /// ```
    /// use crenspire_excel::{Table, cells};
    ///
    /// let table = Table::cells([cells!["A-1", 10.5], cells!["A-2", 20]]).with_headings(["Number", "Total"]);
    /// ```
    pub fn cells(rows: impl IntoIterator<Item = Vec<Cell>, IntoIter: Send + 'static>) -> Self {
        Self::new(rows).with_map(|row| row)
    }
}

impl<M: Model> Table<M> {
    /// A table of the models that `query` matches.
    ///
    /// The export reads them `EXCEL_CHUNK_SIZE` at a time in primary key order, as
    /// [`lazy_by_id`](laravel::db::Builder::lazy_by_id) does, so it never holds the whole result
    /// in memory. Call [`in_query_order`](Table::in_query_order) to keep the query's own
    /// `order_by` instead.
    pub fn query(query: Builder<M>) -> Self {
        Self::from_source(Box::new(move |size, ordered| {
            if ordered {
                query
                    .chunk(size)
                    .map_ok(|models| stream::iter(models.into_iter().map(Ok)))
                    .try_flatten()
                    .boxed()
            } else {
                query.lazy_by_id(size)
            }
        }))
    }

    /// Reads a [`query`](Table::query) table's rows in the query's own `order_by`, paging with a
    /// limit and an offset as [`chunk`](laravel::db::Builder::chunk) does. Offset paging slows
    /// down on large tables, so prefer the default primary key order when the order doesn't
    /// matter. It has no effect on other tables.
    pub fn in_query_order(mut self) -> Self {
        self.in_query_order = true;
        self
    }
}

impl<T: Serialize + Send + 'static> Sheet for Table<T> {
    fn open(self: Box<Self>, chunk_size: u64) -> BoxFuture<'static, laravel::Result<OpenSheet>> {
        async move {
            let table = *self;
            let size = table.chunk_size.unwrap_or(chunk_size).max(1);
            let mut records = (table.source)(size, table.in_query_order);
            let mut layout = Layout {
                title: table.title,
                headings: table.headings.clone().unwrap_or_default(),
                columns: table.columns,
            };

            if let Some(map) = table.map {
                let rows = records.map_ok(map).boxed();
                return Ok(OpenSheet::new(layout, rows));
            }

            // Without a map function, the first record's keys name the columns...
            let Some(first) = records.try_next().await? else {
                return Ok(OpenSheet::new(layout, stream::empty().boxed()));
            };
            let (keys, first) = serialize(&first)?;
            if table.headings.is_none() {
                layout.headings = keys;
            }
            let rest = records.and_then(|record| async move { serialize(&record).map(|(_, cells)| cells) });
            let rows = stream::once(async move { Ok::<_, laravel::Error>(first) })
                .chain(rest)
                .boxed();

            Ok(OpenSheet::new(layout, rows))
        }
        .boxed()
    }
}

/// Serializes a record into its keys and its cells. A record that isn't a map or a struct is one
/// cell without a key.
fn serialize<T: Serialize>(record: &T) -> laravel::Result<(Vec<String>, Vec<Cell>)> {
    match serde_json::to_value(record)? {
        serde_json::Value::Object(object) => {
            Ok(object.into_iter().map(|(key, value)| (key, Cell::from(value))).unzip())
        }
        serde_json::Value::Array(values) => Ok((Vec::new(), values.into_iter().map(Cell::from).collect())),
        value => Ok((Vec::new(), vec![Cell::from(value)])),
    }
}
