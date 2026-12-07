//! `CombinedValue`: a value type made of a base value and an extension.
//!
//! An application's value type is usually a [`CombinedValue`] of `liquers-core`'s base value and
//! an extension enum of its own (`liquers-lib`'s `ExtValue`). The base side carries data
//! (scalars, text, objects); the extension carries richer or live values (images, data frames,
//! UI elements, record views, foreign-language objects, value accessors). [`CombinedValue`]
//! implements `ValueInterface` by delegating to whichever side holds the value.
//!
//! # Main components
//!
//! - [`ValueExtension`]: what an extension implements: conversions it supports, its type
//!   descriptions, its data node, and the accessor hooks.
//! - [`CombinedValue`]: `Base` or `Extended`, with `ValueInterface` delegated by arm.
//!
//! The accessor hooks [`ValueExtension::erased_accessor`] and
//! [`ValueExtension::from_erased_accessor`] carry an accessor through a type-erased box, because a
//! generic extension cannot name `ValueAccessor<CombinedValue<B, Self>>`; `CombinedValue`
//! downcasts it back, which succeeds exactly when the accessor's value type is this one.
//!
//! # Where it is used
//!
//! - `liquers_lib::value::Value` is `CombinedValue<SimpleValue, ExtValue>`, the value type of
//!   every `liquers-lib` environment, of `liquers-py` and of `liquers-web`.
//!
//! # Related concepts
//!
//! - `liquers_core::value::ValueInterface`: the trait `CombinedValue` implements.
//! - `liquers_core::accessor`: the accessors `ExtValue::Accessor` holds.
//!
//! # Examples
//!
//! ```
//! use liquers_core::accessor::memory_accessor;
//! use liquers_core::{query::Query, value::ValueInterface};
//! use liquers_lib::value::Value;
//! let accessor = memory_accessor::<Value>(None, Query::new());
//! let value = Value::from_accessor(accessor.clone()).unwrap();
//! assert!(std::sync::Arc::ptr_eq(&value.try_into_accessor().unwrap(), &accessor));
//! ```
//!
//! - [Tests](https://github.com/orest-d/liquers/blob/main/liquers-lib/tests/value_type_system.rs):
//!   the identifiers and descriptions of every extended variant.

use serde_json;

use liquers_core::{
    command_metadata::CommandMetadata,
    metadata::AssetInfo,
    value::{DefaultValueSerializer, ValueInterface},
};

use liquers_core::error::Error;
use std::{borrow::Cow, convert::TryFrom, result::Result};

/// Extension payload carried by [`CombinedValue::Extended`].
///
/// The thread bounds are the target-conditional [`MaybeSend`]/[`MaybeSync`] markers rather
/// than hard `Send`/`Sync`, matching `liquers_core::value::ValueInterface`. On native they
/// still resolve to `Send + Sync`, so nothing changes there; on `wasm32` they are vacuous,
/// which is what allows an extension to hold a non-`Send` foreign-language handle such as
/// a `JsValue`. See `specs/design/liquers-web/phase1-high-level-design.md` decision 1.
pub trait ValueExtension:
    core::fmt::Debug
    + Clone
    + Sized
    + DefaultValueSerializer
    + liquers_core::maybe_send::MaybeSend
    + liquers_core::maybe_send::MaybeSync
    + 'static
{
    fn try_into_string(&self) -> Result<String, Error> {
        Err(Error::conversion_error(self.identifier(), "string"))
    }

    /// Try to get a `String`, allowing an extension to report "no value" instead of erroring.
    /// See [`ValueExtension::try_into_i64_option`].
    fn try_into_string_option(&self) -> Result<Option<String>, Error> {
        self.try_into_string().map(Some)
    }

    /// Try to get an `i32` out.
    ///
    /// Default-refuses, exactly as `CombinedValue`'s `ValueInterface::try_into_i32` refused every
    /// extended value before this hook existed — see
    /// `specs/issues/EXTENDED-VALUES-CANNOT-BIND-TO-SCALAR-ARGUMENTS.md`. An extension overrides
    /// this to let its values bind to an `i32` command argument.
    fn try_into_i32(&self) -> Result<i32, Error> {
        Err(Error::conversion_error(self.identifier(), "i32"))
    }

    /// Try to get an `i64` out. See [`ValueExtension::try_into_i32`].
    fn try_into_i64(&self) -> Result<i64, Error> {
        Err(Error::conversion_error(self.identifier(), "i64"))
    }

    /// Try to get an `i64`, allowing an extension to report "no value" instead of erroring.
    ///
    /// Mirrors [`liquers_core::value::ValueInterface::try_into_i64_option`]'s shape; the default
    /// simply wraps [`ValueExtension::try_into_i64`] in `Some`, since an extended value carries no
    /// generic "none" notion of its own (that lives on the base side of `CombinedValue`).
    fn try_into_i64_option(&self) -> Result<Option<i64>, Error> {
        self.try_into_i64().map(Some)
    }

    /// Try to get an `f64` out. See [`ValueExtension::try_into_i32`].
    fn try_into_f64(&self) -> Result<f64, Error> {
        Err(Error::conversion_error(self.identifier(), "f64"))
    }

    /// Try to get an `f64`, allowing an extension to report "no value" instead of erroring.
    /// See [`ValueExtension::try_into_i64_option`].
    fn try_into_f64_option(&self) -> Result<Option<f64>, Error> {
        self.try_into_f64().map(Some)
    }

    /// Try to get a `bool` out. See [`ValueExtension::try_into_i32`].
    fn try_into_bool(&self) -> Result<bool, Error> {
        Err(Error::conversion_error(self.identifier(), "bool"))
    }

    fn try_into_json_value(&self) -> Result<serde_json::Value, Error> {
        Err(Error::conversion_error(self.identifier(), "JSON"))
    }

    /// The value as a data node: what a template reads names, sections and placeholders from.
    ///
    /// Defaults to a JSON snapshot through [`ValueExtension::try_into_json_value`], or an opaque
    /// node when there is none. An extension whose values are large or tabular overrides it with a
    /// node that reads in place (`ExtValue` does for record views and polars frames).
    fn data_node(value: std::sync::Arc<Self>) -> liquers_core::data_node::AnyNode {
        match value.try_into_json_value() {
            Ok(json) => liquers_core::data_node::AnyNode::from_json(json),
            Err(_) => liquers_core::data_node::AnyNode::opaque(),
        }
    }
    /// The accessor this value holds, type-erased, so `CombinedValue` can return it as an
    /// accessor of itself. Default: none.
    fn erased_accessor(
        &self,
    ) -> Option<std::sync::Arc<dyn liquers_core::accessor::ErasedAccessor>> {
        None
    }
    /// A value holding the erased accessor, when it is an accessor of the value type this
    /// extension belongs to. Default: none.
    fn from_erased_accessor(
        _accessor: std::sync::Arc<dyn liquers_core::accessor::ErasedAccessor>,
    ) -> Option<Self> {
        None
    }
    /// Static self-description of every type this extension can hold.
    ///
    /// Concatenated with the base value's descriptions by `CombinedValue`, so the registry sees
    /// one flat identifier space regardless of which side a variant physically lives on.
    fn type_descriptions() -> Vec<liquers_core::type_system::TypeInfo> {
        Vec::new()
    }
    /// The description of *this* value's type.
    ///
    /// Mirrors [`liquers_core::value::ValueInterface::type_info`]: find this value's identifier
    /// among the extension's own descriptions, and otherwise build a description from the value's
    /// defaults. An extension holding a value whose description is not static — a foreign
    /// language handle — overrides this and delegates to the value itself.
    fn type_info(&self) -> liquers_core::type_system::TypeInfo {
        let identifier = self.identifier();
        Self::type_descriptions()
            .into_iter()
            .find(|info| info.type_identifier == identifier)
            .unwrap_or_else(|| {
                liquers_core::type_system::TypeInfo::new(identifier)
                    .with_type_name(self.type_name())
                    .with_defaults(
                        self.default_extension(),
                        self.default_extension(),
                        self.default_media_type(),
                        self.default_filename(),
                    )
            })
    }

    fn identifier(&self) -> Cow<'static, str>;
    fn type_name(&self) -> Cow<'static, str>;
    fn default_extension(&self) -> Cow<'static, str>;
    fn default_filename(&self) -> Cow<'static, str>;
    fn default_media_type(&self) -> Cow<'static, str>;
}

