//! Queued exports: a registry of named exports, the job that stores them, and its events.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use laravel::config::Section;
use laravel::container::Inject;
use laravel::event::Event;
use laravel::queue::{Attempt, JobId, Queueable, job};

use crate::config::ExcelConfig;
use crate::error::ExcelError;
use crate::export::Export;
use crate::format::Format;
use crate::write::store_on;

/// The parameters a queued export is dispatched with, such as `{"status": "paid"}`.
pub type Params = BTreeMap<String, String>;

type Build = Arc<dyn Fn(Params) -> BoxFuture<'static, laravel::Result<Export>> + Send + Sync>;

/// The exports that a queued [`StoreExport`] job may build, by name.
///
/// A queued job carries data rather than functions, so register each export the queue may build
/// as a function of the job's parameters, on the
/// [`ExcelServiceProvider`](crate::ExcelServiceProvider) in `src/app.rs`:
///
/// ```ignore
/// use crenspire_excel::{ExcelServiceProvider, Params, Table};
///
/// Application::configure().with_providers(|providers| {
///     providers.add(ExcelServiceProvider::new().export("orders", |params: Params| async move {
///         let status = params.get("status").cloned().unwrap_or_default();
///
///         Ok(Table::query(Order::query().filter(Order::status.eq(status))).into())
///     }));
/// })
/// ```
#[derive(Default, Clone)]
pub struct Exports {
    exports: HashMap<String, Build>,
}

impl Exports {
    /// Registers the export named `name`, replacing any export of that name.
    pub fn add<F, Fut>(&mut self, name: impl Into<String>, build: F) -> &mut Self
    where
        F: Fn(Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = laravel::Result<Export>> + Send + 'static,
    {
        self.exports
            .insert(name.into(), Arc::new(move |params| build(params).boxed()));
        self
    }

    /// Whether an export named `name` is registered.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.exports.contains_key(name)
    }

    /// The registered exports' names, in no particular order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.exports.keys().map(String::as_str)
    }

    /// Builds the export named `name` from `params`.
    ///
    /// # Errors
    ///
    /// Returns [`ExcelError::UnknownExport`] when no export has the name, or the export's own
    /// error.
    pub async fn build(&self, name: &str, params: Params) -> laravel::Result<Export> {
        let build = self
            .exports
            .get(name)
            .cloned()
            .ok_or_else(|| ExcelError::UnknownExport(name.to_owned()))?;

        build(params).await
    }
}

impl fmt::Debug for Exports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&str> = self.names().collect();
        names.sort_unstable();
        f.debug_struct("Exports").field("names", &names).finish()
    }
}

/// A queued job that builds the export named [`export`](StoreExport::export) and stores it at
/// [`path`](StoreExport::path) on a disk, then dispatches [`ExportStored`]. If the job fails for
/// good, it dispatches [`ExportFailed`].
///
/// Register the exports a job may build with
/// [`ExcelServiceProvider::export`](crate::ExcelServiceProvider::export), then queue the job with
/// [`queue`]:
///
/// ```ignore
/// crenspire_excel::queue(StoreExport::new("orders", "exports/paid-orders.xlsx").param("status", "paid")).await?;
/// ```
///
/// To pick a connection, queue, or delay, call [`check`](StoreExport::check) and dispatch the job
/// yourself: `job.dispatch().on_queue("exports").await?`.
#[derive(Debug, Clone, PartialEq, Eq, Queueable)]
pub struct StoreExport {
    /// The export's name in [`Exports`].
    pub export: String,
    /// The parameters passed to the export's function, and to the events.
    #[serde(default)]
    pub params: Params,
    /// The disk to store the file on. `EXCEL_DISK`, or the default disk, is used unless set.
    #[serde(default)]
    pub disk: Option<String>,
    /// The file's path on the disk. Its extension chooses the format.
    pub path: String,
}

impl StoreExport {
    /// A job that stores the export named `export` at `path`.
    #[must_use]
    pub fn new(export: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            export: export.into(),
            params: Params::new(),
            disk: None,
            path: path.into(),
        }
    }

    /// Adds a parameter for the export's function and the events.
    #[must_use]
    pub fn param(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.params.insert(key.into(), value.into());
        self
    }

    /// Stores the file on the disk named `disk`.
    #[must_use]
    pub fn on_disk(mut self, disk: impl Into<String>) -> Self {
        self.disk = Some(disk.into());
        self
    }

    /// Checks that the export is registered and that the path has a known extension.
    ///
    /// # Errors
    ///
    /// Returns [`ExcelError::UnknownExport`] or [`ExcelError::UnknownFormat`].
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn check(&self) -> laravel::Result<()> {
        let exports = laravel::resolve::<Exports>().await?;
        if !exports.has(&self.export) {
            return Err(ExcelError::UnknownExport(self.export.clone()).into());
        }
        Format::from_path(&self.path)?;

        Ok(())
    }
}

#[job(name = "excel.store-export")]
impl StoreExport {
    async fn handle(
        self,
        exports: Inject<Exports>,
        config: Section<ExcelConfig>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        if !exports.has(&self.export) {
            // Retrying can't help, so fail the job for good...
            attempt.fail(ExcelError::UnknownExport(self.export.clone()));
            return Ok(());
        }
        let export = exports.build(&self.export, self.params.clone()).await?;
        let disk = config.resolve_disk(self.disk.as_deref())?;
        let rows = store_on(&disk, export, &self.path).await?;

        ExportStored {
            disk: config.disk_name(self.disk.as_deref()),
            export: self.export,
            params: self.params,
            path: self.path,
            rows,
        }
        .dispatch()
        .await
    }

    async fn failed(self, error: &laravel::Error, config: Section<ExcelConfig>) -> laravel::Result<()> {
        ExportFailed {
            disk: config.disk_name(self.disk.as_deref()),
            export: self.export,
            params: self.params,
            path: self.path,
            error: error.to_string(),
        }
        .dispatch()
        .await
    }
}

/// Checks `job` and dispatches it to the default queue connection, returning its ID.
///
/// # Errors
///
/// Fails when [`StoreExport::check`] does, or when the job can't be pushed.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn queue(job: StoreExport) -> laravel::Result<JobId> {
    job.check().await?;

    job.dispatch().await
}

/// Dispatched when a [`StoreExport`] job has stored its file. Listen for it to tell the user who
/// asked for the export that it's ready, such as one whose ID you put in the parameters.
#[derive(Debug, Clone, PartialEq, Eq, Event)]
#[non_exhaustive]
pub struct ExportStored {
    /// The export's name.
    pub export: String,
    /// The job's parameters.
    pub params: Params,
    /// The disk the file is on.
    pub disk: String,
    /// The file's path on the disk.
    pub path: String,
    /// How many rows were written, not counting heading rows.
    pub rows: u64,
}

/// Dispatched when a [`StoreExport`] job has failed for good.
#[derive(Debug, Clone, PartialEq, Eq, Event)]
#[non_exhaustive]
pub struct ExportFailed {
    /// The export's name.
    pub export: String,
    /// The job's parameters.
    pub params: Params,
    /// The disk the file would have been on.
    pub disk: String,
    /// The file's path on the disk.
    pub path: String,
    /// The error's message.
    pub error: String,
}
