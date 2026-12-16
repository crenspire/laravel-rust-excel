//! Deserializing imported rows into `serde` types.

use std::fmt;
use std::str::FromStr;

use serde::de::value::StringDeserializer;
use serde::de::{self, DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess, Visitor};
use serde::forward_to_deserialize_any;

use crate::read::{Row, normalize};

/// Why a row's cell didn't fit its field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodeError {
    /// The field's snake_case key, when known.
    pub(crate) column: Option<String>,
    /// A message for the user.
    pub(crate) message: String,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DecodeError {}

impl de::Error for DecodeError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self {
            column: None,
            message: message.to_string(),
        }
    }

    fn missing_field(field: &'static str) -> Self {
        let key = normalize(field);
        Self {
            message: format!("The {} column is missing.", label(&key)),
            column: Some(key),
        }
    }
}

/// A snake_case key as words: `order_number` becomes `order number`.
pub(crate) fn label(key: &str) -> String {
    key.replace('_', " ")
}

/// Deserializes a row into `R`: a struct, whose fields take the cells under the headings their
/// names (or `#[serde(rename)]`) give, matched regardless of case and punctuation, or a map of
/// each row's cells.
pub(crate) fn from_row<R: DeserializeOwned>(row: &Row) -> Result<R, DecodeError> {
    R::deserialize(RowDeserializer { row })
}

struct RowDeserializer<'a> {
    row: &'a Row,
}

impl<'de> de::Deserializer<'de> for RowDeserializer<'_> {
    type Error = DecodeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let entries = self
            .row
            .iter()
            .map(|(key, cell)| Entry {
                name: key.to_owned(),
                column: key.to_owned(),
                cell: cell.to_owned(),
            })
            .collect();

        visitor.visit_map(Entries::new(entries))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let entries = fields
            .iter()
            .filter_map(|field| {
                let key = normalize(field);
                let cell = self
                    .row
                    .iter()
                    .find(|(heading, _)| heading == field)
                    .or_else(|| self.row.iter().find(|(heading, _)| normalize(heading) == key))?
                    .1;

                Some(Entry {
                    name: (*field).to_owned(),
                    column: key,
                    cell: cell.to_owned(),
                })
            })
            .collect();

        visitor.visit_map(Entries::new(entries))
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map enum identifier ignored_any
    }
}

struct Entry {
    /// The key serde matches against the field names.
    name: String,
    /// The snake_case column the errors name.
    column: String,
    cell: String,
}

struct Entries {
    entries: std::vec::IntoIter<Entry>,
    current: Option<Entry>,
}

impl Entries {
    fn new(entries: Vec<Entry>) -> Self {
        Self {
            entries: entries.into_iter(),
            current: None,
        }
    }
}

impl<'de> MapAccess<'de> for Entries {
    type Error = DecodeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        let Some(entry) = self.entries.next() else {
            return Ok(None);
        };
        let name: StringDeserializer<DecodeError> = entry.name.clone().into_deserializer();
        self.current = Some(entry);

        seed.deserialize(name).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        let Some(entry) = self.current.take() else {
            return Err(de::Error::custom("a value was read before its key"));
        };
        let cell = CellDeserializer {
            cell: &entry.cell,
            column: &entry.column,
        };

        seed.deserialize(cell).map_err(|mut error| {
            if error.column.is_none() {
                error.message = format!("The {} column isn't valid.", label(&entry.column));
                error.column = Some(entry.column.clone());
            }
            error
        })
    }
}

/// Deserializes one cell, parsing it into the type the field asks for.
struct CellDeserializer<'a> {
    cell: &'a str,
    column: &'a str,
}

impl CellDeserializer<'_> {
    fn invalid(&self, message: &str) -> DecodeError {
        DecodeError {
            column: Some(self.column.to_owned()),
            message: message.replace("{}", &label(self.column)),
        }
    }

    fn whole<T: FromStr + TryFrom<i64>>(&self) -> Result<T, DecodeError> {
        let invalid = || self.invalid("The {} column must be a whole number.");
        if self.cell.is_empty() {
            return T::try_from(0).map_err(|_| invalid());
        }
        if let Ok(number) = self.cell.parse::<T>() {
            return Ok(number);
        }
        // Spreadsheets often store whole numbers as 3.0...
        let number = whole_float(self.cell).ok_or_else(invalid)?;

        T::try_from(number).map_err(|_| invalid())
    }

    fn natural<T: FromStr + TryFrom<u64>>(&self) -> Result<T, DecodeError> {
        let invalid = || self.invalid("The {} column must be a whole number of at least 0.");
        if self.cell.is_empty() {
            return T::try_from(0).map_err(|_| invalid());
        }
        if let Ok(number) = self.cell.parse::<T>() {
            return Ok(number);
        }
        let number = whole_float(self.cell)
            .and_then(|number| u64::try_from(number).ok())
            .ok_or_else(invalid)?;

        T::try_from(number).map_err(|_| invalid())
    }

    fn float(&self) -> Result<f64, DecodeError> {
        if self.cell.is_empty() {
            return Ok(0.0);
        }
        // 1,234.50 as Excel formats it...
        let text = if self.cell.contains('.') {
            self.cell.replace(',', "")
        } else {
            self.cell.to_owned()
        };

        text.parse()
            .map_err(|_| self.invalid("The {} column must be a number."))
    }

    fn boolean(&self) -> Result<bool, DecodeError> {
        match self.cell.to_ascii_lowercase().as_str() {
            "" | "0" | "false" | "no" | "n" | "off" => Ok(false),
            "1" | "true" | "yes" | "y" | "on" => Ok(true),
            _ => Err(self.invalid("The {} column must be true or false.")),
        }
    }
}

