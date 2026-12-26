//! Estimates what reading a JSON file will take before it is read.
//!
//! Known fields end up in compact records, whose number is limited. Unknown ones
//! are kept as generic values, and a file of many small ones takes up to 140
//! times its size: `{"":0}` is 6 bytes, and a map in memory about 900. The first
//! pass here reads everything once, stores nothing, and stops at the limit.

use std::{cell::Cell, fmt};

use serde::{
    Deserializer,
    de::{DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor},
};

/// Most memory that unknown fields may take, in bytes. Enough for ten additional
/// fields in every record of a workspace with 100,000 files.
pub const MAX_UNKNOWN: u64 = 512 << 20;

// Measured peaks, with the buffers that `serde` fills on the way.
const VALUE: u64 = 64;
const LIST: u64 = 256;
const MAP: u64 = 800;

/// What is expected at some place of a file.
pub enum Shape {
    /// Takes no more memory than its text.
    Plain,
    /// Kept as a generic value.
    Unknown,
    /// A map with these fields. Others are unknown.
    Record(&'static [(&'static str, Shape)]),
    /// A list of at most this many.
    List(usize, &'static Shape),
}

/// Whether text may be read into memory. Damage is not looked for: whoever reads
/// it afterwards finds the same and can say what it is.
pub fn is_bearable(text: &[u8], shape: &Shape) -> bool {
    let scale = Scale {
        left: Cell::new(MAX_UNKNOWN),
        exceeded: Cell::new(false),
    };
    let mut reader = serde_json::Deserializer::from_slice(text);
    let _ = Weigh(&scale, shape).deserialize(&mut reader);
    !scale.exceeded.get()
}

struct Scale {
    left: Cell<u64>,
    exceeded: Cell<bool>,
}

impl Scale {
    fn add<E: Error>(&self, bytes: u64) -> Result<(), E> {
        match self.left.get().checked_sub(bytes) {
            Some(left) => {
                self.left.set(left);
                Ok(())
            }
            None => self.refuse(),
        }
    }

    fn refuse<T, E: Error>(&self) -> Result<T, E> {
        self.exceeded.set(true);
        Err(E::custom("too large"))
    }
}

#[derive(Clone, Copy)]
struct Weigh<'a>(&'a Scale, &'a Shape);

impl<'de> DeserializeSeed<'de> for Weigh<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        match self.1 {
            Shape::Plain => deserializer.deserialize_ignored_any(IgnoredAny).map(|_| ()),
            _ => deserializer.deserialize_any(self),
        }
    }
}

impl Weigh<'_> {
    fn is_unknown(&self) -> bool {
        matches!(self.1, Shape::Unknown)
    }

    fn scalar<E: Error>(&self, text: usize) -> Result<(), E> {
        // The text may be there twice for a moment.
        match self.is_unknown() {
            true => self.0.add(VALUE + 2 * text as u64),
            false => Ok(()),
        }
    }
}

impl<'de> Visitor<'de> for Weigh<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: Error>(self, _: bool) -> Result<(), E> {
        self.scalar(0)
    }

    fn visit_i64<E: Error>(self, _: i64) -> Result<(), E> {
        self.scalar(0)
    }

    fn visit_u64<E: Error>(self, _: u64) -> Result<(), E> {
        self.scalar(0)
    }

    fn visit_f64<E: Error>(self, _: f64) -> Result<(), E> {
        self.scalar(0)
    }

    fn visit_unit<E: Error>(self) -> Result<(), E> {
        self.scalar(0)
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<(), E> {
        self.scalar(text.len())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<(), A::Error> {
        let (most, shape) = match self.1 {
            Shape::List(most, shape) => (*most, *shape),
            _ => (usize::MAX, &Shape::Unknown),
        };
        if self.is_unknown() {
            self.0.add(LIST)?;
        }
        let mut count = 0;
        while list.next_element_seed(Weigh(self.0, shape))?.is_some() {
            count += 1;
            if count > most {
                return self.0.refuse();
            }
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let fields = match self.1 {
            Shape::Record(fields) => *fields,
            _ => &[],
        };
        let mut is_generic = self.is_unknown();
        if is_generic {
            self.0.add(MAP)?;
        }
        while let Some((shape, length)) = map.next_key_seed(Name(fields))? {
            if matches!(shape, Shape::Unknown) {
                // The first unknown field of a record needs a map to be in.
                if !std::mem::replace(&mut is_generic, true) {
                    self.0.add(MAP)?;
                }
                self.0.add(VALUE + 2 * length as u64)?;
            }
            map.next_value_seed(Weigh(self.0, shape))?;
        }
        Ok(())
    }
}

/// Finds out what to expect after a name, and how long it is.
struct Name(&'static [(&'static str, Shape)]);

impl<'de> DeserializeSeed<'de> for Name {
    type Value = (&'static Shape, usize);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for Name {
    type Value = (&'static Shape, usize);

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a name")
    }

    fn visit_str<E: Error>(self, name: &str) -> Result<Self::Value, E> {
        let known = self.0.iter().find(|field| field.0 == name);
        Ok((known.map_or(&Shape::Unknown, |field| &field.1), name.len()))
    }
}
