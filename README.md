# Excel for Laravel Rust

<!-- crenspire:header -->
![Laravel Rust 0.4](https://img.shields.io/badge/Laravel%20Rust-0.4-ff2d20) ![Rust 1.99+](https://img.shields.io/badge/rust-1.99%2B-dea584) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Also available for Laravel Go: [crenspire/laravel-go-excel](https://github.com/crenspire/laravel-go-excel).

<!-- crenspire:docs -->
**Documentation:** [crenspire.github.io/laravel-rust-excel](https://crenspire.github.io/laravel-rust-excel/)

- [Introduction](#introduction)
- [Installation](#installation)
- [Configuration](#configuration)
- [Exports](#exports)
    - [Building an export](#building-an-export)
    - [Headings, mapping, and column formats](#headings-mapping-and-column-formats)
    - [Downloads](#downloads)
    - [Storing exports on a disk](#storing-exports-on-a-disk)
    - [Several sheets](#several-sheets)
    - [Queued exports](#queued-exports)
- [Imports](#imports)
    - [Reading rows](#reading-rows)
    - [Importing into structs](#importing-into-structs)
    - [Validation and failures](#validation-and-failures)
    - [Importing models](#importing-models)
    - [Importing into a table](#importing-into-a-table)
    - [The excel:import command](#the-excelimport-command)
- [Testing](#testing)
- [Roadmap](#roadmap)

<a name="introduction"></a>
## Introduction

`crenspire-excel` exports and imports XLSX, CSV, and TSV spreadsheets in a [Laravel Rust](https://laravel.com/rust) application, in the spirit of [Laravel Excel](https://laravel-excel.com). Exports stream from your queries in chunks, and imports validate each row and hand the valid ones to your code in chunks inside database transactions.

It is the Rust counterpart of the `crenspire/excel` package for Laravel Go, and reads the same environment variables.

> [!WARNING]
> This package targets Laravel Rust 0.4, which is in beta. It may break with framework releases until Laravel Rust reaches 1.0.

<a name="installation"></a>
## Installation

Add the crate to your application:

```shell
cargo add crenspire-excel
```

Until the crate is published on crates.io, add it from GitHub instead:

```shell
cargo add crenspire-excel --git https://github.com/crenspire/laravel-rust-excel
```

It writes workbooks with [rust_xlsxwriter](https://crates.io/crates/rust_xlsxwriter), reads them with [calamine](https://crates.io/crates/calamine), and reads and writes CSV with [csv](https://crates.io/crates/csv). It enables `laravel-rust`'s `database` feature; your application chooses the driver feature as usual.

Then register its service provider in `src/app.rs`:

```rust
use laravel::Application;

Application::configure()
    .with_providers(|providers| {
        providers.add(crenspire_excel::ExcelServiceProvider::new());
    })
```

<a name="configuration"></a>
## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `EXCEL_CHUNK_SIZE` | `1000` | Records an export reads from the database at a time, and imported rows handed to your code per transaction. |
| `EXCEL_DISK` | `FILESYSTEM_DISK` | The disk that `store`, queued exports, `Source::disk`, and `excel:import --disk` use when you don't name one. |
| `EXCEL_CSV_DELIMITER` | `,` | The field separator of the CSV files the package writes and reads: one ASCII character. |
| `EXCEL_CSV_BOM` | `false` | Starts each CSV export with a UTF-8 byte order mark, so Microsoft Excel shows accented characters correctly. |

To change a setting in code, use `with_config`. The application refuses to boot if a setting is invalid, such as a chunk size of `0` or an `EXCEL_DISK` that your filesystems configuration doesn't define:

```rust
use crenspire_excel::ExcelConfig;

Application::configure()
    .with_config(|config, _| {
        config.section_mut::<ExcelConfig>().chunk_size = 500;
    })
```

<a name="exports"></a>
## Exports

<a name="building-an-export"></a>
### Building an export

An export is a `Table` of records. Build one from a model query, any iterator, or a stream:

```rust
use crenspire_excel::Table;

let orders = Table::query(Order::query().filter(Order::status.eq("paid")));

let users = Table::new(users);

let events = Table::stream(Event::query().cursor());
```

`Table::query` reads the models `EXCEL_CHUNK_SIZE` at a time in primary key order, as `lazy_by_id` does. To keep the query's own `order_by`, call `in_query_order`, which pages with a limit and an offset instead:

```rust
Table::query(Order::query().order_by(Order::total.desc())).in_query_order()
```

Without a map function, each record is serialized with `serde`: a struct writes its fields' values in order, under headings taken from their names. Use `#[serde(rename = "Order Number")]` and `#[serde(skip)]` to choose the columns.

<a name="headings-mapping-and-column-formats"></a>
### Headings, mapping, and column formats

Chain `with_headings` and `with_map` to choose the columns yourself, and `with_format` and `with_width` to set an XLSX column's [number format](https://support.microsoft.com/en-us/office/number-format-codes-5026bbd6-04bc-48cd-bf33-80f18b4eae68) and width by its letter. The `cells!` macro builds a row from values that convert into a `Cell`:

```rust
use crenspire_excel::{Table, cells, formats};

let export = Table::query(Order::query())
    .with_title("Paid orders")
    .with_headings(["Number", "Customer", "Placed", "Total"])
    .with_map(|order: Order| cells![order.number, order.customer, order.created_at, order.total])
    .with_format("C", formats::DATE)
    .with_format("D", formats::CURRENCY_INR)
    .with_width("B", 30.0);
```

Cells may hold strings, integers, floats, booleans, `Decimal`, `civil::Date`, `civil::DateTime`, `Timestamp` (written in UTC), `ZonedDateTime` (at its own wall-clock time), and `Option`s of those (`None` is an empty cell). Dates without a column format are written with `formats::DATE`, and date-times with `formats::DATE_TIME`. CSV files ignore titles, formats, and widths, and write date-times as `2026-12-15 09:30:00`.

Pass an empty list to `with_headings` for a sheet without a heading row, use `Table::cells` for rows you've already built, or implement the `Sheet` trait for a source of your own.

<a name="downloads"></a>
### Downloads

Return `crenspire_excel::download` from a handler. The file name's extension (`.xlsx`, `.csv`, or `.tsv`) chooses the format:

```rust
use laravel::http::Download;

pub async fn export() -> laravel::Result<Download> {
    crenspire_excel::download(Table::query(Order::query()), "orders.xlsx")
}
```

The export runs as the response is sent, so check what you need (such as whether the user may export the orders) before returning it. Because the headers have been sent by the time the rows are read, a query that fails part way ends the download early and is reported, rather than becoming an error page. CSV downloads stream row by row; an XLSX workbook is built in memory and sent when it's complete.

To get the file's bytes instead, such as for a mail attachment, call `to_bytes(export, Format::Xlsx)`, or `stream(export, format)` for a stream of chunks.

<a name="storing-exports-on-a-disk"></a>
### Storing exports on a disk

`store` writes an export to the disk that `EXCEL_DISK` names (or your default disk), and `store_on` to a disk you give. Both return how many rows they wrote:

```rust
crenspire_excel::store(orders, "exports/orders.xlsx").await?;

let s3 = laravel::storage::disk("s3")?;
crenspire_excel::store_on(&s3, refunds, "exports/refunds.csv").await?;
```

The file is streamed to the disk; a local disk replaces the file only once the whole export is written, so a failed export never leaves a partial file behind.

<a name="several-sheets"></a>
### Several sheets

`Export::sheets` combines tables into one workbook, with a tab for each. A CSV file holds a single sheet, so write several sheets as `.xlsx`:

```rust
use crenspire_excel::Export;

let sales = Export::sheets([orders.with_title("Orders"), refunds.with_title("Refunds")]);

crenspire_excel::download(sales, "sales.xlsx")
```

`Export::sheets` takes sheets of one type; chain `Export::new().add(..).add(..)` for sheets of different types.

<a name="queued-exports"></a>
### Queued exports

Large exports belong on the queue. A queued job carries data rather than functions, so register each export the queue may build under a name, as a function of the job's parameters, on the service provider:

```rust
use crenspire_excel::{ExcelServiceProvider, Params, Table};

Application::configure()
    .with_providers(|providers| {
        providers.add(ExcelServiceProvider::new().export("orders", |params: Params| async move {
            let status = params.get("status").cloned().unwrap_or_default();

            Ok(Table::query(Order::query().filter(Order::status.eq(status))).into())
        }));
    })
```

Then queue a `StoreExport` job with `queue`, which checks that the export exists and that the path has a known extension before dispatching:

```rust
use crenspire_excel::StoreExport;

crenspire_excel::queue(
    StoreExport::new("orders", "exports/paid-orders.xlsx")
        .param("status", "paid")
        .param("user_id", user.id.to_string()),
)
.await?;
```

To pick a connection, queue, or delay, call `job.check().await?` and dispatch it yourself: `job.dispatch().on_queue("exports").await?`. The job is named `excel.store-export` on the queue.

Once the file is stored, the job dispatches `ExportStored`, with the export's name, parameters, disk, path, and row count. Listen for it to tell the user their file is ready:

```rust
use crenspire_excel::ExportStored;
use laravel::event::{Event, listener};

#[listener]
pub async fn notify_export_ready(event: Event<ExportStored>) -> laravel::Result<()> {
    let link = laravel::storage::disk(&event.disk)?
        .temporary_url(&event.path, 24.hours())
        .await?;

    // Email the link to the user in event.params["user_id"]...

    Ok(())
}
```

If the job fails for good, it dispatches `ExportFailed` with the error's message.

<a name="imports"></a>
## Imports

An import reads a `Source`:

| Source | Reads |
| --- | --- |
| `Source::upload(form.file)` | An `UploadedFile`, or `Option<UploadedFile>` from a form. `None` fails with `ExcelError::NoFile`, a `422`. |
| `Source::disk(path)` | A file on the disk that `EXCEL_DISK` names, or the default disk |
| `Source::disk_named(disk, path)`, `Source::on(&disk, path)` | A file on another disk |
| `Source::path(path)` | A local file, such as one a console command receives |
| `Source::bytes(bytes)`, `Source::reader(reader)` | Bytes in memory, or any `std::io::Read` |

The package reads a file that starts like a ZIP archive as XLSX, and any other file as CSV, so it doesn't trust an uploaded file's name. Call `.format(Format::Tsv)` to choose the format yourself.

<a name="reading-rows"></a>
### Reading rows

`Import::rows` streams each row with its number, as a spreadsheet shows it, and its cells keyed by the heading row's headings in snake_case (`Order Number` becomes `order_number`). Empty rows are skipped and cells are trimmed:

```rust
use crenspire_excel::{Import, Source};
use laravel::stream::TryStreamExt;

let mut rows = Import::new(Source::path("contacts.csv")).rows().await?;

while let Some(row) = rows.try_next().await? {
    println!("{} {}", row.number(), row.get("email"));
}
```

These options change how files are read:

| Option | Effect |
| --- | --- |
| `.format(format)` | `Format::Xlsx`, `Format::Csv`, or `Format::Tsv`, instead of detecting it |
| `.sheet(name)` | The XLSX sheet to read, instead of the first |
| `.heading_row(n)` | The row that holds the headings; rows above it are skipped |
| `.without_headings()` | Keys cells by column letter (`a`, `b`, ...) |
| `.keep_headings()` | Keys cells by their headings as written, instead of in snake_case |
| `.raw_values()` | Reads XLSX dates as Excel serial numbers instead of `2026-12-15` |

<a name="importing-into-structs"></a>
### Importing into structs

`Import::chunks` reads each row into a `serde` type and calls your function with chunks of rows, each chunk in its own database transaction. Queries in your function join the transaction:

```rust
use crenspire_excel::{Import, Source};
use serde::Deserialize;

#[derive(Deserialize)]
struct ImportedContact {
    #[serde(rename = "Full Name")]
    name: String,
    email: String,
    age: Option<u32>,
}

let result = Import::new(Source::upload(form.file))
    .chunks(|rows: Vec<ImportedContact>| async move {
        // Insert the contacts...
        Ok(())
    })
    .await?;
```

Each field takes the cell under the heading that its name or `#[serde(rename)]` gives, matched regardless of case and punctuation. Integers (`3` and `3.0`), floats (`1,234.50` too), and booleans (`yes`, `1`, `true`, ...) are parsed from the cells, an empty cell is `None` for an `Option` field (and `0` or `false` otherwise), and other types deserialize from the cell's text, such as `Decimal` or `civil::Date` from `2026-12-15`. Read rows into a `BTreeMap<String, String>` to keep every cell.

The returned error stops the import: an unreadable file, a failed query, or an error from your function. Chunks your function handled before it stay imported, unless you call `all_or_nothing`. Call `chunk_size(n)` to change the chunk size, and `without_transactions()` for imports that don't write to the database.

<a name="validation-and-failures"></a>
### Validation and failures

`Import::validated_chunks` also checks each row against the rules its type declares with `#[derive(Validate)]`, as a [form would be](https://github.com/laravel/rust-framework/blob/0.x/docs/validation.md#validating-outside-a-request), and `unique` and `exists` rules query the database:

```rust
use laravel::validation::Validate;

#[derive(Deserialize, Validate)]
struct ImportedContact {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, email, unique(Contact::email))]
    email: String,
    #[validate(min_value(18))]
    age: u32,
}
```

For checks of your own, call `validate_with`, which receives the raw row:

```rust
use laravel::validation::InvalidInput;

Import::new(source).validate_with(|row| {
    let mut errors = InvalidInput::new();
    if row.get("sku").is_empty() && row.get("barcode").is_empty() {
        errors.add("sku", "Give each product a SKU or a barcode.");
    }
    errors
})
```

A cell that doesn't parse into its field, such as `many` for an integer, fails the row too. Invalid rows are skipped and listed in `result.failures`, each with its row number, column, messages, and cells. `result.error()` returns them as a `FailuresError`, a `422`, whose `invalid_input()` you may return to show them on the form:

```rust
if let Some(failures) = result.error() {
    return Err(failures.invalid_input().into()); // rows.7.email: "Row 7: The email field must be a valid email address."
}
```

Two options change what happens to the rest of the file:

- `stop_on_failure()` stops reading at the first invalid row.
- `all_or_nothing()` runs the whole import in one transaction and rolls it back if any row is invalid, failing with the `FailuresError` (find it with `error.downcast_ref::<FailuresError>()`).

<a name="importing-models"></a>
### Importing models

Models insert rows through their own generated functions, so import into a [fill struct](https://github.com/laravel/rust-framework/blob/0.x/docs/models.md#fill-structs) and insert each chunk with `insert`, which skips hooks and events:

```rust
#[derive(Deserialize, Validate, Fill)]
#[fills(Product)]
struct ImportedProduct {
    #[validate(required)]
    sku: String,
    #[validate(required)]
    name: String,
}

Import::new(Source::upload(form.file))
    .validated_chunks(|rows: Vec<ImportedProduct>| async move {
        Product::insert(rows).await?;
        Ok(())
    })
    .await?;
```

<a name="importing-into-a-table"></a>
### Importing into a table

`into_table` inserts each row's cells under their snake_case headings as columns, so use it only for files whose headings you trust. `into_table_with` builds the row to insert yourself:

```rust
use laravel::db::Values;

Import::new(Source::disk("imports/contacts.csv"))
    .into_table_with("contacts", |row| {
        Values::new()
            .set("name", row.get("full_name").to_owned())
            .set("email", row.get("email").to_owned())
    })
    .await?;
```

<a name="the-excelimport-command"></a>
### The excel:import command

`excel:import` inserts a file's rows into a table with the file's snake_case headings as columns, and lists any rows that failed:

```shell
laravel excel:import storage/imports/contacts.csv contacts
laravel excel:import --disk=s3 --sheet=Contacts imports/contacts.xlsx contacts
laravel excel:import --all-or-nothing contacts.csv contacts
```

<a name="testing"></a>
## Testing

Exports and imports use your test application's database and disks, so fake the disk and assert on the file:

```rust
use crenspire_excel::{Table, cells};
use laravel::storage;
use laravel::testing::prelude::*;

#[laravel::test]
async fn orders_are_exported(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("local")?;

    crenspire_excel::store(Table::cells([cells!["A-1"]]).with_headings(["Number"]), "orders.csv").await?;

    disk.assert_contents("orders.csv", "Number\nA-1\n").await;

    Ok(())
}
```

Test a download with `app.get(..).await.assert_download("orders.csv")` and read the file from `response.bytes()`, a queued export with `app.job(StoreExport::new(..)).await.assert_succeeded()`, and an upload with `.attach("file", Attachment::from_data(bytes, "orders.csv"))`.

To run the package's own tests (SQLite in memory):

```shell
cargo test
```

<a name="roadmap"></a>
## Roadmap

- Constant-memory XLSX writing for very large workbooks, and streaming XLSX reads.
- Imports from a queued job, for very large uploads.
- Upserts on import.
- Styling beyond number formats and widths: fonts, fills, frozen headings, auto filters.
- Formulas and hyperlinks in exports.
- Protection against CSV formula injection for exports of user-entered text.
- More date layouts when importing CSV dates (such as `02/01/2006`), and multi-byte CSV delimiters.
- `.xls` and `.ods` files.

## More packages

This package is one of crenspire's community packages for Laravel Rust. See them all at [github.com/crenspire](https://github.com/crenspire).

## License

MIT. See [LICENSE](LICENSE).
