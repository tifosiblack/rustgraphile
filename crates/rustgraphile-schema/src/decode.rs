//! Decodes a statement's JSON into GraphQL values, sharing the object keys.
//!
//! Every row of a list repeats the keys of its selection. `Value`'s own decoder allocates a name for
//! each key of each row; this one allocates each name once and shares it between the rows.

use std::fmt;

use async_graphql::indexmap::IndexMap;
use async_graphql::{Name, Value};
use serde::de::{Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

/// A `Value` decoded with shared keys.
pub(crate) struct Decoded(pub(crate) Value);

impl<'de> Deserialize<'de> for Decoded {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ValueSeed(&mut Names::default())
            .deserialize(deserializer)
            .map(Decoded)
    }
}

/// The names seen so far, in the order they came.
#[derive(Default)]
struct Names {
    seen: Vec<Name>,
    /// Where the next key is expected, as rows repeat their keys in the same order.
    next: usize,
}

impl Names {
    /// Selections have few keys. Past this many, they come from JSON columns with keys of their own,
    /// and searching the list would cost more than the allocation it saves.
    const MAX: usize = 64;

    fn get(&mut self, key: &str) -> Name {
        let index = match self.seen.get(self.next) {
            Some(name) if name == key => Some(self.next),
            _ => self.seen.iter().position(|name| name == key),
        };
        match index {
            Some(index) => {
                self.next = index + 1;
                self.seen[index].clone()
            }
            None => {
                let name = Name::new(key);
                if self.seen.len() < Self::MAX {
                    self.seen.push(name.clone());
                    self.next = self.seen.len();
                }
                name
            }
        }
    }
}

struct NameSeed<'n>(&'n mut Names);

impl<'de> DeserializeSeed<'de> for NameSeed<'_> {
    type Value = Name;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Name, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for NameSeed<'_> {
    type Value = Name;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object key")
    }

    fn visit_str<E>(self, key: &str) -> Result<Name, E> {
        Ok(self.0.get(key))
    }
}

struct ValueSeed<'n>(&'n mut Names);

impl<'de> DeserializeSeed<'de> for ValueSeed<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ValueSeed<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Boolean(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut list = Vec::new();
        while let Some(item) = items.next_element_seed(ValueSeed(self.0))? {
            list.push(item);
        }
        Ok(Value::List(list))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut map = IndexMap::new();
        while let Some(key) = entries.next_key_seed(NameSeed(self.0))? {
            map.insert(key, entries.next_value_seed(ValueSeed(self.0))?);
        }
        Ok(Value::Object(map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(json: &str) -> Value {
        serde_json::from_str::<Decoded>(json).expect("valid JSON").0
    }

    #[test]
    fn decodes_as_the_generic_decoder_does() {
        let wide: serde_json::Map<String, serde_json::Value> =
            (0..200).map(|i| (format!("k{i}"), i.into())).collect();
        for json in [
            "null",
            "[true, false, null, -3, 18446744073709551615, 1.5, 1e300, \"a\\u00e9\\n\\\"b\"]",
            r#"[{"a": 1, "b": {"a": 2}}, {"b": null, "a": 3}, {}, {"c": [], "a": {}}]"#,
            r#"{"a": 1, "b": 2, "a": 3}"#,
            r#"{"needs \"escaping\"": 1, "\u00e9": 2, "": 3}"#,
            &serde_json::json!([wide, { "k150": 1, "k0": 2 }, wide]).to_string(),
        ] {
            let expected: Value = serde_json::from_str(json).expect("valid JSON");
            assert_eq!(decode(json), expected, "{json}");
        }
        assert!(serde_json::from_str::<Decoded>("{\"a\": ").is_err());
    }

    #[test]
    fn rows_share_their_keys() {
        let Value::List(rows) = decode(r#"[{"id": 1, "name": "a"}, {"id": 2, "name": "b"}]"#)
        else {
            panic!("a list");
        };
        let keys: Vec<Vec<*const u8>> = rows
            .iter()
            .map(|row| match row {
                Value::Object(row) => row.keys().map(|key| key.as_str().as_ptr()).collect(),
                _ => panic!("an object"),
            })
            .collect();
        assert_eq!(keys[0], keys[1]);
    }
}