#[derive(Debug, Clone)]
pub enum CombinedValue<BaseValue: ValueInterface + Default, Ext: ValueExtension> {
    Base(BaseValue),
    Extended(Ext),
}

impl<BaseValue: ValueInterface + Default, Ext: ValueExtension> CombinedValue<BaseValue, Ext> {
    pub fn new_base(value: BaseValue) -> Self {
        CombinedValue::Base(value)
    }

    pub fn new_extended(value: Ext) -> Self {
        CombinedValue::Extended(value)
    }

    pub fn is_extended(&self) -> bool {
        matches!(self, CombinedValue::Extended(_))
    }

    pub fn as_extended(&self) -> Option<&Ext> {
        match self {
            CombinedValue::Extended(ext) => Some(ext),
            _ => None,
        }
    }

    pub fn is_base(&self) -> bool {
        matches!(self, CombinedValue::Base(_))
    }

    pub fn as_base(&self) -> Option<&BaseValue> {
        match self {
            CombinedValue::Base(base) => Some(base),
            _ => None,
        }
    }
}

impl<BaseValue: ValueInterface + Default, Ext: ValueExtension> Default
    for CombinedValue<BaseValue, Ext>
{
    fn default() -> Self {
        CombinedValue::Base(BaseValue::default())
    }
}

