//! The package's configuration section.

use laravel::config::Section;
use laravel::config::filesystems::Filesystems;
use laravel::storage::{self, Disk};

/// The package's settings, read from the environment when the application starts.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `chunk_size` | `EXCEL_CHUNK_SIZE` | `1000` |
/// | `disk` | `EXCEL_DISK` | the default disk (`FILESYSTEM_DISK`) |
/// | `csv_delimiter` | `EXCEL_CSV_DELIMITER` | `,` |
/// | `csv_bom` | `EXCEL_CSV_BOM` | `false` |
///
/// Change a setting in code from `with_config` in `src/app.rs`:
///
/// ```ignore
/// Application::configure().with_config(|config, _| {
///     config.section_mut::<crenspire_excel::ExcelConfig>().chunk_size = 500;
/// })
/// ```
///
/// The application refuses to boot when a setting is invalid, such as a chunk size of `0`, a
/// delimiter that isn't a single character, or an `EXCEL_DISK` that the `filesystems`
/// configuration doesn't define.
#[derive(Debug, Clone, Section)]
pub struct ExcelConfig {
    /// How many records an export reads from the database at a time, and how many imported rows
    /// are handed to your code (and inserted) per transaction.
    #[env("EXCEL_CHUNK_SIZE", default = 1000)]
    pub chunk_size: u64,
    /// The disk that [`store`](crate::store), queued exports, [`Source::disk`](crate::Source::disk)
    /// and `excel:import --disk` use when they aren't given one. The application's default disk
    /// is used when it's `None`.
    #[env("EXCEL_DISK")]
    pub disk: Option<String>,
    /// The field separator of the CSV files the package writes and reads: a single ASCII
    /// character such as `,` or `;`.
    #[env("EXCEL_CSV_DELIMITER", default = ",")]
    pub csv_delimiter: String,
    /// Starts each CSV export with a UTF-8 byte order mark, so Microsoft Excel shows accented
    /// characters correctly.
    #[env("EXCEL_CSV_BOM", default = false)]
    pub csv_bom: bool,
}

impl ExcelConfig {
    /// Returns the configured settings, or the defaults outside an application that registered
    /// [`ExcelServiceProvider`](crate::ExcelServiceProvider).
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[must_use]
    pub fn current() -> Self {
        laravel::config().get::<Self>().cloned().unwrap_or_default()
    }

    /// Checks the settings against the application's disks, returning a message that says how to
    /// fix the first problem.
    ///
    /// # Errors
    ///
    /// Returns the message when a setting is invalid.
    pub fn check(&self, filesystems: &Filesystems) -> Result<(), String> {
        if self.chunk_size == 0 {
            return Err(
                "The Excel chunk size is 0, but it must be at least 1: set EXCEL_CHUNK_SIZE to a positive \
                        number."
                    .to_owned(),
            );
        }
        if let Err(message) = delimiter(&self.csv_delimiter) {
            return Err(message);
        }
        if let Some(disk) = &self.disk
            && !filesystems.disks.contains_key(disk)
        {
            return Err(format!(
                "EXCEL_DISK names the disk `{disk}`, which the filesystems configuration doesn't define."
            ));
        }

        Ok(())
    }

    /// The chunk size, at least 1.
    pub(crate) fn chunk(&self) -> u64 {
        self.chunk_size.max(1)
    }

    /// The CSV delimiter as a byte, or `,` when the setting is invalid (boot rejects that).
    pub(crate) fn delimiter(&self) -> u8 {
        delimiter(&self.csv_delimiter).unwrap_or(b',')
    }

    /// The name of the disk to use: `name`, the configured disk, or the default disk.
    pub(crate) fn disk_name(&self, name: Option<&str>) -> String {
        name.map(str::to_owned)
            .or_else(|| self.disk.clone())
            .unwrap_or_else(|| laravel::config().section::<Filesystems>().default.clone())
    }

    /// The disk named `name`, the configured disk, or the default disk.
    pub(crate) fn resolve_disk(&self, name: Option<&str>) -> laravel::Result<Disk> {
        match name.or(self.disk.as_deref()) {
            Some(name) => storage::disk(name),
            None => storage::default_disk(),
        }
    }
}

/// Reads a CSV delimiter: exactly one ASCII character that can separate fields.
fn delimiter(value: &str) -> Result<u8, String> {
    let bytes = value.as_bytes();
    match bytes {
        [byte] if byte.is_ascii() && !matches!(byte, b'\r' | b'\n' | b'"') => Ok(*byte),
        _ => Err(format!(
            "EXCEL_CSV_DELIMITER is `{value}`, but it must be a single ASCII character such as `,` or `;`."
        )),
    }
}
