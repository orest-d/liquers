//! `SimpleValue`: the base side of `liquers-lib`'s value type.
//!
//! [`SimpleValue`] holds the same data as `liquers-core`'s `Value` (scalars, text, arrays,
//! objects, bytes, metadata, asset info, recipes, command metadata, queries, keys, pipelines), in
//! struct variants, with the same type identifiers, conversions and JSON forms. It is the `Base`
//! of `liquers_lib::value::Value`, whose `Extended` side holds the richer values.
//!
//! # Main components
//!
//! - [`SimpleValue`] and its `ValueInterface` and `DefaultValueSerializer` implementations.
//!
//! # Where it is used
//!
//! - `liquers_lib::value::Value` (`CombinedValue<SimpleValue, ExtValue>`), and so every command of
//!   this crate.
//!
//! # Related concepts
//!
//! - `liquers_core::value::Value`: the core value type this one mirrors.
//! - [`crate::value::extended`]: how `SimpleValue` combines with the extension.
//!
//! # Examples
//!
//! ```
//! use liquers_core::value::ValueInterface;
//! use liquers_lib::value::SimpleValue;
//! let recipe = SimpleValue::from_recipe(liquers_core::recipes::Recipe::default());
//! assert_eq!(recipe.identifier(), "Recipe");
//! assert!(recipe.try_into_json_value().is_ok()); // the same JSON form as core's `Value`
//! ```
//!
//! - [Tests](https://github.com/orest-d/liquers/blob/main/liquers-lib/tests/value_type_system.rs):
//!   identifiers and type descriptions.

use serde::{Deserialize, Serialize};
use serde_json;
use serde_yaml;

use liquers_core::{
    command_metadata::CommandMetadata,
    error::ErrorType,
    metadata::{AssetInfo, MetadataRecord},
    query::{Key, Query},
    recipes::Recipe,
    value::{DefaultValueSerializer, ValueInterface},
};

use liquers_core::error::Error;
use std::{borrow::Cow, collections::BTreeMap, convert::TryFrom, result::Result, sync::Arc};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SimpleValue {
    None {},
    Bool {
        value: bool,
    },
    I32 {
        value: i32,
    },
    I64 {
        value: i64,
    },
    F64 {
        // Tagged, so a non-finite float is written as a `json_f64` token and read back losslessly
        // at any depth; `null` (an earlier writer's form) reads as NaN.
        #[serde(with = "liquers_core::value::json_f64")]
        value: f64,
    },
    Text {
        value: String,
    },
    Array {
        value: Vec<SimpleValue>,
    },
    Object {
        value: BTreeMap<String, SimpleValue>,
    },
    Bytes {
        value: Vec<u8>,
    },
    // The four large payloads are behind `Arc`, as in core's `Value`
    // (`specs/design/core-value-enum-oversized/`).
    Metadata {
        value: Arc<MetadataRecord>,
    },
    AssetInfo {
        value: Vec<AssetInfo>,
    },
    Recipe {
        value: Arc<Recipe>,
    },
    CommandMetadata {
        value: Arc<CommandMetadata>,
    },
    Query {
        value: Arc<Query>,
    },
    Key {
        value: Key,
    },
    /// A pipeline: the structured form of a query (`liquers_core::pipeline`).
    Pipeline {
        value: Arc<liquers_core::pipeline::Pipeline>,
    },
}
impl Default for SimpleValue {
    fn default() -> Self {
        SimpleValue::None {}
    }
}

impl ValueInterface for SimpleValue {
    fn data_node(value: Arc<Self>) -> liquers_core::data_node::AnyNode {
        liquers_core::data_node::AnyNode::Sync(value)
    }

    fn try_into_query(&self) -> Result<Query, Error> {
        match self {
            SimpleValue::Query { value } => Ok(value.as_ref().clone()),
            SimpleValue::Text { value: s } => liquers_core::parse::parse_query(s)
                .map_err(|e| Error::from_error(ErrorType::ParseError, e)),
            _ => Err(Error::conversion_error(self.identifier(), "Query")),
        }
    }
    fn none() -> Self {
        SimpleValue::None {}
    }
    fn is_none(&self) -> bool {
        if let SimpleValue::None {} = self {
            true
        } else {
            false
        }
    }

    fn new(txt: &str) -> Self {
        SimpleValue::Text {
            value: txt.to_owned(),
        }
    }

    fn try_into_string(&self) -> Result<String, Error> {
        match self {
            SimpleValue::None {} => Ok("None".to_owned()),
            SimpleValue::I32 { value: n } => Ok(format!("{n}")),
            SimpleValue::I64 { value: n } => Ok(format!("{n}")),
            SimpleValue::F64 { value: n } => Ok(format!("{n}")),
            SimpleValue::Text { value: t } => Ok(t.to_owned()),
            SimpleValue::Bytes { value: b } => Ok(String::from_utf8_lossy(b).to_string()),
            _ => Err(Error::conversion_error(self.identifier(), "string")),
        }
    }

    fn try_into_i32(&self) -> Result<i32, Error> {
        match self {
            SimpleValue::I32 { value: n } => Ok(*n),
            _ => Err(Error::conversion_error(self.identifier(), "i32")),
        }
    }

    fn try_into_json_value(&self) -> Result<serde_json::Value, Error> {
        match self {
            SimpleValue::None {} => Ok(serde_json::Value::Null),
            SimpleValue::Bool { value: b } => Ok(serde_json::Value::Bool(*b)),
            SimpleValue::I32 { value: n } => {
                Ok(serde_json::Value::Number(serde_json::Number::from(*n)))
            }
            SimpleValue::I64 { value: n } => {
                Ok(serde_json::Value::Number(serde_json::Number::from(*n)))
            }
            SimpleValue::F64 { value: n } => Ok(serde_json::Value::Number(
                liquers_core::value::json_f64::to_number(*n)?,
            )),
            SimpleValue::Text { value: t } => Ok(serde_json::Value::String(t.to_owned())),
            SimpleValue::Array { value: a } => {
                let mut v = Vec::new();
                for x in a {
                    v.push(x.try_into_json_value()?);
                }
                Ok(serde_json::Value::Array(v))
            }
            SimpleValue::Object { value: o } => {
                let mut m = serde_json::Map::new();
                for (k, v) in o {
                    m.insert(k.to_owned(), v.try_into_json_value()?);
                }
                Ok(serde_json::Value::Object(m))
            }
            // The same JSON forms as core's `Value`, so a recipe, a metadata record or a
            // pipeline can be read as a document (the accessor steps do) in either value type.
            SimpleValue::Metadata { value } => serde_json::to_value(value.as_ref()).map_err(|e| {
                Error::conversion_error_with_message("metadata", "json value", &e.to_string())
            }),
            SimpleValue::Recipe { value } => serde_json::to_value(value.as_ref()).map_err(|e| {
                Error::conversion_error_with_message("recipe", "json value", &e.to_string())
            }),
            SimpleValue::Pipeline { value } => Ok(value.to_json()),
            _ => Err(Error::conversion_error(self.identifier(), "JSON value")),
        }
    }

    fn from_array(values: Vec<Self>) -> Result<Self, Error> {
        Ok(SimpleValue::Array { value: values })
    }

    fn from_object(values: BTreeMap<String, Self>) -> Result<Self, Error> {
        Ok(SimpleValue::Object { value: values })
    }

    fn type_descriptions() -> Vec<liquers_core::type_system::TypeInfo> {
        // `SimpleValue` mirrors `liquers_core::value::Value` variant for variant, so it shares its
        // identifiers and descriptions rather than maintaining a second, drifting copy.
        liquers_core::value::Value::type_descriptions()
    }