impl<BaseValue: ValueInterface + Default, Ext: ValueExtension> ValueInterface
    for CombinedValue<BaseValue, Ext>
{
    fn try_into_query(&self) -> Result<liquers_core::query::Query, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_query(),
            CombinedValue::Extended(_ext) => {
                Err(Error::conversion_error("extended value", "Query"))
            }
        }
    }
    fn none() -> Self {
        CombinedValue::Base(BaseValue::none())
    }

    fn is_none(&self) -> bool {
        if let CombinedValue::Base(base) = self {
            base.is_none()
        } else {
            false
        }
    }

    fn new(txt: &str) -> Self {
        CombinedValue::Base(BaseValue::new(txt))
    }

    fn try_into_string(&self) -> Result<String, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_string(),
            CombinedValue::Extended(ext) => ext.try_into_string(),
        }
    }

    /// Delegated for the same reason as [`Self::try_into_i64_option`]: inherited, a `RecordView`'s
    /// `Null` cell would read as the text `"None"`.
    fn try_into_string_option(&self) -> Result<Option<String>, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_string_option(),
            CombinedValue::Extended(ext) => ext.try_into_string_option(),
        }
    }

    fn try_into_i32(&self) -> Result<i32, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_i32(),
            CombinedValue::Extended(ext) => ext.try_into_i32(),
        }
    }

    fn try_into_json_value(&self) -> Result<serde_json::Value, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_json_value(),
            CombinedValue::Extended(ext) => ext.try_into_json_value(),
        }
    }

    /// Through [`ValueExtension::from_erased_accessor`]: only an extension of the value type the
    /// accessor reads and writes takes it.
    fn from_accessor(
        accessor: std::sync::Arc<dyn liquers_core::accessor::ValueAccessor<Self>>,
    ) -> Result<Self, Error> {
        let erased: std::sync::Arc<dyn liquers_core::accessor::ErasedAccessor> =
            std::sync::Arc::new(liquers_core::accessor::AccessorBox(accessor));
        Ext::from_erased_accessor(erased)
            .map(CombinedValue::Extended)
            .ok_or_else(|| {
                Error::not_supported("this value type cannot hold a value accessor".to_string())
            })
    }

    fn try_into_accessor(
        &self,
    ) -> Result<std::sync::Arc<dyn liquers_core::accessor::ValueAccessor<Self>>, Error> {
        let erased = match self {
            CombinedValue::Base(_) => None,
            CombinedValue::Extended(ext) => ext.erased_accessor(),
        };
        erased
            .and_then(|erased| {
                erased
                    .as_any()
                    .downcast_ref::<liquers_core::accessor::AccessorBox<Self>>()
                    .map(|boxed| boxed.0.clone())
            })
            .ok_or_else(|| Error::conversion_error(self.identifier(), "Accessor"))
    }

    /// Delegates by arm. The arm's payload is cloned into its own `Arc`, since the node must own
    /// it: cheap for an extension (its payloads are `Arc`s), one copy of the value for a base
    /// value.
    fn data_node(value: std::sync::Arc<Self>) -> liquers_core::data_node::AnyNode {
        match value.as_ref() {
            CombinedValue::Base(base) => BaseValue::data_node(std::sync::Arc::new(base.clone())),
            CombinedValue::Extended(ext) => Ext::data_node(std::sync::Arc::new(ext.clone())),
        }
    }

    fn type_descriptions() -> Vec<liquers_core::type_system::TypeInfo> {
        // Variant *placement* carries no type-system meaning: whether a type lives in the base
        // value or the extension is an implementation detail, so the two description sets are
        // simply concatenated into one flat identifier space.
        let mut descriptions = BaseValue::type_descriptions();
        descriptions.extend(Ext::type_descriptions());
        descriptions
    }

    /// Routes to whichever side holds the value, rather than searching the concatenated
    /// descriptions.
    ///
    /// For every statically described type the two are the same answer. They differ for a value
    /// whose description is only known at runtime: the default would miss it and fall back to a
    /// derivation with **no** supported formats, so a foreign value that can serialize would
    /// report `supports_data_format(..) == false` against a registry saying otherwise.
    fn type_info(&self) -> liquers_core::type_system::TypeInfo {
        match self {
            CombinedValue::Base(base) => base.type_info(),
            CombinedValue::Extended(ext) => ext.type_info(),
        }
    }

    fn identifier(&self) -> Cow<'static, str> {
        match self {
            CombinedValue::Base(base) => base.identifier(),
            CombinedValue::Extended(ext) => ext.identifier(),
        }
    }

    fn type_name(&self) -> Cow<'static, str> {
        match self {
            CombinedValue::Base(base) => base.type_name(),
            CombinedValue::Extended(ext) => ext.type_name(),
        }
    }

    fn default_extension(&self) -> Cow<'static, str> {
        match self {
            CombinedValue::Base(base) => base.default_extension(),
            CombinedValue::Extended(ext) => ext.default_extension(),
        }
    }

    fn default_filename(&self) -> Cow<'static, str> {
        match self {
            CombinedValue::Base(base) => base.default_filename(),
            CombinedValue::Extended(ext) => ext.default_filename(),
        }
    }

    fn default_media_type(&self) -> Cow<'static, str> {
        match self {
            CombinedValue::Base(base) => base.default_media_type(),
            CombinedValue::Extended(ext) => ext.default_media_type(),
        }
    }

    fn from_string(txt: String) -> Self {
        CombinedValue::Base(BaseValue::from_string(txt))
    }

    fn from_i32(n: i32) -> Self {
        CombinedValue::Base(BaseValue::from_i32(n))
    }

    fn from_i64(n: i64) -> Self {
        CombinedValue::Base(BaseValue::from_i64(n))
    }

    fn from_f64(n: f64) -> Self {
        CombinedValue::Base(BaseValue::from_f64(n))
    }

    fn from_bool(b: bool) -> Self {
        CombinedValue::Base(BaseValue::from_bool(b))
    }

    fn from_bytes(b: Vec<u8>) -> Self {
        CombinedValue::Base(BaseValue::from_bytes(b))
    }

    fn try_from_json_value(value: &serde_json::Value) -> Result<Self, Error> {
        Ok(CombinedValue::Base(BaseValue::try_from_json_value(value)?))
    }

    fn try_into_i64(&self) -> Result<i64, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_i64(),
            CombinedValue::Extended(ext) => ext.try_into_i64(),
        }
    }

    /// Delegated rather than inherited: the trait default asks `is_none()` — `false` for every
    /// extended value — and then `try_into_i64`, so an extension's own `None` answer (a
    /// `RecordView`'s `Null` cell) would be unreachable through `Value`.
    fn try_into_i64_option(&self) -> Result<Option<i64>, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_i64_option(),
            CombinedValue::Extended(ext) => ext.try_into_i64_option(),
        }
    }

    /// Delegated for the same reason as [`Self::try_into_i64_option`].
    fn try_into_f64_option(&self) -> Result<Option<f64>, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_f64_option(),
            CombinedValue::Extended(ext) => ext.try_into_f64_option(),
        }
    }

    fn try_into_bool(&self) -> Result<bool, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_bool(),
            CombinedValue::Extended(ext) => ext.try_into_bool(),
        }
    }

    fn try_into_f64(&self) -> Result<f64, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_f64(),
            CombinedValue::Extended(ext) => ext.try_into_f64(),
        }
    }
    fn try_into_key(&self) -> Result<liquers_core::query::Key, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_key(),
            _ => Err(Error::conversion_error(self.type_name(), "Key")),
        }
    }

    fn try_into_command_metadata(&self) -> Result<CommandMetadata, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_command_metadata(),
            _ => Err(Error::conversion_error(self.type_name(), "CommandMetadata")),
        }
    }

    fn try_into_bytes(&self) -> Result<Vec<u8>, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_bytes(),
            _ => Err(Error::conversion_error(self.type_name(), "bytes")),
        }
    }

    fn from_metadata(metadata: liquers_core::metadata::MetadataRecord) -> Self {
        CombinedValue::Base(BaseValue::from_metadata(metadata))
    }

    fn from_asset_info(asset_info: Vec<AssetInfo>) -> Self {
        CombinedValue::Base(BaseValue::from_asset_info(asset_info))
    }

    fn from_recipe(recipe: liquers_core::recipes::Recipe) -> Self {
        CombinedValue::Base(BaseValue::from_recipe(recipe))
    }

    fn try_into_pipeline(&self) -> Result<liquers_core::pipeline::Pipeline, Error> {
        match self {
            CombinedValue::Base(base) => base.try_into_pipeline(),
            CombinedValue::Extended(_) => {
                Err(Error::conversion_error(self.type_name(), "Pipeline"))
            }
        }
    }

    fn from_pipeline(pipeline: liquers_core::pipeline::Pipeline) -> Self {
        CombinedValue::Base(BaseValue::from_pipeline(pipeline))
    }

    fn from_command_metadata(command_metadata: CommandMetadata) -> Self {
        CombinedValue::Base(BaseValue::from_command_metadata(command_metadata))
    }

    fn from_query(query: &liquers_core::query::Query) -> Self {
        CombinedValue::Base(BaseValue::from_query(query))
    }

    fn from_key(key: &liquers_core::query::Key) -> Self {
        CombinedValue::Base(BaseValue::from_key(key))
    }
}

