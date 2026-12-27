//! JSON that every reader reads alike.
//!
//! An engine matches the names of fields whatever their case, and joins or
//! replaces a field that comes twice. What says one thing here and another
//! there is refused.

use std::fmt;

use serde_json::{Map, Value};

pub(super) fn read(bytes: &[u8]) -> Result<Value, String> {
    let read = serde_json::from_slice::<Strict>(bytes);
    read.map(|strict| strict.0)
        .map_err(|error| format!("it does not describe its image: {error}"))
}

struct Strict(Value);

impl<'de> serde::Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        from.deserialize_any(Reader)
    }
}

struct Reader;

impl<'de> serde::de::Visitor<'de> for Reader {
    type Value = Strict;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Strict, E> {
        Ok(Strict(value.into()))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Strict, E> {
        Ok(Strict(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Strict, E> {
        Ok(Strict(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Strict, E> {
        Ok(Strict(value.into()))
    }

    fn visit_str<E>(self, value: &str) -> Result<Strict, E> {
        Ok(Strict(value.into()))
    }

    fn visit_unit<E>(self) -> Result<Strict, E> {
        Ok(Strict(Value::Null))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut list: A) -> Result<Strict, A::Error> {
        let mut read = Vec::new();
        while let Some(Strict(value)) = list.next_element()? {
            read.push(value);
        }
        Ok(Strict(read.into()))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut fields: A) -> Result<Strict, A::Error> {
        let mut read = Map::new();
        while let Some((name, Strict(value))) = fields.next_entry::<String, Strict>()? {
            let is_plain = name.is_ascii() && !read.keys().any(|k| k.eq_ignore_ascii_case(&name));
            if !is_plain {
                return Err(serde::de::Error::custom(format!("{name:?} is not clear")));
            }
            read.insert(name, value);
        }
        Ok(Strict(read.into()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn what_can_be_read_in_two_ways_is_refused() {
        let plain = r#"[{"Config":"a","n":[1,-2,0.5,true,null]}]"#;
        assert_eq!(read(plain.as_bytes()).unwrap()[0]["Config"], "a");
        for twice in [
            r#"{"Config":"a","Config":"b"}"#,
            r#"{"Config":"a","config":"b"}"#,
            r#"{"in":{"Tags":[],"TAGS":[]}}"#,
            // Go takes the long s for an s.
            "{\"Tag\u{17f}\":\"b\"}",
            r#"{"Config":"a"} {"Config":"b"}"#,
        ] {
            assert!(read(twice.as_bytes()).is_err(), "{twice}");
        }
    }
}
