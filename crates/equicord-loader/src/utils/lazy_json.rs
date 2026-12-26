// Splits a large JSON object into its fields without parsing them, so that only
// the fields someone reads are paid for. A session is several megabytes, and most
// readers want one or two short fields of it.

use std::collections::BTreeMap;
use std::ops::{Deref, Range};
use std::sync::{Arc, OnceLock};

use serde_json::value::RawValue;

const SHORT_FIELD: usize = 256;
const SPLIT_LIST: usize = 64 << 10;
const SPLIT_ITEM: usize = 4 << 10;

pub struct LongField {
    pub key: String,
    /// Bytes of the whole text, not of the object the field is in.
    pub span: Range<usize>,
    items: OnceLock<Option<Vec<Arc<LazyObject>>>>,
}

pub struct LazyObject {
    text: Arc<str>,
    /// The short fields as a JSON object of their own.
    pub short: String,
    pub long: Vec<LongField>,
}

impl LazyObject {
    pub fn new(text: Arc<str>) -> Option<Self> {
        let whole = 0..text.len();
        Self::within(text, whole)
    }

    fn within(text: Arc<str>, span: Range<usize>) -> Option<Self> {
        // A repeated key takes its last value, like JSON.parse does.
        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(text.get(span)?).ok()?;
        let mut short = String::from("{");
        let mut long: Vec<LongField> = Vec::new();
        for (key, raw) in fields {
            if raw.get().len() > SHORT_FIELD {
                let start = raw.get().as_ptr() as usize - text.as_ptr() as usize;
                long.push(LongField {
                    key,
                    span: start..start + raw.get().len(),
                    items: OnceLock::new(),
                });
                continue;
            }
            if short.len() > 1 {
                short.push(',');
            }
            short.push_str(&serde_json::to_string(&key).ok()?);
            short.push(':');
            short.push_str(raw.get());
        }
        short.push('}');
        Some(LazyObject { text, short, long })
    }

    pub fn field(&self, key: &str) -> Option<&LongField> {
        self.long.iter().find(|field| field.key == key)
    }

    pub fn json(&self, field: &LongField) -> &str {
        &self.text[field.span.clone()]
    }

    /// The same for all objects split from one text, while one of them is alive.
    pub fn text_id(&self) -> usize {
        self.text.as_ptr() as usize
    }

    /// The entries of a long list of large objects, each split on its own.
    pub fn items<'a>(&self, field: &'a LongField) -> Option<&'a [Arc<LazyObject>]> {
        let split = || {
            let json = self.json(field);
            if json.len() < SPLIT_LIST || !json.starts_with('[') {
                return None;
            }
            let items: Vec<&RawValue> = serde_json::from_str(json).ok()?;
            if json.len() / items.len().max(1) < SPLIT_ITEM {
                return None;
            }
            items
                .into_iter()
                .map(|item| {
                    let start = item.get().as_ptr() as usize - self.text.as_ptr() as usize;
                    Self::within(self.text.clone(), start..start + item.get().len()).map(Arc::new)
                })
                .collect()
        };
        field.items.get_or_init(split).as_deref()
    }
}

/// JSON text that is split once, when someone first asks for its fields. Clones share the split.
#[derive(Clone)]
pub struct LazyText {
    text: Arc<str>,
    split: Arc<OnceLock<Option<Arc<LazyObject>>>>,
}

impl LazyText {
    pub fn object(&self) -> Option<Arc<LazyObject>> {
        self.split
            .get_or_init(|| LazyObject::new(self.text.clone()).map(Arc::new))
            .clone()
    }
}

impl From<Box<str>> for LazyText {
    fn from(text: Box<str>) -> Self {
        LazyText {
            text: text.into(),
            split: Arc::default(),
        }
    }
}

impl Deref for LazyText {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_fields_are_left_out_of_the_short_object_and_keep_their_text() {
        let long = "x".repeat(SHORT_FIELD);
        let text = format!(r#"{{"id":"1","list":["{long}"],"name":"a\"b","none":null}}"#);
        let object = LazyObject::new(text.into()).unwrap();
        assert_eq!(object.short, r#"{"id":"1","name":"a\"b","none":null}"#);
        let list = object.field("list").unwrap();
        assert_eq!(object.json(list), format!(r#"["{long}"]"#));
        assert!(object.field("id").is_none());
        assert!(object.items(list).is_none());
    }

    #[test]
    fn a_repeated_key_takes_its_last_value() {
        let long = "x".repeat(SHORT_FIELD);
        let object = LazyObject::new(format!(r#"{{"a":"{long}","a":1}}"#).into()).unwrap();
        assert_eq!(object.short, r#"{"a":1}"#);
        assert!(object.long.is_empty());
    }

    #[test]
    fn a_list_of_large_objects_is_split_and_its_spans_count_from_the_start_of_the_text() {
        let long = "y".repeat(SPLIT_LIST);
        let text: Arc<str> = format!(r#"{{"guilds":[{{"id":"1","roles":"{long}"}},{{"id":"2"}}]}}"#).into();
        let object = LazyObject::new(text.clone()).unwrap();
        let guilds = object.items(object.field("guilds").unwrap()).unwrap();
        assert_eq!(guilds.len(), 2);
        assert_eq!(guilds[0].short, r#"{"id":"1"}"#);
        assert_eq!(guilds[1].short, r#"{"id":"2"}"#);
        let roles = guilds[0].field("roles").unwrap();
        assert_eq!(text[roles.span.clone()], format!("\"{long}\""));
    }

    #[test]
    fn text_that_is_no_object_is_not_split() {
        for text in ["[]", "null", "{", r#"{"a":1} x"#] {
            assert!(LazyObject::new(text.into()).is_none(), "{text}");
        }
    }
}