/*
impl<'a, B:ValueInterface + Default,E:ValueExtension> TryFrom<&'a CombinedValue<B,E>> for i32
where i32 : TryFrom<&'a B>
{
    type Error = Error;
    fn try_from(value: &CombinedValue<B,E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => i32::try_from(base),
            _ => Err(Error::conversion_error(value.type_name(), "i32")),
        }
    }
}
*/

/// Narrows an `f64` to `f32`, refusing rather than silently overflowing to infinity.
///
/// Precision loss from the narrowing itself is expected and not an error (that is what `as f32`
/// is for); what must not happen silently is a finite `f64` landing outside `f32`'s range. A
/// value that was already non-finite (`NaN`/`±inf`) narrows to its `f32` counterpart as usual.
fn narrow_f64_to_f32(value: f64) -> Result<f32, Error> {
    let narrowed = value as f32;
    if value.is_finite() && !narrowed.is_finite() {
        Err(Error::conversion_error(value, "f32"))
    } else {
        Ok(narrowed)
    }
}

/// Narrows an `i64` to `u32`, refusing out-of-range values instead of truncating.
fn narrow_i64_to_u32(value: i64) -> Result<u32, Error> {
    u32::try_from(value).map_err(|_| Error::conversion_error(value, "u32"))
}

/// Narrows an `i64` to `u8`, refusing out-of-range values instead of truncating.
fn narrow_i64_to_u8(value: i64) -> Result<u8, Error> {
    u8::try_from(value).map_err(|_| Error::conversion_error(value, "u8"))
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for i32
where
    i32: TryFrom<B, Error = Error>,
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => i32::try_from(base),
            CombinedValue::Extended(ext) => ext.try_into_i32(),
        }
    }
}

