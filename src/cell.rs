//! Cell values and Excel's date serial numbers.

use std::borrow::Cow;
use std::fmt::Write as _;

use laravel::numeric::Decimal;
use laravel::time::civil::{Date, DateTime};
use laravel::time::tz::Offset;
use laravel::time::{Timestamp, ZonedDateTime};

/// The value of one cell of an exported row.
///
/// Most values convert into a cell with `From`, so a [`Table`](crate::Table)'s map function can
/// build a row with [`cells!`](crate::cells):
///
/// ```
/// use crenspire_excel::{Cell, cells};
///
/// let row = cells!["A-1", 3, 10.5, true, None::<String>];
///
/// assert_eq!(row[0], Cell::String("A-1".to_owned()));
/// assert_eq!(row[4], Cell::Empty);
/// ```
///
/// XLSX workbooks write dates and date-times as Excel dates, formatted with
/// [`formats::DATE`](crate::formats::DATE) and [`formats::DATE_TIME`](crate::formats::DATE_TIME)
/// unless the column has a format of its own. A [`Timestamp`] is written in UTC and a
/// [`ZonedDateTime`] at its own wall-clock time. CSV files write dates as `2026-12-15` and
/// date-times as `2026-12-15 09:30:00`.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub enum Cell {
    /// An empty cell.
    #[default]
    Empty,
    /// Text.
    String(String),
    /// A whole number.
    Int(i64),
    /// A whole number that may not fit in an `i64`.
    UInt(u64),
    /// A number.
    Float(f64),
    /// A boolean.
    Bool(bool),
    /// A calendar date.
    Date(Date),
    /// A wall-clock date and time.
    DateTime(DateTime),
}

/// Builds a row of [`Cell`]s from values that convert into cells:
///
/// ```
/// use crenspire_excel::cells;
///
/// let row = cells!["Ada", 36, 1_250.5];
/// assert_eq!(row.len(), 3);
/// ```
#[macro_export]
macro_rules! cells {
    ($($value:expr),* $(,)?) => {
        ::std::vec![$($crate::Cell::from($value)),*]
    };
}

impl Cell {
    /// Whether the cell is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// The cell as CSV text. Dates are written as `2026-12-15`, and date-times as
    /// `2026-12-15 09:30:00`.
    pub(crate) fn to_text(&self) -> Cow<'_, str> {
        match self {
            Self::Empty => Cow::Borrowed(""),
            Self::String(text) => Cow::Borrowed(text),
            Self::Int(number) => Cow::Owned(number.to_string()),
            Self::UInt(number) => Cow::Owned(number.to_string()),
            Self::Float(number) => Cow::Owned(number.to_string()),
            Self::Bool(value) => Cow::Borrowed(if *value { "true" } else { "false" }),
            Self::Date(date) => Cow::Owned(date_text(i64::from(date.year()), date.month(), date.day())),
            Self::DateTime(datetime) => {
                let mut text = date_text(i64::from(datetime.year()), datetime.month(), datetime.day());
                let _ = write!(
                    text,
                    " {:02}:{:02}:{:02}",
                    datetime.hour(),
                    datetime.minute(),
                    datetime.second()
                );
                Cow::Owned(text)
            }
        }
    }
}

/// A cell serializes as its value: `null`, text, a number, or a boolean. Dates and date-times
/// serialize as their CSV text.
impl serde::Serialize for Cell {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Empty => serializer.serialize_none(),
            Self::String(text) => serializer.serialize_str(text),
            Self::Int(number) => serializer.serialize_i64(*number),
            Self::UInt(number) => serializer.serialize_u64(*number),
            Self::Float(number) => serializer.serialize_f64(*number),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Date(_) | Self::DateTime(_) => serializer.serialize_str(&self.to_text()),
        }
    }
}

fn date_text(year: i64, month: i8, day: i8) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

