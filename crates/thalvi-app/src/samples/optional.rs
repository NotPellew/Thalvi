//! Finds the optional fields that samples never leave out or never fill in, at any depth, from what serde is asked
//! to write. It sees each type as it is sent, private ones too, so no field can go unsampled unnoticed.

use std::collections::BTreeMap;
use std::fmt::{Display, Error};

use serde::Serialize;
use serde::ser::{Impossible, SerializeMap, SerializeSeq, SerializeStruct, Serializer};

/// How a value was written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Written {
    Absent,
    Present,
    /// Present, in a field that can also be absent.
    Optional,
}

/// How each field was written, by the type's name and all its fields: that tells the variants of a tagged enum apart.
type Seen = BTreeMap<(&'static str, Vec<&'static str>), Vec<Vec<Written>>>;

/// The optional fields in `samples` that are always absent or never absent.
pub fn one_sided<T: Serialize>(samples: &[T]) -> Vec<String> {
    let mut seen = Seen::new();
    for sample in samples {
        sample.serialize(Fields(&mut seen)).unwrap();
    }
    let mut found = Vec::new();
    for ((name, fields), rows) in seen {
        for (at, field) in fields.iter().enumerate() {
            let written = |how| rows.iter().any(|row| row[at] == how);
            let present = written(Written::Present) || written(Written::Optional);
            if !present {
                found.push(format!("{name}.{field} is never filled in"));
            } else if written(Written::Optional) && !written(Written::Absent) {
                found.push(format!("{name}.{field} is never left out"));
            }
        }
    }
    found
}

/// Records the fields of every struct written to it.
struct Fields<'a>(&'a mut Seen);

macro_rules! plain {
    ($($method:ident: $type:ty),+ $(,)?) => {
        $(fn $method(self, _: $type) -> Result<Written, Error> {
            Ok(Written::Present)
        })+
    };
}

impl<'a> Serializer for Fields<'a> {
    type Ok = Written;
    type Error = Error;
    type SerializeSeq = Self;
    type SerializeMap = Self;
    type SerializeStruct = Struct<'a>;
    type SerializeTuple = Impossible<Written, Error>;
    type SerializeTupleStruct = Impossible<Written, Error>;
    type SerializeTupleVariant = Impossible<Written, Error>;
    type SerializeStructVariant = Impossible<Written, Error>;

    plain! {
        serialize_bool: bool,
        serialize_i8: i8,
        serialize_i16: i16,
        serialize_i32: i32,
        serialize_i64: i64,
        serialize_u8: u8,
        serialize_u16: u16,
        serialize_u32: u32,
        serialize_u64: u64,
        serialize_f32: f32,
        serialize_f64: f64,
        serialize_char: char,
        serialize_str: &str,
        serialize_bytes: &[u8],
        serialize_unit_struct: &'static str,
    }

    fn collect_str<T: Display + ?Sized>(self, _: &T) -> Result<Written, Error> {
        Ok(Written::Present)
    }

    fn serialize_unit(self) -> Result<Written, Error> {
        Ok(Written::Absent)
    }

    fn serialize_none(self) -> Result<Written, Error> {
        Ok(Written::Absent)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Written, Error> {
        value.serialize(self).map(|_| Written::Optional)
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<Written, Error> {
        Ok(Written::Present)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Written, Error> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        value: &T,
    ) -> Result<Written, Error> {
        value.serialize(self)
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self, Error> {
        Ok(self)
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self, Error> {
        Ok(self)
    }

    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Struct<'a>, Error> {
        Ok(Struct {
            seen: self.0,
            name,
            fields: Vec::new(),
            row: Vec::new(),
        })
    }

    // No message has these forms; one that does fails the test here.
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Error> {
        Err(Error)
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        Err(Error)
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        Err(Error)
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        Err(Error)
    }
}

impl SerializeSeq for Fields<'_> {
    type Ok = Written;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        value.serialize(Fields(self.0)).map(drop)
    }

    fn end(self) -> Result<Written, Error> {
        Ok(Written::Present)
    }
}

impl SerializeMap for Fields<'_> {
    type Ok = Written;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, _: &T) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        value.serialize(Fields(self.0)).map(drop)
    }

    fn end(self) -> Result<Written, Error> {
        Ok(Written::Present)
    }
}

/// One struct being written.
struct Struct<'a> {
    seen: &'a mut Seen,
    name: &'static str,
    fields: Vec<&'static str>,
    row: Vec<Written>,
}

impl SerializeStruct for Struct<'_> {
    type Ok = Written;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        field: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        let written = value.serialize(Fields(self.seen))?;
        self.fields.push(field);
        self.row.push(written);
        Ok(())
    }

    fn skip_field(&mut self, field: &'static str) -> Result<(), Error> {
        self.fields.push(field);
        self.row.push(Written::Absent);
        Ok(())
    }

    fn end(self) -> Result<Written, Error> {
        let rows = self.seen.entry((self.name, self.fields)).or_default();
        rows.push(self.row);
        Ok(Written::Present)
    }
}