impl<B: ValueInterface + Default + From<i32>, E: ValueExtension> From<i32> for CombinedValue<B, E> {
    fn from(value: i32) -> CombinedValue<B, E> {
        CombinedValue::Base(B::from(value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> From<()> for CombinedValue<B, E> {
    fn from(_value: ()) -> CombinedValue<B, E> {
        CombinedValue::none()
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for i64
where
    i64: TryFrom<B, Error = Error>,
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => i64::try_from(base),
            CombinedValue::Extended(ext) => ext.try_into_i64(),
        }
    }
}

impl<B: ValueInterface + Default + From<i64>, E: ValueExtension> From<i64> for CombinedValue<B, E> {
    fn from(value: i64) -> CombinedValue<B, E> {
        CombinedValue::Base(B::from(value))
    }
}

impl<B: ValueInterface + Default + From<Vec<i64>>, E: ValueExtension> From<Vec<i64>>
    for CombinedValue<B, E>
{
    fn from(value: Vec<i64>) -> CombinedValue<B, E> {
        CombinedValue::Base(B::from(value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for f64
where
    f64: TryFrom<B, Error = Error>,
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => f64::try_from(base),
            CombinedValue::Extended(ext) => ext.try_into_f64(),
        }
    }
}

impl<B: ValueInterface + Default + From<f64>, E: ValueExtension> From<f64> for CombinedValue<B, E> {
    fn from(value: f64) -> CombinedValue<B, E> {
        CombinedValue::Base(B::from(value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for f32
where
    f32: TryFrom<B, Error = Error>,
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => f32::try_from(base),
            CombinedValue::Extended(ext) => narrow_f64_to_f32(ext.try_into_f64()?),
        }
    }
}

impl<B: ValueInterface + Default + From<f32>, E: ValueExtension> From<f32> for CombinedValue<B, E> {
    fn from(value: f32) -> CombinedValue<B, E> {
        CombinedValue::Base(B::from(value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for bool
where
    bool: TryFrom<B, Error = Error>,
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => bool::try_from(base),
            CombinedValue::Extended(ext) => ext.try_into_bool(),
        }
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for u32
where
    u32: TryFrom<B, Error = Error>,
{
    type Error = Error;

    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => u32::try_from(base),
            CombinedValue::Extended(ext) => narrow_i64_to_u32(ext.try_into_i64()?),
        }
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for u8
where
    u8: TryFrom<B, Error = Error>,
{
    type Error = Error;

    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => u8::try_from(base),
            CombinedValue::Extended(ext) => narrow_i64_to_u8(ext.try_into_i64()?),
        }
    }
}

/// The remaining integer widths, through `i64`: an out-of-range value is refused, not truncated.
macro_rules! impl_try_from_combined_value_narrowed {
    ($($t:ty),*) => {$(
        impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for $t
        where
            i64: TryFrom<B, Error = Error>,
        {
            type Error = Error;
            fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
                let wide = <i64 as TryFrom<CombinedValue<B, E>>>::try_from(value)?;
                <$t>::try_from(wide).map_err(|_| Error::conversion_error(wide, stringify!($t)))
            }
        }
    )*};
}
impl_try_from_combined_value_narrowed!(i8, i16, isize, u16, u64, usize);

/// `Option<T>` for the scalar types a `register_command!` argument may declare as optional; the
/// same list as `impl_try_from_value_option!` in `liquers-core/src/value.rs`.
macro_rules! impl_try_from_combined_value_option {
    ($($t:ty),*) => {$(
        impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>>
            for Option<$t>
        where
            $t: TryFrom<CombinedValue<B, E>, Error = Error>,
        {
            type Error = Error;
            fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
                if value.is_none() {
                    Ok(None)
                } else {
                    <$t>::try_from(value).map(Some)
                }
            }
        }
    )*};
}
impl_try_from_combined_value_option!(
    i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64, bool
);

/// What a `Key` command argument (`dir: Key = query "-R-key/."`) is read through: a key, a query
/// naming one, or text that parses as one.
impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>>
    for liquers_core::query::Key
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        value.try_into_key()
    }
}

impl<B: ValueInterface + Default + From<bool>, E: ValueExtension> From<bool>
    for CombinedValue<B, E>
{
    fn from(value: bool) -> CombinedValue<B, E> {
        CombinedValue::Base(B::from(value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> TryFrom<CombinedValue<B, E>> for String
where
    String: TryFrom<B, Error = Error>,
{
    type Error = Error;
    fn try_from(value: CombinedValue<B, E>) -> Result<Self, Self::Error> {
        match value {
            CombinedValue::Base(base) => String::try_from(base),
            CombinedValue::Extended(ext) => ext.try_into_string(),
        }
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> From<String> for CombinedValue<B, E> {
    fn from(value: String) -> CombinedValue<B, E> {
        CombinedValue::Base(B::new(&value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> From<&str> for CombinedValue<B, E> {
    fn from(value: &str) -> CombinedValue<B, E> {
        CombinedValue::Base(B::new(value))
    }
}

impl<B: ValueInterface + Default, E: ValueExtension> DefaultValueSerializer
    for CombinedValue<B, E>
{
    fn as_bytes(&self, format: &str) -> Result<Vec<u8>, Error> {
        match self {
            CombinedValue::Base(x) => x.as_bytes(format),
            CombinedValue::Extended(x) => x.as_bytes(format),
        }
    }
    fn deserialize_from_bytes(b: &[u8], type_identifier: &str, fmt: &str) -> Result<Self, Error> {
        // An identifier the extension declares is the extension's to read, and only its: the base
        // reads some formats whatever the identifier (`txt`, `json`, `yaml`), so asking it first
        // turned a `RecordView` written as JSON into an `Array`. A refusal here is final; falling
        // back to the base would produce a value of another type.
        // A foreign identifier with a registered decoder is the extension's too: it cannot be in
        // the static descriptions, and the base would otherwise read a `json` or `txt` payload as
        // its own value.
        if declares(&<E as ValueExtension>::type_descriptions(), type_identifier)
            || crate::value::foreign::foreign_decoder(type_identifier).is_some()
        {
            return E::deserialize_from_bytes(b, type_identifier, fmt).map(CombinedValue::Extended);
        }
        // Base identifiers, the empty identifier and identifiers nobody declares keep the base
        // first. The extension is still asked next, since it may infer a type from the format for
        // an empty identifier.
        match B::deserialize_from_bytes(b, type_identifier, fmt) {
            Ok(base) => Ok(CombinedValue::Base(base)),
            Err(base_err) => match E::deserialize_from_bytes(b, type_identifier, fmt) {
                Ok(ext) => Ok(CombinedValue::Extended(ext)),
                Err(ext_err) => {
                    // A file with no type identifier that neither half infers a type for (a
                    // hand-placed CSV) is its bytes; the command consuming it takes the format
                    // from the metadata. A named identifier keeps its refusal, so a broken stored
                    // value is not hidden as bytes, and the refusal comes from the half that
                    // owns the identifier.
                    if type_identifier.is_empty() {
                        Ok(CombinedValue::Base(B::from_bytes(b.to_vec())))
                    } else if declares(&<B as ValueInterface>::type_descriptions(), type_identifier)
                    {
                        Err(base_err)
                    } else {
                        Err(ext_err)
                    }
                }
            },
        }
    }
}

/// Whether `descriptions` declare `type_identifier`. The empty identifier ("not known") is never
/// declared.
fn declares(descriptions: &[liquers_core::type_system::TypeInfo], type_identifier: &str) -> bool {
    !type_identifier.is_empty()
        && descriptions
            .iter()
            .any(|info| info.type_identifier == type_identifier)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{ExtValue, Value};

    /// RUNTIME01 — the native adapter still satisfies the required thread bounds.
    ///
    /// `ValueExtension` was relaxed from a hard `Send + Sync` to the target-conditional
    /// `MaybeSend`/`MaybeSync` markers so that a `wasm32` build can carry a non-`Send`
    /// foreign-language handle. On native those markers must still resolve to `Send + Sync`;
    /// if the relaxation ever weakens the native build, this stops compiling.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn runtime01_native_adapter_satisfies_thread_bounds() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ExtValue>();
        assert_send_sync::<Value>();
        // The trait object behind ExtValue::Foreign must carry the bounds too, via
        // supertrait transitivity — this is what lets the variant be ungated.
        assert_send_sync::<std::sync::Arc<dyn crate::value::foreign::ForeignValue>>();
    }

    /// `fvt4.1` — a statically described type still resolves to its declared description.
    ///
    /// The routing added for foreign values must not change the answer for anything else.
    #[test]
    fn type_info_still_finds_a_described_type() {
        use crate::value::ExtValueInterface;
        use liquers_core::value::ValueInterface;

        let image = Value::new_extended(ExtValue::from_image(std::sync::Arc::new(
            image::DynamicImage::new_rgb8(1, 1),
        )));
        let info = image.type_info();

        assert_eq!(info.type_identifier, "Image");
        assert_eq!(info.default_data_format, "png");
        assert!(
            info.supports_data_format("png"),
            "the declared formats survive the delegation"
        );
    }

    /// A test-local extension that never overrides a scalar hook, so every scalar conversion
    /// falls through to `ValueExtension`'s default-refusing body
    /// (`EXTENDED-VALUES-CANNOT-BIND-TO-SCALAR-ARGUMENTS`).
    #[derive(Debug, Clone)]
    struct RefusingExtension;

    impl DefaultValueSerializer for RefusingExtension {
        fn as_bytes(&self, format: &str) -> Result<Vec<u8>, Error> {
            Err(Error::conversion_error("RefusingExtension", format))
        }
        fn deserialize_from_bytes(
            _b: &[u8],
            type_identifier: &str,
            _fmt: &str,
        ) -> Result<Self, Error> {
            Err(Error::conversion_error(
                type_identifier,
                "RefusingExtension",
            ))
        }
    }

    impl ValueExtension for RefusingExtension {
        fn identifier(&self) -> Cow<'static, str> {
            Cow::Borrowed("test.RefusingExtension")
        }
        fn type_name(&self) -> Cow<'static, str> {
            Cow::Borrowed("RefusingExtension")
        }
        fn default_extension(&self) -> Cow<'static, str> {
            Cow::Borrowed("bin")
        }
        fn default_filename(&self) -> Cow<'static, str> {
            Cow::Borrowed("value.bin")
        }
        fn default_media_type(&self) -> Cow<'static, str> {
            Cow::Borrowed("application/octet-stream")
        }
    }

    /// A test-local extension carrying an `i64`, exercising the scalar hooks an extension can
    /// implement to opt into binding as a scalar command argument.
    #[derive(Debug, Clone)]
    struct ScalarExtension(i64);

    impl DefaultValueSerializer for ScalarExtension {
        fn as_bytes(&self, _format: &str) -> Result<Vec<u8>, Error> {
            Ok(self.0.to_string().into_bytes())
        }
        /// Infers its type from the `csv` format when the identifier is empty, as the
        /// `DefaultValueSerializer` contract permits.
        fn deserialize_from_bytes(
            b: &[u8],
            type_identifier: &str,
            fmt: &str,
        ) -> Result<Self, Error> {
            match (type_identifier, fmt) {
                ("", "csv") => String::from_utf8_lossy(b)
                    .trim()
                    .parse::<i64>()
                    .map(ScalarExtension)
                    .map_err(|e| {
                        Error::conversion_error_with_message("csv", "i64", &e.to_string())
                    }),
                _ => Err(Error::conversion_error(type_identifier, "ScalarExtension")),
            }
        }
    }

    impl ValueExtension for ScalarExtension {
        fn try_into_string(&self) -> Result<String, Error> {
            Ok(self.0.to_string())
        }
        fn try_into_i32(&self) -> Result<i32, Error> {
            i32::try_from(self.0).map_err(|_| Error::conversion_error(self.0, "i32"))
        }
        fn try_into_i64(&self) -> Result<i64, Error> {
            Ok(self.0)
        }
        fn try_into_f64(&self) -> Result<f64, Error> {
            Ok(self.0 as f64)
        }
        fn try_into_bool(&self) -> Result<bool, Error> {
            Ok(self.0 != 0)
        }
        fn identifier(&self) -> Cow<'static, str> {
            Cow::Borrowed("test.ScalarExtension")
        }
        fn type_name(&self) -> Cow<'static, str> {
            Cow::Borrowed("ScalarExtension")
        }
        fn default_extension(&self) -> Cow<'static, str> {
            Cow::Borrowed("bin")
        }
        fn default_filename(&self) -> Cow<'static, str> {
            Cow::Borrowed("value.bin")
        }
        fn default_media_type(&self) -> Cow<'static, str> {
            Cow::Borrowed("application/octet-stream")
        }
    }

    type RefusingValue = CombinedValue<crate::value::SimpleValue, RefusingExtension>;
    type ScalarValue = CombinedValue<crate::value::SimpleValue, ScalarExtension>;

    /// A file with no type identifier in a format neither half parses is read as bytes, so a
    /// hand-placed CSV or image stays loadable.
    #[test]
    fn untyped_file_neither_half_reads_is_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = b"a,b\n1,2\n";
        for format in ["csv", "png", "parquet"] {
            let back = RefusingValue::deserialize_from_bytes(bytes, "", format)?;
            assert_eq!(back.try_into_bytes()?, bytes.to_vec(), "\"\" as {format}");
            assert!(matches!(back, CombinedValue::Base(_)), "\"\" as {format}");
        }
        Ok(())
    }