    fn identifier(&self) -> Cow<'static, str> {
        // Bare CamelCase names, matching `liquers_core::value::Value` variant for variant.
        match self {
            SimpleValue::None {} => "None".into(),
            SimpleValue::Bool { value: _ } => "Bool".into(),
            SimpleValue::I32 { value: _ } => "I32".into(),
            SimpleValue::I64 { value: _ } => "I64".into(),
            SimpleValue::F64 { value: _ } => "F64".into(),
            SimpleValue::Text { value: _ } => "Text".into(),
            SimpleValue::Array { value: _ } => "Array".into(),
            SimpleValue::Object { value: _ } => "Object".into(),
            SimpleValue::Bytes { value: _ } => "Bytes".into(),
            SimpleValue::Metadata { value: _ } => "Metadata".into(),
            SimpleValue::AssetInfo { value: _ } => "AssetInfo".into(),
            SimpleValue::Recipe { value: _ } => "Recipe".into(),
            SimpleValue::Pipeline { value: _ } => "Pipeline".into(),
            SimpleValue::CommandMetadata { value: _ } => "CommandMetadata".into(),
            SimpleValue::Query { value: _ } => "Query".into(),
            SimpleValue::Key { value: _ } => "Key".into(),
        }
    }

    fn type_name(&self) -> Cow<'static, str> {
        match self {
            SimpleValue::None {} => "none".into(),
            SimpleValue::Bool { value: _ } => "bool".into(),
            SimpleValue::I32 { value: _ } => "i32".into(),
            SimpleValue::I64 { value: _ } => "i64".into(),
            SimpleValue::F64 { value: _ } => "f64".into(),
            SimpleValue::Text { value: _ } => "text".into(),
            SimpleValue::Array { value: _ } => "array".into(),
            SimpleValue::Object { value: _ } => "object".into(),
            SimpleValue::Bytes { value: _ } => "bytes".into(),
            SimpleValue::Metadata { value: _ } => "metadata".into(),
            SimpleValue::AssetInfo { value: _ } => "asset_info".into(),
            SimpleValue::Recipe { value: _ } => "recipe".into(),
            SimpleValue::Pipeline { value: _ } => "pipeline".into(),
            SimpleValue::CommandMetadata { value: _ } => "command_metadata".into(),
            SimpleValue::Query { value: _ } => "query".into(),
            SimpleValue::Key { value: _ } => "key".into(),
        }
    }

    fn default_extension(&self) -> Cow<'static, str> {
        match self {
            SimpleValue::None {} => "json".into(),
            SimpleValue::Bool { value: _ } => "json".into(),
            SimpleValue::I32 { value: _ } => "json".into(),
            SimpleValue::I64 { value: _ } => "json".into(),
            SimpleValue::F64 { value: _ } => "json".into(),
            SimpleValue::Text { value: _ } => "txt".into(),
            SimpleValue::Array { value: _ } => "json".into(),
            SimpleValue::Object { value: _ } => "json".into(),
            SimpleValue::Bytes { value: _ } => "b".into(),
            SimpleValue::Metadata { value: _ } => "json".into(),
            SimpleValue::AssetInfo { value: _ } => "json".into(),
            SimpleValue::Recipe { value: _ } => "json".into(),
            SimpleValue::Pipeline { value: _ } => "json".into(),
            SimpleValue::CommandMetadata { value: _ } => "json".into(),
            SimpleValue::Query { value: _ } => "txt".into(),
            SimpleValue::Key { value: _ } => "txt".into(),
        }
    }

    fn default_filename(&self) -> Cow<'static, str> {
        match self {
            SimpleValue::None {} => "data.json".into(),
            SimpleValue::Bool { value: _ } => "data.json".into(),
            SimpleValue::I32 { value: _ } => "data.json".into(),
            SimpleValue::I64 { value: _ } => "data.json".into(),
            SimpleValue::F64 { value: _ } => "data.json".into(),
            SimpleValue::Text { value: _ } => "text.txt".into(),
            SimpleValue::Array { value: _ } => "data.json".into(),
            SimpleValue::Object { value: _ } => "data.json".into(),
            SimpleValue::Bytes { value: _ } => "binary.b".into(),
            SimpleValue::Metadata { value: _ } => "metadata.json".into(),
            SimpleValue::AssetInfo { value: _ } => "asset_info.json".into(),
            SimpleValue::Recipe { value: _ } => "recipe.json".into(),
            SimpleValue::Pipeline { value: _ } => "pipeline.json".into(),
            SimpleValue::CommandMetadata { value: _ } => "command_metadata.json".into(),
            SimpleValue::Query { value: _ } => "query.txt".into(),
            SimpleValue::Key { value: _ } => "key.txt".into(),
        }
    }

    fn default_media_type(&self) -> Cow<'static, str> {
        match self {
            SimpleValue::None {} => "application/json".into(),
            SimpleValue::Bool { value: _ } => "application/json".into(),
            SimpleValue::I32 { value: _ } => "application/json".into(),
            SimpleValue::I64 { value: _ } => "application/json".into(),
            SimpleValue::F64 { value: _ } => "application/json".into(),
            SimpleValue::Text { value: _ } => "text/plain".into(),
            SimpleValue::Array { value: _ } => "application/json".into(),
            SimpleValue::Object { value: _ } => "application/json".into(),
            SimpleValue::Bytes { value: _ } => "application/octet-stream".into(),
            SimpleValue::Metadata { value: _ } => "application/json".into(),
            SimpleValue::AssetInfo { value: _ } => "application/json".into(),
            SimpleValue::Recipe { value: _ } => "application/json".into(),
            SimpleValue::Pipeline { value: _ } => "application/json".into(),
            SimpleValue::CommandMetadata { value: _ } => "application/json".into(),
            SimpleValue::Query { value: _ } => "text/plain".into(),
            SimpleValue::Key { value: _ } => "text/plain".into(),
        }
    }

    fn from_string(txt: String) -> Self {
        SimpleValue::Text { value: txt }
    }

    fn from_i32(n: i32) -> Self {
        SimpleValue::I32 { value: n }
    }

    fn from_i64(n: i64) -> Self {
        SimpleValue::I64 { value: n }
    }

    fn from_f64(n: f64) -> Self {
        SimpleValue::F64 { value: n }
    }

    fn from_bool(b: bool) -> Self {
        SimpleValue::Bool { value: b }
    }

    fn from_bytes(b: Vec<u8>) -> Self {
        SimpleValue::Bytes { value: b }
    }

    fn try_from_json_value(value: &serde_json::Value) -> Result<Self, Error> {
        match value {
            serde_json::Value::Null => Ok(SimpleValue::None {}),
            serde_json::Value::Bool(b) => Ok(SimpleValue::Bool { value: *b }),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(SimpleValue::I64 { value: i })
                } else if let Some(f) = n.as_f64() {
                    Ok(SimpleValue::F64 { value: f })
                } else {
                    Err(Error::conversion_error_with_message(
                        value,
                        "i64 or f64",
                        "Invalid JSON number",
                    ))
                }
            }
            serde_json::Value::String(s) => Ok(SimpleValue::Text {
                value: s.to_owned(),
            }),
            serde_json::Value::Array(a) => {
                let mut v = Vec::new();
                for x in a {
                    v.push(SimpleValue::try_from_json_value(x)?);
                }
                Ok(SimpleValue::Array { value: v })
            }
            serde_json::Value::Object(o) => {
                let mut m = BTreeMap::new();
                for (k, v) in o {
                    m.insert(k.to_owned(), SimpleValue::try_from_json_value(v)?);
                }
                Ok(SimpleValue::Object { value: m })
            }
        }
    }

    fn try_into_i64(&self) -> Result<i64, Error> {
        match self {
            SimpleValue::I32 { value: n } => Ok(*n as i64),
            SimpleValue::I64 { value: n } => Ok(*n),
            _ => Err(Error::conversion_error(self.identifier(), "i64")),
        }
    }

    fn try_into_bool(&self) -> Result<bool, Error> {
        match self {
            SimpleValue::Bool { value: b } => Ok(*b),
            SimpleValue::I32 { value: n } => Ok(*n != 0),
            SimpleValue::I64 { value: n } => Ok(*n != 0),
            _ => Err(Error::conversion_error(self.identifier(), "bool")),
        }
    }

    fn try_into_f64(&self) -> Result<f64, Error> {
        match self {
            SimpleValue::I32 { value: n } => Ok(*n as f64),
            SimpleValue::I64 { value: n } => Ok(*n as f64),
            SimpleValue::F64 { value: n } => Ok(*n),
            _ => Err(Error::conversion_error(self.identifier(), "f64")),
        }
    }
    fn try_into_key(&self) -> Result<liquers_core::query::Key, Error> {
        match self {
            SimpleValue::Text { value } => Ok(liquers_core::parse::parse_key(value)?),
            SimpleValue::Query { value: q } => q
                .key()
                .ok_or(Error::conversion_error(self.identifier(), "key")),
            SimpleValue::Key { value: k } => Ok(k.clone()),
            _ => Err(Error::conversion_error(self.identifier(), "key")),
        }
    }

    fn try_into_command_metadata(&self) -> Result<CommandMetadata, Error> {
        match self {
            SimpleValue::CommandMetadata { value } => Ok(value.as_ref().clone()),
            _ => Err(Error::conversion_error(
                self.identifier(),
                "command metadata",
            )),
        }
    }

    fn try_into_bytes(&self) -> Result<Vec<u8>, Error> {
        match self {
            SimpleValue::Bytes { value: b } => Ok(b.clone()),
            SimpleValue::Text { value: t } => Ok(t.as_bytes().to_vec()),
            _ => Err(Error::conversion_error(self.identifier(), "bytes")),
        }
    }

    fn from_metadata(metadata: liquers_core::metadata::MetadataRecord) -> Self {
        SimpleValue::Metadata {
            value: Arc::new(metadata),
        }
    }

    fn from_asset_info(asset_info: Vec<AssetInfo>) -> Self {
        SimpleValue::AssetInfo { value: asset_info }
    }

    fn from_recipe(recipe: liquers_core::recipes::Recipe) -> Self {
        SimpleValue::Recipe {
            value: Arc::new(recipe),
        }
    }

    fn try_into_pipeline(&self) -> Result<liquers_core::pipeline::Pipeline, Error> {
        match self {
            SimpleValue::Pipeline { value } => Ok(value.as_ref().clone()),
            SimpleValue::Query { value } => {
                liquers_core::pipeline::Pipeline::try_from(value.as_ref())
            }
            SimpleValue::Array { .. } | SimpleValue::Object { .. } => {
                liquers_core::pipeline::Pipeline::from_json(&self.try_into_json_value()?)
            }
            SimpleValue::Text { value } => {
                if let Ok(query) = liquers_core::parse::parse_query(value) {
                    return liquers_core::pipeline::Pipeline::try_from(&query);
                }
                serde_json::from_str(value)
                    .or_else(|_| serde_yaml::from_str(value))
                    .map_err(|e| {
                        Error::conversion_error_with_message("text", "Pipeline", &e.to_string())
                    })
            }
            SimpleValue::None {}
            | SimpleValue::Bool { .. }
            | SimpleValue::I32 { .. }
            | SimpleValue::I64 { .. }
            | SimpleValue::F64 { .. }
            | SimpleValue::Bytes { .. }
            | SimpleValue::Metadata { .. }
            | SimpleValue::AssetInfo { .. }
            | SimpleValue::Recipe { .. }
            | SimpleValue::CommandMetadata { .. }
            | SimpleValue::Key { .. } => {
                Err(Error::conversion_error(self.identifier(), "Pipeline"))
            }
        }
    }

    fn from_pipeline(pipeline: liquers_core::pipeline::Pipeline) -> Self {
        SimpleValue::Pipeline {
            value: Arc::new(pipeline),
        }
    }

    fn from_command_metadata(command_metadata: CommandMetadata) -> Self {
        SimpleValue::CommandMetadata {
            value: Arc::new(command_metadata),
        }
    }

    fn from_query(query: &liquers_core::query::Query) -> Self {
        SimpleValue::Query {
            value: Arc::new(query.clone()),
        }
    }

    fn from_key(key: &liquers_core::query::Key) -> Self {
        SimpleValue::Key { value: key.clone() }
    }
}

