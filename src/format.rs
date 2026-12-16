//! Spreadsheet file formats and Excel number format codes.

use std::fmt;
use std::path::Path;

use crate::error::ExcelError;

/// A spreadsheet file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// An Office Open XML workbook, as Microsoft Excel saves.
    Xlsx,
    /// Comma-separated values, or values separated by `EXCEL_CSV_DELIMITER`.
    Csv,
    /// Tab-separated values.
    Tsv,
}

impl Format {
    /// Returns the format that a file name's extension selects: `.xlsx` for [`Format::Xlsx`],
    /// `.csv` or `.txt` for [`Format::Csv`], and `.tsv` for [`Format::Tsv`], in any letter case.
    ///
    /// ```
    /// use crenspire_excel::Format;
    ///
    /// assert_eq!(Format::from_path("exports/Orders.XLSX").unwrap(), Format::Xlsx);
    /// assert!(Format::from_path("orders.pdf").is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ExcelError::UnknownFormat`] for any other extension.
    pub fn from_path(name: impl AsRef<str>) -> Result<Self, ExcelError> {
        let name = name.as_ref();
        let extension = Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);

        match extension.as_deref() {
            Some("xlsx") => Ok(Self::Xlsx),
            Some("csv" | "txt") => Ok(Self::Csv),
            Some("tsv") => Ok(Self::Tsv),
            _ => Err(ExcelError::UnknownFormat(name.to_owned())),
        }
    }

    /// Returns the MIME type of files in this format.
    #[must_use]
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Self::Csv => "text/csv; charset=utf-8",
            Self::Tsv => "text/tab-separated-values; charset=utf-8",
        }
    }

    /// Returns the format's usual file extension, without a dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Xlsx => "xlsx",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Xlsx => "XLSX",
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
        })
    }
}

/// The bytes that start every ZIP archive, and so every XLSX workbook.
pub(crate) const ZIP_MAGIC: &[u8] = b"PK\x03\x04";

/// Returns [`Format::Xlsx`] when `head` starts like a ZIP archive, and [`Format::Csv`] otherwise.
pub(crate) fn sniff(head: &[u8]) -> Format {
    if head.starts_with(ZIP_MAGIC) {
        Format::Xlsx
    } else {
        Format::Csv
    }
}

/// Common Excel [number format codes] for [`Table::with_format`](crate::Table::with_format) and
/// [`Column::format`](crate::Column::format).
///
/// [number format codes]: https://support.microsoft.com/en-us/office/number-format-codes-5026bbd6-04bc-48cd-bf33-80f18b4eae68
pub mod formats {
    /// Excel's default format.
    pub const GENERAL: &str = "General";
    /// Text, written as entered.
    pub const TEXT: &str = "@";
    /// A whole number: `1234`.
    pub const NUMBER: &str = "0";
    /// A number with two decimal places: `1234.50`.
    pub const NUMBER_2: &str = "0.00";
    /// A whole number with thousands separators: `1,234`.
    pub const THOUSANDS: &str = "#,##0";
    /// A number with thousands separators and two decimal places: `1,234.50`.
    pub const THOUSANDS_2: &str = "#,##0.00";
    /// A whole percentage: `12%`.
    pub const PERCENT: &str = "0%";
    /// A percentage with two decimal places: `12.34%`.
    pub const PERCENT_2: &str = "0.00%";
    /// A date: `2026-12-15`. Date cells use it unless their column sets another format.
    pub const DATE: &str = "yyyy-mm-dd";
    /// A date and time: `2026-12-15 09:30:00`. Date-time cells use it unless their column sets
    /// another format.
    pub const DATE_TIME: &str = "yyyy-mm-dd hh:mm:ss";
    /// A time of day: `09:30:00`.
    pub const TIME: &str = "hh:mm:ss";
    /// US dollars: `$1,234.50`.
    pub const CURRENCY_USD: &str = r##""$"#,##0.00"##;
    /// Euros: `1,234.50 €`.
    pub const CURRENCY_EUR: &str = "#,##0.00 [$€-1]";
    /// Indian rupees: `₹ 1,234.50`.
    pub const CURRENCY_INR: &str = "[$₹-4009] #,##0.00";
}
