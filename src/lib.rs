//! Excel for Laravel Rust: streaming XLSX, CSV, and TSV exports, and validated imports, in the
//! spirit of [Laravel Excel](https://laravel-excel.com).
//!
//! Exports describe a sheet's rows, headings, and column formats, and stream to a browser
//! download, a storage disk, or bytes:
//!
//! ```ignore
//! use crenspire_excel::{Table, cells, formats};
//!
//! pub async fn export() -> laravel::Result<laravel::http::Download> {
//!     let orders = Table::query(Order::query().filter(Order::status.eq("paid")))
//!         .with_headings(["Number", "Customer", "Total"])
//!         .with_map(|order: Order| cells![order.number, order.customer, order.total])
//!         .with_format("C", formats::NUMBER_2);
//!
//!     crenspire_excel::download(orders, "orders.xlsx")
//! }
//! ```
//!
//! Imports read an upload, a file on a disk, a local path, or a reader, map each row by its
//! headings into a `serde` struct, validate it, and hand valid rows to your code in chunks inside
//! database transactions:
//!
//! ```ignore
//! let result = Import::new(Source::upload(form.file))
//!     .validated_chunks(|rows: Vec<ImportedContact>| async move {
//!         Contact::insert(rows).await?;
//!         Ok(())
//!     })
//!     .await?;
//! ```
//!
//! Install it by registering [`ExcelServiceProvider`] in `src/app.rs`:
//!
//! ```ignore
//! Application::configure().with_providers(|providers| {
//!     providers.add(crenspire_excel::ExcelServiceProvider::new());
//! })
//! ```
//!
//! The package targets Laravel Rust 0.3, which is in beta, and may break with framework releases.

#![warn(missing_docs)]

mod cell;
mod command;
mod config;
mod decode;
mod error;
mod export;
mod format;
mod import;
mod queue;
mod read;
mod source;
mod write;

use laravel::config::filesystems::Filesystems;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

pub use crate::cell::Cell;
pub use crate::command::import_command;
pub use crate::config::ExcelConfig;
pub use crate::error::ExcelError;
pub use crate::export::{Column, Export, Layout, OpenSheet, RowStream, Sheet, Table};
pub use crate::format::{Format, formats};
pub use crate::import::{Failure, FailuresError, Import, ImportResult};
pub use crate::queue::{ExportFailed, ExportStored, Exports, Params, StoreExport, queue};
pub use crate::read::Row;
pub use crate::source::Source;
pub use crate::write::{ByteStream, download, store, store_on, stream, to_bytes};

/// The package's service provider. Register it in `src/app.rs`:
///
/// ```ignore
/// Application::configure().with_providers(|providers| {
///     providers.add(crenspire_excel::ExcelServiceProvider::new());
/// })
/// ```
///
/// It loads [`ExcelConfig`] from the environment, binds the [`Exports`] registry that queued
/// [`StoreExport`] jobs build their exports from (add them with [`export`](Self::export)),
/// registers the `excel:import` command, and refuses to boot when a setting is invalid.
#[derive(Debug, Clone, Default)]
pub struct ExcelServiceProvider {
    exports: Exports,
}

impl ExcelServiceProvider {
    /// A provider with no queued exports.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the export named `name` that queued [`StoreExport`] jobs may build, replacing any
    /// export of that name. See [`Exports::add`].
    #[must_use]
    pub fn export<F, Fut>(mut self, name: impl Into<String>, build: F) -> Self
    where
        F: Fn(Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<Export>> + Send + 'static,
    {
        self.exports.add(name, build);
        self
    }
}

impl ServiceProvider for ExcelServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.instance(self.exports.clone());
        app.discover(env!("CARGO_CRATE_NAME"));
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config();
        let excel = config.section::<ExcelConfig>();

        excel
            .check(config.section::<Filesystems>())
            .map_err(|message| laravel::abort_with(500, message))
    }
}