impl TryFrom<&SimpleValue> for i32 {
    type Error = Error;
    fn try_from(value: &SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => Ok(*x),
            SimpleValue::I64 { value: x } => i32::try_from(*x)
                .map_err(|e| Error::conversion_error_with_message("I64", "i32", &e.to_string())),
            _ => Err(Error::conversion_error(value.type_name(), "i32")),
        }
    }
}

impl TryFrom<SimpleValue> for i32 {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => Ok(x),
            SimpleValue::I64 { value: x } => i32::try_from(x)
                .map_err(|e| Error::conversion_error_with_message("I64", "i32", &e.to_string())),
            _ => Err(Error::conversion_error(value.type_name(), "i32")),
        }
    }
}

impl From<i32> for SimpleValue {
    fn from(value: i32) -> SimpleValue {
        SimpleValue::I32 { value }
    }
}

impl From<()> for SimpleValue {
    fn from(_value: ()) -> SimpleValue {
        SimpleValue::none()
    }
}

impl TryFrom<SimpleValue> for i64 {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => Ok(x as i64),
            SimpleValue::I64 { value: x } => Ok(x),
            _ => Err(Error::conversion_error(value.type_name(), "i64")),
        }
    }
}
impl From<i64> for SimpleValue {
    fn from(value: i64) -> SimpleValue {
        SimpleValue::I64 { value }
    }
}

impl From<Vec<i64>> for SimpleValue {
    fn from(value: Vec<i64>) -> SimpleValue {
        SimpleValue::Array {
            value: value.into_iter().map(SimpleValue::from).collect(),
        }
    }
}

impl TryFrom<SimpleValue> for f64 {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => Ok(x as f64),
            SimpleValue::I64 { value: x } => Ok(x as f64),
            SimpleValue::F64 { value: x } => Ok(x),
            _ => Err(Error::conversion_error(value.type_name(), "f64")),
        }
    }
}
impl From<f64> for SimpleValue {
    fn from(value: f64) -> SimpleValue {
        SimpleValue::F64 { value }
    }
}

impl TryFrom<SimpleValue> for f32 {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => Ok(x as f32),
            SimpleValue::I64 { value: x } => Ok(x as f32),
            SimpleValue::F64 { value: x } => Ok(x as f32),
            _ => Err(Error::conversion_error(value.type_name(), "f32")),
        }
    }
}
impl From<f32> for SimpleValue {
    fn from(value: f32) -> SimpleValue {
        SimpleValue::F64 {
            value: value as f64,
        }
    }
}

impl TryFrom<SimpleValue> for bool {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::Bool { value: x } => Ok(x),
            SimpleValue::I32 { value: x } => Ok(x != 0),
            SimpleValue::I64 { value: x } => Ok(x != 0),
            _ => Err(Error::conversion_error(value.type_name(), "bool")),
        }
    }
}
impl From<bool> for SimpleValue {
    fn from(value: bool) -> SimpleValue {
        SimpleValue::Bool { value }
    }
}

impl TryFrom<SimpleValue> for String {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::Text { value: x } => Ok(x),
            SimpleValue::I32 { value: x } => Ok(format!("{}", x)),
            SimpleValue::I64 { value: x } => Ok(format!("{}", x)),
            SimpleValue::F64 { value: x } => Ok(format!("{}", x)),
            // A linked resource read from a store arrives as bytes (a `.yaml` schema file, say);
            // it is text when it is valid UTF-8. Invalid UTF-8 is refused rather than replaced.
            SimpleValue::Bytes { value: bytes } => String::from_utf8(bytes)
                .map_err(|_| Error::conversion_error("bytes (not UTF-8)", "string")),
            _ => Err(Error::conversion_error(value.type_name(), "string")),
        }
    }
}

impl From<String> for SimpleValue {
    fn from(value: String) -> SimpleValue {
        SimpleValue::Text { value }
    }
}
impl From<&str> for SimpleValue {
    fn from(value: &str) -> SimpleValue {
        SimpleValue::Text {
            value: value.to_owned(),
        }
    }
}