    /// The bytes fallback runs only after the extension refused: an extension that infers a type
    /// from the format for an empty identifier still gets the file.
    #[test]
    fn untyped_file_goes_to_an_inferring_extension_first() -> Result<(), Box<dyn std::error::Error>>
    {
        let back = ScalarValue::deserialize_from_bytes(b"42", "", "csv")?;
        assert!(matches!(back, CombinedValue::Extended(ScalarExtension(42))));
        Ok(())
    }

    /// A named identifier keeps its refusal: a broken stored value is not hidden as bytes.
    #[test]
    fn named_identifier_neither_half_reads_still_refuses() {
        assert!(RefusingValue::deserialize_from_bytes(b"a,b", "Image", "png").is_err());
        assert!(RefusingValue::deserialize_from_bytes(b"a,b", "I32", "csv").is_err());
    }

    /// A test-local extension that declares its identifier, `test.Declared`, in `json`, and reads
    /// any `json` as itself. Every other format is refused.
    #[derive(Debug, Clone)]
    struct DeclaringExtension;

    impl DefaultValueSerializer for DeclaringExtension {
        fn as_bytes(&self, _format: &str) -> Result<Vec<u8>, Error> {
            Ok(b"[]".to_vec())
        }
        fn deserialize_from_bytes(
            _b: &[u8],
            type_identifier: &str,
            fmt: &str,
        ) -> Result<Self, Error> {
            match fmt {
                "json" => Ok(DeclaringExtension),
                other => Err(Error::conversion_error_with_message(
                    type_identifier,
                    "DeclaringExtension",
                    &format!("format {other} is not read"),
                )),
            }
        }
    }