/// A whole number written as a float, such as `3.0`.
fn whole_float(text: &str) -> Option<i64> {
    let number: f64 = text.parse().ok()?;
    let fits = number.is_finite() && number.fract() == 0.0 && number >= i64::MIN as f64 && number < i64::MAX as f64;

    fits.then_some(number as i64)
}

macro_rules! whole {
    ($($method:ident => $visit:ident: $type:ty),* $(,)?) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.$visit(self.whole::<$type>()?)
        }
    )*};
}

macro_rules! natural {
    ($($method:ident => $visit:ident: $type:ty),* $(,)?) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.$visit(self.natural::<$type>()?)
        }
    )*};
}

impl<'de> de::Deserializer<'de> for CellDeserializer<'_> {
    type Error = DecodeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_str(self.cell)
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_bool(self.boolean()?)
    }

    whole! {
        deserialize_i8 => visit_i8: i8,
        deserialize_i16 => visit_i16: i16,
        deserialize_i32 => visit_i32: i32,
        deserialize_i64 => visit_i64: i64,
        deserialize_i128 => visit_i128: i128,
    }

    natural! {
        deserialize_u8 => visit_u8: u8,
        deserialize_u16 => visit_u16: u16,
        deserialize_u32 => visit_u32: u32,
        deserialize_u64 => visit_u64: u64,
        deserialize_u128 => visit_u128: u128,
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_f32(self.float()? as f32)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_f64(self.float()?)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let mut characters = self.cell.chars();
        match (characters.next(), characters.next()) {
            (Some(character), None) => visitor.visit_char(character),
            _ => Err(self.invalid("The {} column must be a single character.")),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_str(self.cell)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_string(self.cell.to_owned())
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_bytes(self.cell.as_bytes())
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_byte_buf(self.cell.as_bytes().to_vec())
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.cell.is_empty() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let column = self.column;
        visitor
            .visit_enum(IntoDeserializer::<DecodeError>::into_deserializer(self.cell))
            .map_err(|_| DecodeError {
                column: Some(column.to_owned()),
                message: format!("The selected {} is invalid.", label(column)),
            })
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        seq tuple tuple_struct map struct identifier
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Order {
        #[serde(rename = "Order Number")]
        number: String,
        quantity: u32,
        total: f64,
        paid: bool,
        note: Option<String>,
    }

    fn row(cells: &[(&str, &str)]) -> Row {
        Row::new(2, cells.iter().copied())
    }

    #[test]
    fn rows_fill_structs_by_heading() {
        let order: Order = from_row(&row(&[
            ("order_number", "A-1"),
            ("quantity", "3.0"),
            ("total", "1,234.50"),
            ("paid", "Yes"),
            ("note", ""),
        ]))
        .unwrap();

        assert_eq!(
            order,
            Order {
                number: "A-1".to_owned(),
                quantity: 3,
                total: 1_234.5,
                paid: true,
                note: None,
            }
        );
    }

    #[test]
    fn cells_that_dont_parse_name_their_column() {
        let error = from_row::<Order>(&row(&[
            ("order_number", "A-1"),
            ("quantity", "many"),
            ("total", "1"),
            ("paid", "no"),
        ]))
        .unwrap_err();

        assert_eq!(error.column.as_deref(), Some("quantity"));
        assert_eq!(
            error.message,
            "The quantity column must be a whole number of at least 0."
        );
    }

    #[test]
    fn missing_columns_are_reported() {
        let error = from_row::<Order>(&row(&[("order_number", "A-1")])).unwrap_err();

        assert_eq!(error.column.as_deref(), Some("quantity"));
    }

    #[test]
    fn rows_fill_maps() {
        let map: BTreeMap<String, String> = from_row(&row(&[("name", "Ada"), ("email", "ada@example.com")])).unwrap();

        assert_eq!(map["email"], "ada@example.com");
    }
}