impl SimpleValue {
    /// A JSON document read by its shape: objects, arrays and scalars as `SimpleValue`'s own.
    fn from_plain_json(b: &[u8]) -> Result<Self, Error> {
        let json_value: serde_json::Value =
            serde_json::from_slice(b).map_err(|e| Error::from_error(ErrorType::ParseError, e))?;
        SimpleValue::try_from_json_value(&json_value)
    }
}

impl DefaultValueSerializer for SimpleValue {
    fn as_bytes(&self, format: &str) -> Result<Vec<u8>, Error> {
        match format {
            // Mirrors `liquers_core::value::Value::as_bytes` arm for arm, because the two share
            // their `TypeInfo`s: every pair declared there is written here, with the same bytes.
            "txt" | "html" | "rs" | "py" | "css" | "js" => match self {
                SimpleValue::None {} => Ok("none".as_bytes().to_vec()),
                SimpleValue::Bool { value: true } => Ok("true".as_bytes().to_vec()),
                SimpleValue::Bool { value: false } => Ok("false".as_bytes().to_vec()),
                SimpleValue::I32 { value: x } => Ok(format!("{x}").into_bytes()),
                SimpleValue::I64 { value: x } => Ok(format!("{x}").into_bytes()),
                SimpleValue::F64 { value: x } => Ok(format!("{x}").into_bytes()),
                SimpleValue::Text { value: x } => Ok(x.as_bytes().to_vec()),
                SimpleValue::Bytes { value: x } => Ok(x.clone()),
                SimpleValue::Query { value: x } => Ok(x.encode().into_bytes()),
                SimpleValue::Key { value: x } => Ok(x.encode().into_bytes()),
                SimpleValue::Pipeline { value: p } => p.to_query_text().map(String::into_bytes),
                // The final refusal is kept where core has one, so the two matches stay
                // structurally identical: the structured variants have no text form.
                _ => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!(
                        "Serialization to {} not supported by {}",
                        format,
                        self.type_name()
                    ),
                )),
            },
            "bytes" | "b" | "bin" => match self {
                SimpleValue::Bytes { value: x } => Ok(x.clone()),
                SimpleValue::Text { value: x } => Ok(x.as_bytes().to_vec()),
                _ => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!(
                        "Serialization to bytes not supported by {}",
                        self.type_name()
                    ),
                )),
            },
            "yaml" | "yml" => match self {
                SimpleValue::Pipeline { value } => serde_yaml::to_string(value)
                    .map(String::into_bytes)
                    .map_err(|e| Error::from_error(ErrorType::SerializationError, e)),
                _ => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!(
                        "Serialization to yaml not supported by {}",
                        self.type_name()
                    ),
                )),
            },
            // A separate arm: only `Text` is markdown, as in `liquers_core::value::Value`.
            "md" => match self {
                SimpleValue::Text { value: x } => Ok(x.as_bytes().to_vec()),
                _ => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!("Serialization to md not supported by {}", self.type_name()),
                )),
            },
            "json" => match self {
                SimpleValue::None {} => serde_json::to_vec(&serde_json::Value::Null).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize to JSON: {}", e),
                    )
                }),
                SimpleValue::Bool { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize bool to JSON: {}", e),
                    )
                }),
                SimpleValue::I32 { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize i32 to JSON: {}", e),
                    )
                }),
                SimpleValue::I64 { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize i64 to JSON: {}", e),
                    )
                }),
                SimpleValue::F64 { value } => serde_json::to_vec(
                    &liquers_core::value::json_f64::to_json(*value),
                )
                .map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize f64 to JSON: {}", e),
                    )
                }),
                SimpleValue::Text { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize text to JSON: {}", e),
                    )
                }),
                SimpleValue::Metadata { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize metadata to JSON: {}", e),
                    )
                }),
                SimpleValue::AssetInfo { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize asset info to JSON: {}", e),
                    )
                }),
                SimpleValue::Recipe { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize recipe to JSON: {}", e),
                    )
                }),
                SimpleValue::Pipeline { value } => serde_json::to_vec(value)
                    .map_err(|e| Error::from_error(ErrorType::SerializationError, e)),
                SimpleValue::CommandMetadata { value } => serde_json::to_vec(value).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize command metadata to JSON: {}", e),
                    )
                }),
                _ => serde_json::to_vec(&self).map_err(|e| {
                    Error::new(
                        ErrorType::SerializationError,
                        format!("Failed to serialize to JSON: {}", e),
                    )
                }),
            },
            _ => Err(Error::new(
                ErrorType::SerializationError,
                format!("Unsupported format {}", format),
            )),
        }
    }
    fn deserialize_from_bytes(b: &[u8], type_identifier: &str, fmt: &str) -> Result<Self, Error> {
        match fmt {
            "txt" | "html" | "toml" | "rs" | "py" | "css" | "js" => {
                let s = String::from_utf8_lossy(b).to_string();
                match type_identifier {
                    // Written as their encoded form, read back as themselves, as core does.
                    "Query" => {
                        liquers_core::parse::parse_query(&s).map(|value| SimpleValue::Query {
                            value: Arc::new(value),
                        })
                    }
                    "Key" => {
                        liquers_core::parse::parse_key(&s).map(|value| SimpleValue::Key { value })
                    }
                    "Pipeline" => {
                        liquers_core::pipeline::Pipeline::from_query_text(&s).map(|value| {
                            SimpleValue::Pipeline {
                                value: Arc::new(value),
                            }
                        })
                    }
                    // Written raw; reading it as text would lose every byte that is not UTF-8.
                    "Bytes" => Ok(SimpleValue::Bytes { value: b.to_vec() }),
                    // Scalars are parsed as core `Value` parses them; text that does not parse
                    // is a conversion error, as in core. Core has no `toml` rule, so under `toml`
                    // they keep reading as text.
                    "Bool" if fmt != "toml" => SimpleValue::from_bool_str(&s),
                    "I32" if fmt != "toml" => s
                        .parse::<i32>()
                        .map(|value| SimpleValue::I32 { value })
                        .map_err(|e| {
                            Error::conversion_error_with_message(&s, "i32", &e.to_string())
                        }),
                    "I64" if fmt != "toml" => s
                        .parse::<i64>()
                        .map(|value| SimpleValue::I64 { value })
                        .map_err(|e| {
                            Error::conversion_error_with_message(&s, "i64", &e.to_string())
                        }),
                    "F64" if fmt != "toml" => s
                        .parse::<f64>()
                        .map(|value| SimpleValue::F64 { value })
                        .map_err(|e| {
                            Error::conversion_error_with_message(&s, "f64", &e.to_string())
                        }),
                    // Core has no textual read rule for `None` either.
                    "" | "None" | "Text" | "Bool" | "I32" | "I64" | "F64" => {
                        Ok(SimpleValue::Text { value: s })
                    }
                    // Not a base identifier. `txt`, `html` and `toml` have always read as text
                    // whatever the identifier; the formats added with them refuse. Through
                    // `CombinedValue` an identifier the extension declares never reaches this arm
                    // (`specs/design/combined-value-identifier-dispatch/`), so the lenient read is
                    // left to identifiers nobody declares.
                    _ if matches!(fmt, "txt" | "html" | "toml") => {
                        Ok(SimpleValue::Text { value: s })
                    }
                    other => Err(Error::from_error(
                        ErrorType::SerializationError,
                        format!(
                            "Type identifier {} is not read as {} by the base value",
                            other, fmt
                        ),
                    )),
                }
            }
            "bytes" | "b" | "bin" => match type_identifier {
                "" | "Bytes" => Ok(SimpleValue::Bytes { value: b.to_vec() }),
                "Text" => Ok(SimpleValue::Text {
                    value: String::from_utf8_lossy(b).to_string(),
                }),
                other => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!(
                        "Type identifier {} is not read as {} by the base value",
                        other, fmt
                    ),
                )),
            },
            // Only `Text` is markdown among the base types; any other identifier is refused.
            "md" => match type_identifier {
                "" | "Text" => Ok(SimpleValue::Text {
                    value: String::from_utf8_lossy(b).to_string(),
                }),
                other => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!(
                        "Type identifier {} is not read as md by the base value",
                        other
                    ),
                )),
            },
            // JSON alone does not say which variant it came from, so the declared type identifier
            // is consulted first, as `liquers_core::value::Value` does. `I32`, `F64` and the
            // structured variants are read as their own types; the variants `as_bytes` writes in serde's tagged form
            // (`{"Array": {"value": …}}`) are read in that form, and otherwise as plain JSON, which
            // is what a hand-written file holds. Everything else is plain JSON.
            "json" => match type_identifier {
                // Plain JSON would read every integer as `I64`.
                "I32" => serde_json::from_slice::<i32>(b)
                    .map(|value| SimpleValue::I32 { value })
                    .map_err(|e| {
                        Error::from_error(
                            ErrorType::SerializationError,
                            format!("JSON error reading I32 in deserialize_from_bytes: {e}"),
                        )
                    }),
                // As core: a number, a `json_f64` token, or `null` (NaN).
                "F64" => serde_json::from_slice::<serde_json::Value>(b)
                    .map_err(|e| Error::from_error(ErrorType::SerializationError, e))
                    .and_then(|v| liquers_core::value::json_f64::from_json(&v))
                    .map(|value| SimpleValue::F64 { value }),
                "Metadata" => serde_json::from_slice::<MetadataRecord>(b)
                    .map(|value| SimpleValue::Metadata {
                        value: Arc::new(value),
                    })
                    .map_err(|e| Error::from_error(ErrorType::ParseError, e)),
                "AssetInfo" => serde_json::from_slice::<Vec<AssetInfo>>(b)
                    .map(|value| SimpleValue::AssetInfo { value })
                    .map_err(|e| Error::from_error(ErrorType::ParseError, e)),
                "Recipe" => serde_json::from_slice::<Recipe>(b)
                    .map(|value| SimpleValue::Recipe {
                        value: Arc::new(value),
                    })
                    .map_err(|e| Error::from_error(ErrorType::ParseError, e)),
                "Pipeline" => serde_json::from_slice::<liquers_core::pipeline::Pipeline>(b)
                    .map(|value| SimpleValue::Pipeline {
                        value: Arc::new(value),
                    })
                    .map_err(|e| Error::from_error(ErrorType::ParseError, e)),
                "CommandMetadata" => serde_json::from_slice::<CommandMetadata>(b)
                    .map(|value| SimpleValue::CommandMetadata {
                        value: Arc::new(value),
                    })
                    .map_err(|e| Error::from_error(ErrorType::ParseError, e)),
                "Array" | "Object" | "Bytes" | "Query" | "Key" => {
                    match serde_json::from_slice::<SimpleValue>(b) {
                        Ok(value) => Ok(value),
                        Err(_) => Self::from_plain_json(b),
                    }
                }
                _ => Self::from_plain_json(b),
            },
            "yaml" | "yml" if type_identifier == "Pipeline" => serde_yaml::from_slice(b)
                .map(|value| SimpleValue::Pipeline {
                    value: Arc::new(value),
                })
                .map_err(|e| Error::from_error(ErrorType::SerializationError, e)),
            "yaml" | "yml" => {
                let json_value: serde_json::Value = serde_yaml::from_slice(b)
                    .map_err(|e| Error::from_error(ErrorType::ParseError, e))?;
                SimpleValue::try_from_json_value(&json_value)
            }
            // `Bytes` in a format the base value does not parse (`csv`, `png`, `parquet`) is its
            // bytes; the command consuming it takes the format from the metadata. Any other
            // identifier refuses, so `CombinedValue` asks the extension. An empty identifier
            // refuses too: the extension may infer a type from the format, and `CombinedValue`
            // reads the file as bytes only when it does not.
            _ => match type_identifier {
                "Bytes" => Ok(SimpleValue::Bytes { value: b.to_vec() }),
                _ => Err(Error::from_error(
                    ErrorType::SerializationError,
                    format!("Unsupported format in deserialize_from_bytes: {}", fmt),
                )),
            },
        }
    }
}