    impl ValueExtension for DeclaringExtension {
        fn type_descriptions() -> Vec<liquers_core::type_system::TypeInfo> {
            vec![liquers_core::type_system::TypeInfo::new("test.Declared")
                .with_type_name("declared")
                .with_data_format("json")]
        }
        fn identifier(&self) -> Cow<'static, str> {
            Cow::Borrowed("test.Declared")
        }
        fn type_name(&self) -> Cow<'static, str> {
            Cow::Borrowed("declared")
        }
        fn default_extension(&self) -> Cow<'static, str> {
            Cow::Borrowed("json")
        }
        fn default_filename(&self) -> Cow<'static, str> {
            Cow::Borrowed("value.json")
        }
        fn default_media_type(&self) -> Cow<'static, str> {
            Cow::Borrowed("application/json")
        }
    }

    type DeclaringValue = CombinedValue<crate::value::SimpleValue, DeclaringExtension>;

    /// AC-1, AC-4: an identifier the extension declares goes to the extension, although the base
    /// would read the same `json` as plain JSON.
    #[test]
    fn declared_identifier_is_read_by_the_extension_even_when_the_base_could(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let back = DeclaringValue::deserialize_from_bytes(b"[1, 2, 3]", "test.Declared", "json")?;
        assert!(matches!(back, CombinedValue::Extended(DeclaringExtension)));
        Ok(())
    }

    /// AC-3, AC-4: the extension's refusal is final; the base, which reads any `txt` as text, is
    /// not asked.
    #[test]
    fn declared_identifier_keeps_the_extension_refusal() {
        let result = DeclaringValue::deserialize_from_bytes(b"[1, 2, 3]", "test.Declared", "txt");
        let error = result.expect_err("a declared identifier must not read as Text");
        assert!(
            error.to_string().contains("DeclaringExtension"),
            "the refusal is the extension's: {error}"
        );
    }

    /// AC-5: base identifiers and the empty identifier still go to the base first.
    #[test]
    fn undeclared_and_base_identifiers_read_as_before() -> Result<(), Box<dyn std::error::Error>> {
        use crate::value::SimpleValue;

        let untyped = DeclaringValue::deserialize_from_bytes(b"[1, 2, 3]", "", "json")?;
        assert!(matches!(
            untyped,
            CombinedValue::Base(SimpleValue::Array { .. })
        ));
        let text = DeclaringValue::deserialize_from_bytes(b"[1, 2, 3]", "Text", "txt")?;
        assert!(matches!(
            text,
            CombinedValue::Base(SimpleValue::Text { .. })
        ));
        let csv = DeclaringValue::deserialize_from_bytes(b"a,b", "", "csv")?;
        assert!(matches!(
            csv,
            CombinedValue::Base(SimpleValue::Bytes { .. })
        ));
        Ok(())
    }

    /// AC-6: an identifier nobody declares, refused by both halves, reports the extension's error.
    #[test]
    fn undeclared_identifier_refusal_comes_from_the_extension() {
        let error = RefusingValue::deserialize_from_bytes(b"a,b", "test.Unknown", "csv")
            .expect_err("nobody reads test.Unknown");
        assert!(
            error.to_string().contains("RefusingExtension"),
            "the refusal is the extension's: {error}"
        );
    }

    /// AC-6: a base identifier refused by both halves reports the base's error.
    #[test]
    fn base_identifier_refusal_comes_from_the_base() {
        let error = RefusingValue::deserialize_from_bytes(b"a,b", "I32", "csv")
            .expect_err("I32 is not read as csv");
        assert!(
            !error.to_string().contains("RefusingExtension"),
            "the refusal is the base's: {error}"
        );
    }

    /// `EXTENDED-VALUES-CANNOT-BIND-TO-SCALAR-ARGUMENTS`: a refusing extension errors identically
    /// through `ValueInterface` and through `TryFrom`, for every scalar type.
    #[test]
    fn refusing_extension_agrees_on_i32_via_value_interface_and_try_from() {
        let value = RefusingValue::new_extended(RefusingExtension);
        let via_interface = value.try_into_i32();
        let via_try_from = i32::try_from(value);
        assert!(via_interface.is_err());
        assert!(via_try_from.is_err());
    }

    #[test]
    fn refusing_extension_agrees_on_i64_via_value_interface_and_try_from() {
        let value = RefusingValue::new_extended(RefusingExtension);
        let via_interface = value.try_into_i64();
        let via_try_from = i64::try_from(value);
        assert!(via_interface.is_err());
        assert!(via_try_from.is_err());
    }

    #[test]
    fn refusing_extension_agrees_on_f64_via_value_interface_and_try_from() {
        let value = RefusingValue::new_extended(RefusingExtension);
        let via_interface = value.try_into_f64();
        let via_try_from = f64::try_from(value);
        assert!(via_interface.is_err());
        assert!(via_try_from.is_err());
    }

    #[test]
    fn refusing_extension_agrees_on_bool_via_value_interface_and_try_from() {
        let value = RefusingValue::new_extended(RefusingExtension);
        let via_interface = value.try_into_bool();
        let via_try_from = bool::try_from(value);
        assert!(via_interface.is_err());
        assert!(via_try_from.is_err());
    }

    #[test]
    fn refusing_extension_agrees_on_string_via_value_interface_and_try_from() {
        let value = RefusingValue::new_extended(RefusingExtension);
        let via_interface = value.try_into_string();
        let via_try_from = String::try_from(value);
        assert!(via_interface.is_err());
        assert!(via_try_from.is_err());
    }

    /// A refusing extension also refuses the narrower `f32`/`u32`/`u8` `TryFrom` impls, which
    /// route through the `f64`/`i64` hooks.
    #[test]
    fn refusing_extension_refuses_narrower_scalar_try_from_impls() {
        assert!(f32::try_from(RefusingValue::new_extended(RefusingExtension)).is_err());
        assert!(u32::try_from(RefusingValue::new_extended(RefusingExtension)).is_err());
        assert!(u8::try_from(RefusingValue::new_extended(RefusingExtension)).is_err());
    }

    /// An extension that implements the scalar hooks binds through both paths, and the two
    /// agree — the contract the issue is named after.
    #[test]
    fn scalar_extension_agrees_on_i32_via_value_interface_and_try_from() {
        let via_interface = ScalarValue::new_extended(ScalarExtension(42)).try_into_i32();
        let via_try_from = i32::try_from(ScalarValue::new_extended(ScalarExtension(42)));
        assert_eq!(via_interface.unwrap(), 42);
        assert_eq!(via_try_from.unwrap(), 42);
    }

    #[test]
    fn scalar_extension_agrees_on_i64_via_value_interface_and_try_from() {
        let via_interface = ScalarValue::new_extended(ScalarExtension(42)).try_into_i64();
        let via_try_from = i64::try_from(ScalarValue::new_extended(ScalarExtension(42)));
        assert_eq!(via_interface.unwrap(), 42);
        assert_eq!(via_try_from.unwrap(), 42);
    }

    #[test]
    fn scalar_extension_agrees_on_f64_via_value_interface_and_try_from() {
        let via_interface = ScalarValue::new_extended(ScalarExtension(42)).try_into_f64();
        let via_try_from = f64::try_from(ScalarValue::new_extended(ScalarExtension(42)));
        assert_eq!(via_interface.unwrap(), 42.0);
        assert_eq!(via_try_from.unwrap(), 42.0);
    }

    #[test]
    fn scalar_extension_agrees_on_bool_via_value_interface_and_try_from() {
        let via_interface = ScalarValue::new_extended(ScalarExtension(1)).try_into_bool();
        let via_try_from = bool::try_from(ScalarValue::new_extended(ScalarExtension(1)));
        assert!(via_interface.unwrap());
        assert!(via_try_from.unwrap());
    }

    #[test]
    fn scalar_extension_agrees_on_string_via_value_interface_and_try_from() {
        let via_interface = ScalarValue::new_extended(ScalarExtension(42)).try_into_string();
        let via_try_from = String::try_from(ScalarValue::new_extended(ScalarExtension(42)));
        assert_eq!(via_interface.unwrap(), "42");
        assert_eq!(via_try_from.unwrap(), "42");
    }

    /// The narrower `f32`/`u32`/`u8` `TryFrom` impls also reach the extension, via the
    /// `f64`/`i64` hooks with a checked narrowing conversion.
    #[test]
    fn scalar_extension_binds_through_the_narrower_try_from_impls() {
        assert_eq!(
            f32::try_from(ScalarValue::new_extended(ScalarExtension(42))).unwrap(),
            42.0f32
        );
        assert_eq!(
            u32::try_from(ScalarValue::new_extended(ScalarExtension(42))).unwrap(),
            42u32
        );
        assert_eq!(
            u8::try_from(ScalarValue::new_extended(ScalarExtension(42))).unwrap(),
            42u8
        );
    }

    /// A narrower `TryFrom` impl still refuses an out-of-range value rather than truncating it
    /// silently — the checked-narrowing half of the contract.
    #[test]
    fn scalar_extension_narrowing_refuses_out_of_range_values_instead_of_truncating() {
        // 2^40 does not fit in u32, and is nowhere near a "silently truncated" small number.
        let too_big: i64 = 1i64 << 40;
        assert!(u32::try_from(ScalarValue::new_extended(ScalarExtension(too_big))).is_err());
        // 300 does not fit in u8 (max 255); a silent truncation would give 44.
        assert!(u8::try_from(ScalarValue::new_extended(ScalarExtension(300))).is_err());

        // f64::MAX does not fit in f32; a silent truncation would give infinity with no error.
        // `ScalarExtension` carries an `i64`, so the f32 narrowing itself (shared by every
        // extension through `narrow_f64_to_f32`) is exercised directly here.
        assert!(narrow_f64_to_f32(f64::MAX).is_err());
        assert!(narrow_f64_to_f32(1.0).is_ok());
    }

    /// The `_option` hooks default to wrapping the non-option hook in `Some`, so a refusing
    /// extension still errors (there is no "none" reading to fall back to) and an implementing
    /// extension's answer round-trips through `Some`.
    #[test]
    fn option_hooks_default_to_wrapping_the_scalar_hook() {
        assert!(RefusingExtension.try_into_i64_option().is_err());
        assert!(RefusingExtension.try_into_f64_option().is_err());
        assert!(RefusingExtension.try_into_string_option().is_err());
        assert_eq!(ScalarExtension(42).try_into_i64_option().unwrap(), Some(42));
        assert_eq!(
            ScalarExtension(42).try_into_string_option().unwrap(),
            Some("42".to_string())
        );
        assert_eq!(
            ScalarExtension(42).try_into_f64_option().unwrap(),
            Some(42.0)
        );
    }

    /// `fvt4.2` — a foreign value reports its own description, not the generic fallback.
    ///
    /// The fallback would declare no supported formats. This mock declares one, so the two
    /// answers are distinguishable and the test fails if the delegation is removed.
    #[test]
    fn type_info_delegates_to_the_foreign_value() {
        use crate::value::foreign::ForeignValue;
        use liquers_core::value::ValueInterface;
        use std::borrow::Cow;

        #[derive(Debug)]
        struct Serializable;

        impl ForeignValue for Serializable {
            fn origin(&self) -> &'static str {
                "mock"
            }
            fn as_any(&self) -> &dyn core::any::Any {
                self
            }
            fn identifier(&self) -> Cow<'static, str> {
                "mock.Serializable".into()
            }
            fn type_name(&self) -> Cow<'static, str> {
                "MockSerializable".into()
            }
            fn default_extension(&self) -> Cow<'static, str> {
                "json".into()
            }
            fn default_filename(&self) -> Cow<'static, str> {
                "value.json".into()
            }
            fn default_media_type(&self) -> Cow<'static, str> {
                "application/json".into()
            }
            fn type_info(&self) -> liquers_core::type_system::TypeInfo {
                liquers_core::type_system::TypeInfo::new(self.identifier())
                    .with_type_name(self.type_name())
                    .with_defaults("json", "json", "application/json", "value.json")
                    .with_data_formats(["json"])
            }
        }

        let value = Value::new_extended(ExtValue::Foreign {
            value: std::sync::Arc::new(Serializable),
        });
        let info = value.type_info();

        assert_eq!(info.type_identifier, "mock.Serializable");
        assert_eq!(info.type_name, "MockSerializable");
        assert!(
            info.supports_data_format("json"),
            "the foreign value's own declared formats must reach the caller; the generic \
             fallback would have declared none"
        );
        assert!(
            value.supports_data_format("json"),
            "and ValueInterface::supports_data_format, which consults type_info, agrees"
        );
    }

    /// AC-5 of `simple-value-i32-json-read`: the combined value reads a JSON `I32` as `I32`.
    #[test]
    fn combined_value_reads_json_i32_as_i32() -> Result<(), Box<dyn std::error::Error>> {
        use liquers_core::value::{DefaultValueSerializer, ValueInterface};
        let value = Value::new_base(crate::value::simple::SimpleValue::I32 { value: 3 });
        let bytes = value.as_bytes("json")?;
        let back = Value::deserialize_from_bytes(&bytes, "I32", "json")?;
        assert_eq!(back.identifier(), "I32");
        assert_eq!(back.try_into_i32()?, 3);
        Ok(())
    }
}