impl From<String> for Cell {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for Cell {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<&String> for Cell {
    fn from(value: &String) -> Self {
        Self::String(value.clone())
    }
}

impl From<Cow<'_, str>> for Cell {
    fn from(value: Cow<'_, str>) -> Self {
        Self::String(value.into_owned())
    }
}

macro_rules! signed {
    ($($type:ty),*) => {$(
        impl From<$type> for Cell {
            fn from(value: $type) -> Self {
                Self::Int(i64::from(value))
            }
        }
    )*};
}

macro_rules! unsigned {
    ($($type:ty),*) => {$(
        impl From<$type> for Cell {
            fn from(value: $type) -> Self {
                Self::UInt(u64::from(value))
            }
        }
    )*};
}

signed!(i8, i16, i32, i64);
unsigned!(u8, u16, u32, u64);

impl From<isize> for Cell {
    fn from(value: isize) -> Self {
        i64::try_from(value).map_or_else(|_| Self::String(value.to_string()), Self::Int)
    }
}

impl From<usize> for Cell {
    fn from(value: usize) -> Self {
        u64::try_from(value).map_or_else(|_| Self::String(value.to_string()), Self::UInt)
    }
}

impl From<f32> for Cell {
    fn from(value: f32) -> Self {
        Self::Float(f64::from(value))
    }
}

impl From<f64> for Cell {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<bool> for Cell {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<char> for Cell {
    fn from(value: char) -> Self {
        Self::String(value.to_string())
    }
}

/// A decimal is written as a number, or as text when it doesn't fit in an `f64`.
impl From<Decimal> for Cell {
    fn from(value: Decimal) -> Self {
        Self::from(&value)
    }
}

impl From<&Decimal> for Cell {
    fn from(value: &Decimal) -> Self {
        value
            .to_f64()
            .map_or_else(|| Self::String(value.to_string()), Self::Float)
    }
}

impl From<Date> for Cell {
    fn from(value: Date) -> Self {
        Self::Date(value)
    }
}

impl From<DateTime> for Cell {
    fn from(value: DateTime) -> Self {
        Self::DateTime(value)
    }
}

/// A timestamp is written as its date and time in UTC.
impl From<Timestamp> for Cell {
    fn from(value: Timestamp) -> Self {
        Self::DateTime(Offset::UTC.to_datetime(value))
    }
}

/// A zoned date-time is written as its own wall-clock date and time.
impl From<ZonedDateTime> for Cell {
    fn from(value: ZonedDateTime) -> Self {
        Self::DateTime(value.datetime())
    }
}

impl From<&ZonedDateTime> for Cell {
    fn from(value: &ZonedDateTime) -> Self {
        Self::DateTime(value.datetime())
    }
}

/// `None` is an empty cell.
impl<T: Into<Self>> From<Option<T>> for Cell {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Empty, Into::into)
    }
}

/// A JSON value: `null` is empty, booleans, numbers, and strings are themselves, and arrays and
/// objects are written as JSON text.
impl From<serde_json::Value> for Cell {
    fn from(value: serde_json::Value) -> Self {
        use serde_json::Value;

        match value {
            Value::Null => Self::Empty,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    Self::Int(int)
                } else if let Some(uint) = number.as_u64() {
                    Self::UInt(uint)
                } else {
                    number
                        .as_f64()
                        .map_or_else(|| Self::String(number.to_string()), Self::Float)
                }
            }
            Value::String(text) => Self::String(text),
            other => Self::String(other.to_string()),
        }
    }
}

/// Days from 1970-01-01 to the given civil date in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;

    era * 146_097 + day_of_era - 719_468
}

/// The civil date that is `days` days after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);

    (year, month, day)
}

/// Days from 1970-01-01 back to 1899-12-30, day zero of Excel's 1900 date system as counted from
/// 1900-03-01 onwards. Excel's 1900 leap-year bug makes earlier dates off by one.
const EXCEL_EPOCH_DAYS: i64 = -25_569;

const SECONDS_PER_DAY: f64 = 86_400.0;

/// The Excel serial number of a date.
pub(crate) fn date_serial(date: Date) -> f64 {
    let days = days_from_civil(i64::from(date.year()), i64::from(date.month()), i64::from(date.day()));

    (days - EXCEL_EPOCH_DAYS) as f64
}

/// The Excel serial number of a wall-clock date and time.
pub(crate) fn datetime_serial(datetime: DateTime) -> f64 {
    let days = date_serial(datetime.date());
    let seconds = f64::from(i32::from(datetime.hour()) * 3_600 + i32::from(datetime.minute()) * 60)
        + f64::from(datetime.second())
        + f64::from(datetime.subsec_nanosecond()) / 1e9;

    days + seconds / SECONDS_PER_DAY
}

/// The text of the date and time that the Excel serial number `serial` stands for, to the
/// nearest second: `2026-12-15` for a whole day, and `2026-12-15 09:30:00` otherwise. Returns
/// `None` for serial numbers outside Excel's range of dates.
pub(crate) fn serial_text(serial: f64) -> Option<String> {
    if !serial.is_finite() || !(0.0..2_958_466.0).contains(&serial) {
        return None;
    }
    let total = (serial * SECONDS_PER_DAY).round() as i64;
    let days = total.div_euclid(86_400);
    let seconds = total.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days + EXCEL_EPOCH_DAYS);
    let mut text = format!("{year:04}-{month:02}-{day:02}");
    if seconds != 0 {
        let _ = write!(
            text,
            " {:02}:{:02}:{:02}",
            seconds / 3_600,
            seconds % 3_600 / 60,
            seconds % 60
        );
    }

    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::time::civil;

    #[test]
    fn dates_round_trip_through_serial_numbers() {
        assert!((date_serial(civil::date(1900, 3, 1)) - 61.0).abs() < f64::EPSILON);
        assert!((date_serial(civil::date(2026, 1, 1)) - 46_023.0).abs() < f64::EPSILON);
        assert_eq!(serial_text(46_023.0).as_deref(), Some("2026-01-01"));
        assert_eq!(serial_text(46_023.5).as_deref(), Some("2026-01-01 12:00:00"));
        assert_eq!(serial_text(-1.0), None);
    }

    #[test]
    fn cells_write_their_text() {
        assert_eq!(Cell::from(20.0).to_text(), "20");
        assert_eq!(Cell::from(10.5).to_text(), "10.5");
        assert_eq!(Cell::from(civil::date(2026, 2, 3)).to_text(), "2026-02-03");
        assert_eq!(
            Cell::from(civil::date(2026, 2, 3).at(9, 5, 0, 0)).to_text(),
            "2026-02-03 09:05:00"
        );
        assert_eq!(Cell::from(None::<i64>), Cell::Empty);
    }
}