impl TryFrom<SimpleValue> for u32 {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => u32::try_from(x)
                .map_err(|e| Error::conversion_error_with_message("I32", "u32", &e.to_string())),
            SimpleValue::I64 { value: x } => u32::try_from(x)
                .map_err(|e| Error::conversion_error_with_message("I64", "u32", &e.to_string())),
            _ => Err(Error::conversion_error(value.type_name(), "u32")),
        }
    }
}

impl TryFrom<SimpleValue> for u8 {
    type Error = Error;
    fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
        match value {
            SimpleValue::I32 { value: x } => u8::try_from(x)
                .map_err(|e| Error::conversion_error_with_message("I32", "u8", &e.to_string())),
            SimpleValue::I64 { value: x } => u8::try_from(x)
                .map_err(|e| Error::conversion_error_with_message("I64", "u8", &e.to_string())),
            _ => Err(Error::conversion_error(value.type_name(), "u8")),
        }
    }
}

/// The remaining integer widths, through `i64`: an out-of-range value is refused, not truncated.
macro_rules! impl_try_from_simple_value_narrowed {
    ($($t:ty),*) => {$(
        impl TryFrom<SimpleValue> for $t {
            type Error = Error;
            fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
                let wide = i64::try_from(value)?;
                <$t>::try_from(wide).map_err(|_| Error::conversion_error(wide, stringify!($t)))
            }
        }
    )*};
}
impl_try_from_simple_value_narrowed!(i8, i16, isize, u16, u64, usize);

/// `Option<T>` for the scalar types a `register_command!` argument may declare as optional; the
/// same list as `impl_try_from_value_option!` in `liquers-core/src/value.rs`.
macro_rules! impl_try_from_simple_value_option {
    ($($t:ty),*) => {$(
        impl TryFrom<SimpleValue> for Option<$t> {
            type Error = Error;
            fn try_from(value: SimpleValue) -> Result<Self, Self::Error> {
                if value.is_none() {
                    Ok(None)
                } else {
                    <$t>::try_from(value).map(Some)
                }
            }
        }
    )*};
}
impl_try_from_simple_value_option!(
    i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64, bool
);

#[cfg(test)]
mod tests {
    #[test]
    fn utf8_bytes_convert_to_string() {
        let text = SimpleValue::Bytes {
            value: b"fields: []".to_vec(),
        };
        assert_eq!(String::try_from(text).ok(), Some("fields: []".to_string()));
        assert!(String::try_from(SimpleValue::Bytes {
            value: vec![0xff, 0xfe]
        })
        .is_err());
    }

    use super::*;
    use serde_json;
    use serde_yaml;

