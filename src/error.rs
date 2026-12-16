//! The package's errors.

use laravel::errors::Status;

/// A problem with an export or an import.
///
/// Problems that the user who sent a file can fix, such as a file that isn't a spreadsheet,
/// respond with `422 Unprocessable Content`. The others are mistakes in the application, such as
/// a download named without a known extension, and respond with `500`.
#[derive(Debug, thiserror::Error, Status)]
#[non_exhaustive]
pub enum ExcelError {
    /// The import's source was an upload the user didn't choose.
    #[error("Choose a spreadsheet file to import.")]
    #[status(422)]
    NoFile,

    /// The file can't be read as a spreadsheet, such as a corrupt workbook, a missing sheet, a
    /// row that isn't valid UTF-8, or a missing heading row.
    #[error("{0}")]
    #[status(422)]
    Unreadable(String),

    /// A file name or path doesn't end in `.xlsx`, `.csv`, `.txt`, or `.tsv`.
    #[error("`{0}` doesn't end in .xlsx, .csv, or .tsv, so its spreadsheet format is unknown.")]
    UnknownFormat(String),

    /// An export has no sheets.
    #[error("The export has no sheets.")]
    NoSheets,

    /// An export of several sheets was written as CSV or TSV, which hold one sheet.
    #[error("A {format} file holds one sheet, but the export has {sheets}: write it as .xlsx.")]
    TooManySheets {
        /// The format that was asked for.
        format: &'static str,
        /// How many sheets the export has.
        sheets: usize,
    },

    /// A sheet sets the format or width of something that isn't a column letter.
    #[error("The sheet `{sheet}` formats the column `{column}`, which isn't a column letter such as C.")]
    InvalidColumn {
        /// The sheet's name.
        sheet: String,
        /// The column it named.
        column: String,
    },

    /// A queued export names an export that [`Exports`](crate::Exports) doesn't have.
    #[error("No export named `{0}` is registered: add it with `ExcelServiceProvider::export(..)`.")]
    UnknownExport(String),

    /// Writing an XLSX workbook failed.
    #[error("The XLSX workbook can't be written: {0}")]
    Xlsx(String),

    /// Writing a CSV file failed.
    #[error("The CSV file can't be written: {0}")]
    Csv(String),

    /// An export stopped before its last row, so the file was not finished.
    #[error("The export stopped before it finished.")]
    Aborted,
}

impl ExcelError {
    /// An unreadable file, with a message for the user.
    pub(crate) fn unreadable(message: impl Into<String>) -> Self {
        Self::Unreadable(message.into())
    }
}