    #[test]
    fn test_json_roundtrip_bool() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::Bool { value: true };
        let bytes = value.as_bytes("json")?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "Bool", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_i32() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::I32 { value: 42 };
        let bytes = value.as_bytes("json")?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "I32", "json")?;
        assert_eq!(deserialized, value);
        let negative = SimpleValue::I32 { value: -7 };
        let back = SimpleValue::deserialize_from_bytes(&negative.as_bytes("json")?, "I32", "json")?;
        assert_eq!(back, negative);
        assert_eq!(back.identifier(), "I32");
        Ok(())
    }

    /// AC-3 of `simple-value-i32-json-read`: a payload that is not an `i32` is refused.
    #[test]
    fn json_i32_with_a_mismatched_payload_is_refused() {
        for payload in [&b"5000000000"[..], b"1.5", b"\"x\""] {
            let error = SimpleValue::deserialize_from_bytes(payload, "I32", "json")
                .expect_err("not an i32");
            assert_eq!(error.error_type, ErrorType::SerializationError);
            assert!(error.message.contains("I32"), "{}", error.message);
        }
    }

    /// AC-4: JSON with no identifier, or one the base value does not own, still reads by shape.
    #[test]
    fn untyped_json_integer_still_reads_as_i64() -> Result<(), Box<dyn std::error::Error>> {
        for id in ["", "test.Foreign"] {
            assert_eq!(
                SimpleValue::deserialize_from_bytes(b"5", id, "json")?,
                SimpleValue::I64 { value: 5 },
                "identifier {id:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_i64() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::I64 { value: 123456789 };
        let bytes = value.as_bytes("json")?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "I64", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_f64() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::F64 { value: 3.14159 };
        let bytes = value.as_bytes("json")?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "F64", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_text() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::Text {
            value: "hello world".to_string(),
        };
        let bytes = value.as_bytes("json")?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "Text", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_none() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::None {};
        let bytes = value.as_bytes("json")?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "None", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_array() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::Array {
            value: vec![
                SimpleValue::I64 { value: 1 },
                SimpleValue::I64 { value: 2 },
                SimpleValue::Text {
                    value: "three".to_string(),
                },
            ],
        };
        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_value = value.try_into_json_value()?;
        let bytes = serde_json::to_vec(&json_value)?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "Array", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_json_roundtrip_object() -> Result<(), Box<dyn std::error::Error>> {
        let mut obj = BTreeMap::new();
        obj.insert(
            "name".to_string(),
            SimpleValue::Text {
                value: "Alice".to_string(),
            },
        );
        obj.insert("age".to_string(), SimpleValue::I64 { value: 30 });
        let value = SimpleValue::Object { value: obj };

        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_value = value.try_into_json_value()?;
        let bytes = serde_json::to_vec(&json_value)?;
        let deserialized = SimpleValue::deserialize_from_bytes(&bytes, "Object", "json")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_yaml_roundtrip_bool() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::Bool { value: false };
        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_val = value.try_into_json_value()?;
        let yaml_str = serde_yaml::to_string(&json_val)?;
        let yaml_bytes = yaml_str.into_bytes();
        let deserialized = SimpleValue::deserialize_from_bytes(&yaml_bytes, "Bool", "yaml")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_yaml_roundtrip_i64() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::I64 { value: 999 };
        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_val = value.try_into_json_value()?;
        let yaml_str = serde_yaml::to_string(&json_val)?;
        let yaml_bytes = yaml_str.into_bytes();
        let deserialized = SimpleValue::deserialize_from_bytes(&yaml_bytes, "I64", "yaml")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_yaml_roundtrip_text() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::Text {
            value: "yaml test".to_string(),
        };
        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_val = value.try_into_json_value()?;
        let yaml_str = serde_yaml::to_string(&json_val)?;
        let yaml_bytes = yaml_str.into_bytes();
        let deserialized = SimpleValue::deserialize_from_bytes(&yaml_bytes, "Text", "yaml")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_yaml_roundtrip_array() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::Array {
            value: vec![
                SimpleValue::I64 { value: 10 },
                SimpleValue::I64 { value: 20 },
            ],
        };
        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_val = value.try_into_json_value()?;
        let yaml_str = serde_yaml::to_string(&json_val)?;
        let yaml_bytes = yaml_str.into_bytes();
        let deserialized = SimpleValue::deserialize_from_bytes(&yaml_bytes, "Array", "yaml")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_yaml_roundtrip_object() -> Result<(), Box<dyn std::error::Error>> {
        let mut obj = BTreeMap::new();
        obj.insert(
            "key1".to_string(),
            SimpleValue::Text {
                value: "value1".to_string(),
            },
        );
        obj.insert("key2".to_string(), SimpleValue::I64 { value: 42 });
        let value = SimpleValue::Object { value: obj };

        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_val = value.try_into_json_value()?;
        let yaml_str = serde_yaml::to_string(&json_val)?;
        let yaml_bytes = yaml_str.into_bytes();
        let deserialized = SimpleValue::deserialize_from_bytes(&yaml_bytes, "Object", "yaml")?;
        assert_eq!(value, deserialized);
        Ok(())
    }

    #[test]
    fn test_yml_alias_same_as_yaml() -> Result<(), Box<dyn std::error::Error>> {
        let value = SimpleValue::I64 { value: 2026 };
        // Plain JSON, as a hand-written file holds it (as_bytes writes the tagged form).
        let json_val = value.try_into_json_value()?;
        let yaml_str = serde_yaml::to_string(&json_val)?;
        let yaml_bytes = yaml_str.into_bytes();

        // Both "yaml" and "yml" should work
        let deserialized_yaml = SimpleValue::deserialize_from_bytes(&yaml_bytes, "I64", "yaml")?;
        let deserialized_yml = SimpleValue::deserialize_from_bytes(&yaml_bytes, "I64", "yml")?;

        assert_eq!(value, deserialized_yaml);
        assert_eq!(value, deserialized_yml);
        assert_eq!(deserialized_yaml, deserialized_yml);
        Ok(())
    }

    #[test]
    fn test_json_parse_error() {
        let invalid_json = b"{ invalid json }";
        let result = SimpleValue::deserialize_from_bytes(invalid_json, "Object", "json");
        assert!(result.is_err());
    }

    #[test]
    fn test_yaml_parse_error() {
        let invalid_yaml = b"{ [ : }";
        let result = SimpleValue::deserialize_from_bytes(invalid_yaml, "Object", "yaml");
        assert!(result.is_err());
    }

    #[test]
    fn test_unsupported_format() {
        let bytes = b"some data";
        let result = SimpleValue::deserialize_from_bytes(bytes, "Text", "unknown_format");
        assert!(result.is_err());
    }

    #[test]
    fn test_txt_format_still_works() -> Result<(), Box<dyn std::error::Error>> {
        let input_bytes = b"hello from txt";
        let deserialized = SimpleValue::deserialize_from_bytes(input_bytes, "Text", "txt")?;
        match deserialized {
            SimpleValue::Text { value } => {
                assert_eq!(value, "hello from txt");
                Ok(())
            }
            _ => Err("Expected Text value".into()),
        }
    }

    #[test]
    fn test_html_format_still_works() -> Result<(), Box<dyn std::error::Error>> {
        let input_bytes = b"<html>content</html>";
        let deserialized = SimpleValue::deserialize_from_bytes(input_bytes, "Text", "html")?;
        match deserialized {
            SimpleValue::Text { value } => {
                assert_eq!(value, "<html>content</html>");
                Ok(())
            }
            _ => Err("Expected Text value".into()),
        }
    }

    #[test]
    fn test_toml_format_still_works() -> Result<(), Box<dyn std::error::Error>> {
        let input_bytes = b"key = value";
        let deserialized = SimpleValue::deserialize_from_bytes(input_bytes, "Text", "toml")?;
        match deserialized {
            SimpleValue::Text { value } => {
                assert_eq!(value, "key = value");
                Ok(())
            }
            _ => Err("Expected Text value".into()),
        }
    }
    /// A sample of every variant, by type identifier. A new identifier in `type_descriptions`
    /// without a sample here fails the round-trip test below.
    fn sample(identifier: &str) -> Option<SimpleValue> {
        let value = match identifier {
            "None" => SimpleValue::None {},
            "Bool" => SimpleValue::Bool { value: true },
            "I32" => SimpleValue::I32 { value: 7 },
            "I64" => SimpleValue::I64 { value: 1 << 40 },
            "F64" => SimpleValue::F64 { value: 1.5 },
            "Text" => SimpleValue::Text {
                value: "hello".to_string(),
            },
            "Array" => SimpleValue::Array {
                value: vec![
                    SimpleValue::I64 { value: 1 },
                    SimpleValue::Text {
                        value: "two".to_string(),
                    },
                ],
            },
            "Object" => {
                let mut map = BTreeMap::new();
                map.insert("a".to_string(), SimpleValue::Bool { value: false });
                SimpleValue::Object { value: map }
            }
            "Bytes" => SimpleValue::Bytes {
                value: vec![0, 1, 254],
            },
            "Metadata" => SimpleValue::Metadata {
                value: Arc::new(MetadataRecord::new()),
            },
            "AssetInfo" => SimpleValue::AssetInfo {
                value: vec![AssetInfo::new()],
            },
            "Recipe" => SimpleValue::Recipe {
                value: Arc::new(Recipe::default()),
            },
            "Pipeline" => SimpleValue::Pipeline {
                value: Arc::new(
                    liquers_core::pipeline::Pipeline::from_query_text("-R/a/b.csv/-/x-1/y").ok()?,
                ),
            },
            "CommandMetadata" => SimpleValue::CommandMetadata {
                value: Arc::new(CommandMetadata::default()),
            },
            "Query" => SimpleValue::Query {
                value: Arc::new(liquers_core::parse::parse_query("a/b").ok()?),
            },
            "Key" => SimpleValue::Key {
                value: liquers_core::parse::parse_key("a/b").ok()?,
            },
            _ => return None,
        };
        Some(value)
    }

    /// Every (type, format) pair `SimpleValue`'s `TypeInfo` declares is written and read back,
    /// with no exceptions. Under a text format every type reads back as itself, as core `Value`
    /// reads it, except `None`, which reads back as `Text`; JSON numbers read back as `I64`.
    #[test]
    fn every_declared_format_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        for info in SimpleValue::type_descriptions() {
            let id = info.type_identifier.to_string();
            let value = sample(&id).ok_or(format!("no sample for type identifier {id}"))?;
            for format in &info.supported_data_formats {
                let bytes = value
                    .as_bytes(format)
                    .map_err(|e| format!("{id} declares {format} but does not write it: {e}"))?;
                let back = SimpleValue::deserialize_from_bytes(&bytes, &id, format)?;
                let expected = match (format.as_ref(), &value) {
                    ("txt" | "html" | "md" | "rs" | "py" | "css" | "js", SimpleValue::None {}) => {
                        SimpleValue::Text {
                            value: String::from_utf8(bytes.clone())?,
                        }
                    }
                    _ => value.clone(),
                };
                assert_eq!(back, expected, "round trip of {id} as {format}");
            }
        }
        Ok(())
    }

    /// `Bytes` in a format the base value does not parse is read as its bytes.
    #[test]
    fn bytes_in_unlisted_format_reads_as_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = b"a,b\n1,2\n\x89PNG\xff";
        for format in ["csv", "png", "parquet"] {
            let back = SimpleValue::deserialize_from_bytes(bytes, "Bytes", format)?;
            assert_eq!(
                back,
                SimpleValue::Bytes {
                    value: bytes.to_vec()
                },
                "Bytes as {format}"
            );
        }
        Ok(())
    }

    /// Any other identifier, the empty one included, still refuses an unlisted format, so
    /// `CombinedValue` asks the extension (which may infer a type from the format) first.
    #[test]
    fn other_identifiers_in_unlisted_format_still_refuse() {
        assert!(SimpleValue::deserialize_from_bytes(b"7", "I32", "csv").is_err());
        assert!(SimpleValue::deserialize_from_bytes(b"x", "Text", "png").is_err());
        assert!(SimpleValue::deserialize_from_bytes(b"a,b", "", "csv").is_err());
    }

    /// A scalar under a textual format reads back as its type, parsed as core `Value` parses it.
    #[test]
    fn textual_scalars_read_back_as_their_type() -> Result<(), Box<dyn std::error::Error>> {
        for format in ["txt", "html", "rs", "py", "css", "js"] {
            assert_eq!(
                SimpleValue::deserialize_from_bytes(b"true", "Bool", format)?,
                SimpleValue::Bool { value: true }
            );
            assert_eq!(
                SimpleValue::deserialize_from_bytes(b"7", "I32", format)?,
                SimpleValue::I32 { value: 7 }
            );
            assert_eq!(
                SimpleValue::deserialize_from_bytes(b"1099511627776", "I64", format)?,
                SimpleValue::I64 { value: 1 << 40 }
            );
            assert_eq!(
                SimpleValue::deserialize_from_bytes(b"1.5", "F64", format)?,
                SimpleValue::F64 { value: 1.5 }
            );
            for id in ["", "None", "Text"] {
                assert_eq!(
                    SimpleValue::deserialize_from_bytes(b"7", id, format)?,
                    SimpleValue::Text {
                        value: "7".to_string()
                    }
                );
            }
            let error = SimpleValue::deserialize_from_bytes(b"abc", "I32", format)
                .err()
                .ok_or("unparsable I32 must not read")?;
            assert_eq!(error.error_type, ErrorType::ConversionError, "{error}");
        }
        Ok(())
    }

    /// `toml` keeps its old rule: core has no `toml` reader to match, so every scalar reads as
    /// `Text`.
    #[test]
    fn toml_scalars_still_read_as_text() -> Result<(), Box<dyn std::error::Error>> {
        for (id, text) in [
            ("Bool", "true"),
            ("I32", "7"),
            ("I64", "7"),
            ("F64", "1.5"),
            ("I32", "abc"),
        ] {
            assert_eq!(
                SimpleValue::deserialize_from_bytes(text.as_bytes(), id, "toml")?,
                SimpleValue::Text {
                    value: text.to_string()
                },
                "{id} as toml"
            );
        }
        Ok(())
    }

    /// The core `Value` sample with the same identifier as `sample(id)`, for the base types that
    /// have a text or bytes form.
    fn core_sample(id: &str) -> Option<liquers_core::value::Value> {
        use liquers_core::value::Value as CoreValue;
        let value = match id {
            "None" => CoreValue::None,
            "Bool" => CoreValue::Bool(true),
            "I32" => CoreValue::I32(7),
            "I64" => CoreValue::I64(1 << 40),
            "F64" => CoreValue::F64(1.5),
            "Text" => CoreValue::Text("hello".to_string()),
            "Bytes" => CoreValue::Bytes(vec![0, 1, 254]),
            "Query" => CoreValue::Query(Arc::new(liquers_core::parse::parse_query("a/b").ok()?)),
            "Key" => CoreValue::Key(liquers_core::parse::parse_key("a/b").ok()?),
            _ => return None,
        };
        Some(value)
    }

    /// `SimpleValue` and core `Value` write the same bytes for every declared non-JSON pair.
    /// (JSON differs by design: `SimpleValue` is tagged where core is untagged.)
    #[test]
    fn writes_the_same_bytes_as_core_value() -> Result<(), Box<dyn std::error::Error>> {
        let mut compared = 0;
        for info in SimpleValue::type_descriptions() {
            let id = info.type_identifier.to_string();
            let (Some(simple), Some(core)) = (sample(&id), core_sample(&id)) else {
                continue;
            };
            for format in info
                .supported_data_formats
                .iter()
                .filter(|f| f.as_ref() != "json")
            {
                assert_eq!(
                    simple.as_bytes(format)?,
                    core.as_bytes(format)?,
                    "{id} as {format}"
                );
                compared += 1;
            }
        }
        assert!(compared > 40, "only {compared} pairs compared");
        Ok(())
    }

    #[test]
    fn bytes_are_written_raw_as_bin() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = SimpleValue::Bytes {
            value: vec![0, 159],
        };
        assert_eq!(bytes.as_bytes("bin")?, vec![0, 159]);
        assert_eq!(
            SimpleValue::deserialize_from_bytes(&[0, 159], "Bytes", "bin")?,
            bytes
        );
        Ok(())
    }

    /// `core-value-enum-oversized` AC-2: the library enums are at most 32 bytes too.
    #[test]
    fn simple_and_lib_values_are_at_most_32_bytes() {
        let simple = std::mem::size_of::<SimpleValue>();
        let lib = std::mem::size_of::<crate::value::Value>();
        assert!(simple <= 32, "SimpleValue is {simple} bytes");
        assert!(lib <= 32, "liquers_lib::value::Value is {lib} bytes");
    }

    /// AC-3, AC-4: the large variants are written as their bare payload, read back equal, and a
    /// clone shares the payload.
    #[test]
    fn simple_large_variants_round_trip_through_json() -> Result<(), Box<dyn std::error::Error>> {
        let query = liquers_core::parse::parse_query("-R/data/x.csv/-/ns-pl/head-5")?;
        let mut metadata = MetadataRecord::new();
        metadata.with_title("Title".to_string());
        let values = vec![
            SimpleValue::from_metadata(metadata),
            SimpleValue::from_recipe(Recipe::new(query.encode(), "R".to_string(), String::new())?),
            SimpleValue::from_command_metadata(CommandMetadata::new("test")),
            SimpleValue::from_query(&query),
        ];
        for value in values {
            let identifier = value.identifier();
            let (payload, shared) = match (&value, &value.clone()) {
                (SimpleValue::Metadata { value: a }, SimpleValue::Metadata { value: b }) => {
                    (serde_json::to_value(a.as_ref())?, Arc::ptr_eq(a, b))
                }
                (SimpleValue::Recipe { value: a }, SimpleValue::Recipe { value: b }) => {
                    (serde_json::to_value(a.as_ref())?, Arc::ptr_eq(a, b))
                }
                (
                    SimpleValue::CommandMetadata { value: a },
                    SimpleValue::CommandMetadata { value: b },
                ) => (serde_json::to_value(a.as_ref())?, Arc::ptr_eq(a, b)),
                (SimpleValue::Query { value: a }, SimpleValue::Query { value: b }) => {
                    (serde_json::to_value(a.as_ref())?, Arc::ptr_eq(a, b))
                }
                other => panic!("unexpected pair {other:?}"),
            };
            assert!(shared, "{identifier}: a clone shares the payload");
            if identifier != "Query" {
                let bytes = value.as_bytes("json")?;
                let written: serde_json::Value = serde_json::from_slice(&bytes)?;
                assert_eq!(written, payload, "{identifier}: bytes are the bare payload");
                let back = SimpleValue::deserialize_from_bytes(&bytes, &identifier, "json")?;
                assert_eq!(back, value, "{identifier}: round trip");
            } else {
                let bytes = value.as_bytes("txt")?;
                let back = SimpleValue::deserialize_from_bytes(&bytes, &identifier, "txt")?;
                assert_eq!(back, value, "{identifier}: round trip");
            }
        }
        Ok(())
    }

    #[test]
    fn query_as_txt_matches_core() -> Result<(), Box<dyn std::error::Error>> {
        let query = liquers_core::parse::parse_query("-R/a/b.txt")?;
        let simple = SimpleValue::Query {
            value: Arc::new(query.clone()),
        };
        let core = liquers_core::value::Value::Query(Arc::new(query));
        assert_eq!(simple.as_bytes("txt")?, core.as_bytes("txt")?);
        assert_eq!(
            SimpleValue::deserialize_from_bytes(&simple.as_bytes("txt")?, "Query", "txt")?,
            simple
        );
        Ok(())
    }

    /// `md` is written for `Text` only and reads back as the same `Text`.
    #[test]
    fn simple_value_text_round_trips_as_markdown() -> Result<(), Box<dyn std::error::Error>> {
        let text = SimpleValue::Text {
            value: "# Notes\n- one\n".to_string(),
        };
        let bytes = text.as_bytes("md")?;
        assert_eq!(bytes, b"# Notes\n- one\n");
        assert_eq!(
            SimpleValue::deserialize_from_bytes(&bytes, "Text", "md")?,
            text
        );
        assert!(SimpleValue::I32 { value: 7 }.as_bytes("md").is_err());
        Ok(())
    }

    // Non-finite floats in JSON (`specs/design/value-to-json-non-finite-float/`).

    fn same_float(a: f64, b: f64) -> bool {
        (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
    }

    fn same_floats(a: &SimpleValue, b: &SimpleValue) -> bool {
        match (a, b) {
            (SimpleValue::F64 { value: x }, SimpleValue::F64 { value: y }) => same_float(*x, *y),
            (SimpleValue::Array { value: xs }, SimpleValue::Array { value: ys }) => {
                xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same_floats(x, y))
            }
            (x, y) => x == y,
        }
    }

    /// AC-5
    #[test]
    fn simple_value_try_into_json_value_refuses_non_finite() {
        use liquers_core::error::ErrorType;
        for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let direct = SimpleValue::F64 { value: x }.try_into_json_value();
            assert!(matches!(direct, Err(ref e) if e.error_type == ErrorType::ConversionError));
            let nested = SimpleValue::Array {
                value: vec![SimpleValue::F64 { value: x }],
            }
            .try_into_json_value();
            assert!(matches!(nested, Err(ref e) if e.error_type == ErrorType::ConversionError));
            // Through the library's `Value` (`CombinedValue<SimpleValue, ExtValue>`).
            let combined = crate::value::Value::from_f64(x).try_into_json_value();
            assert!(matches!(combined, Err(ref e) if e.error_type == ErrorType::ConversionError));
        }
    }

    /// AC-4
    #[test]
    fn simple_value_json_finite_floats_unchanged() -> Result<(), Box<dyn std::error::Error>> {
        for x in [1.5, -0.0, f64::MAX] {
            let v = SimpleValue::F64 { value: x };
            assert_eq!(v.try_into_json_value()?, serde_json::json!(x));
            assert_eq!(v.as_bytes("json")?, serde_json::to_vec(&x)?);
            let array = SimpleValue::Array { value: vec![v] };
            let written = String::from_utf8(array.as_bytes("json")?)?;
            assert!(written.contains(&serde_json::to_string(&x)?), "{written}");
        }
        Ok(())
    }

    /// AC-8, AC-11
    #[test]
    fn simple_value_json_non_finite_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        for (x, token) in [
            (f64::NAN, "\"NaN\""),
            (f64::INFINITY, "\"Infinity\""),
            (f64::NEG_INFINITY, "\"-Infinity\""),
        ] {
            let scalar = SimpleValue::F64 { value: x };
            let written = scalar.as_bytes("json")?;
            assert_eq!(written, token.as_bytes());
            let back = SimpleValue::deserialize_from_bytes(&written, "F64", "json")?;
            assert!(same_floats(&scalar, &back), "{back:?}");

            let array = SimpleValue::Array {
                value: vec![SimpleValue::F64 { value: 1.0 }, scalar],
            };
            let written = array.as_bytes("json")?;
            assert!(String::from_utf8(written.clone())?.contains(token));
            let back = SimpleValue::deserialize_from_bytes(&written, "Array", "json")?;
            assert!(same_floats(&array, &back), "{back:?}");
        }
        Ok(())
    }

    /// AC-11: the form written before the fix reads as the array it was, not as its tag structure.
    #[test]
    fn simple_value_json_reads_legacy_null_float_in_array() -> Result<(), Box<dyn std::error::Error>>
    {
        let legacy = br#"{"Array":{"value":[{"F64":{"value":1.0}},{"F64":{"value":null}}]}}"#;
        let back = SimpleValue::deserialize_from_bytes(legacy, "Array", "json")?;
        let expected = SimpleValue::Array {
            value: vec![
                SimpleValue::F64 { value: 1.0 },
                SimpleValue::F64 { value: f64::NAN },
            ],
        };
        assert!(same_floats(&expected, &back), "{back:?}");
        Ok(())
    }

    /// AC-9
    #[test]
    fn simple_value_json_f64_reader_accepts_every_encoding(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use liquers_core::error::ErrorType;
        let read = |b: &[u8]| SimpleValue::deserialize_from_bytes(b, "F64", "json");
        for (bytes, expected) in [
            (&b"1.5"[..], 1.5),
            (b"1", 1.0),
            (b"\"NaN\"", f64::NAN),
            (b"\"Infinity\"", f64::INFINITY),
            (b"\"-Infinity\"", f64::NEG_INFINITY),
            (b"null", f64::NAN),
        ] {
            match read(bytes)? {
                SimpleValue::F64 { value } => assert!(same_float(value, expected)),
                other => panic!("{} read as {other:?}", String::from_utf8_lossy(bytes)),
            }
        }
        for bad in [&b"\"nan\""[..], b"\"abc\"", b"true", b"NaN"] {
            assert!(
                matches!(read(bad), Err(ref e) if e.error_type == ErrorType::SerializationError),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        assert_eq!(
            SimpleValue::deserialize_from_bytes(b"\"NaN\"", "Text", "json")?,
            SimpleValue::Text {
                value: "NaN".to_owned()
            }
        );
        Ok(())
    }
}
