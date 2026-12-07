//! Opaque values belonging to an *integrated language* runtime.
//!
//! A language integration — JavaScript in `liquers-web`, Starlark, Python — retains a handle to
//! one of its own values inside a Liquers value by implementing [`ForeignValue`] and storing it in
//! [`crate::value::ExtValue::Foreign`]. There is deliberately **one** variant for all languages
//! rather than one per language:
//!
//! - `liquers-lib` contains no language-specific code, and every `match` arm on the variant is a
//!   one-line delegation to this trait;
//! - adding a language costs no new variant and no new match arms, so an integration never has to
//!   edit this crate;
//! - languages are separated at *downcast* time via [`ForeignValue::as_any`], with
//!   [`ForeignValue::origin`] naming the runtime a value came from so a failed downcast produces a
//!   diagnostic rather than a bare conversion error.
//!
//! The thread bounds are the target-conditional `MaybeSend`/`MaybeSync` markers. On native they
//! resolve to `Send + Sync`, which `Py<PyAny>` and a frozen Starlark value satisfy; on `wasm32`
//! they are vacuous, which is what allows a `JsValue` — never `Send` on any target — to be stored.
//! Supertrait transitivity carries those bounds to the trait object, so `Arc<dyn ForeignValue>` is
//! `Send + Sync` on native and the variant needs no target gate.
//!
//! Templates and store handlers read a foreign value through [`ForeignValue::data_node`], which an
//! integration overrides with an adapter reading the language value in place (the `DATANODE`
//! feature of `specs/guides/LANGUAGE-INTEGRATION_GUIDE.md`).
//!
//! See `specs/design/liquers-web/phase2-architecture.md`, "Where the foreign value lives".

use liquers_core::error::{Error, ErrorType};
use std::borrow::Cow;

/// A value owned by an *integrated language* runtime, retained opaquely by Liquers.
///
/// Implementors live in the integration crate, not here.
pub trait ForeignValue:
    core::fmt::Debug
    + liquers_core::maybe_send::MaybeSend
    + liquers_core::maybe_send::MaybeSync
    + 'static
{
    /// Which language runtime produced this value — `"javascript"`, `"starlark"`, `"python"`.
    ///
    /// Carried so that a failed downcast can report where the value actually came from instead of
    /// reporting only that a conversion failed.
    fn origin(&self) -> &'static str;

    /// Object-safe downcast hook. An integration recovers its own concrete type with
    /// `value.as_any().downcast_ref::<MyOpaque>()`; `None` means the value belongs to a different
    /// language runtime.
    fn as_any(&self) -> &dyn core::any::Any;

    /// Stable type identifier, in the sense of `ValueInterface::identifier`.
    fn identifier(&self) -> Cow<'static, str>;

    /// Human-readable type name, typically the language's own name for the value's type.
    fn type_name(&self) -> Cow<'static, str>;

    /// Default file extension used when the value is written out.
    fn default_extension(&self) -> Cow<'static, str>;

    /// Default filename used when the value is written out.
    fn default_filename(&self) -> Cow<'static, str>;

    /// Default media type used when the value is served.
    fn default_media_type(&self) -> Cow<'static, str>;

    /// This value's type description — what the registry holds and what the write path checks.
    ///
    /// The default derives everything from the methods above and declares **no** data formats,
    /// which is right for a handle with no byte form: the write path exempts a formatless type
    /// from the format check exactly as it exempts a UI element. An implementation whose
    /// [`ForeignValue::as_bytes`] does produce bytes overrides this and adds
    /// `.with_data_formats([…])`, or the registry and the value would disagree about what the
    /// type can be written as.
    ///
    /// **This is the instance side of a fact with two spellings.** The registry is built before
    /// any value exists, so an integration also needs the same description *without* an
    /// instance — a free function in the integration crate. Both must read one identifier
    /// constant, and a unit test must assert they agree; the type system cannot enforce it,
    /// because a default body is type-checked with `Self: ?Sized` and so cannot call an
    /// associated function. See `specs/design/foreign-value-type-registration/`.
    fn type_info(&self) -> liquers_core::type_system::TypeInfo {
        liquers_core::type_system::TypeInfo::new(self.identifier())
            .with_type_name(self.type_name())
            .with_defaults(
                // `default_data_format` derives from the extension, as `ValueInterface` does.
                self.default_extension(),
                self.default_extension(),
                self.default_media_type(),
                self.default_filename(),
            )
    }

    /// Text conversion, if the language can provide a faithful one.
    ///
    /// The default refuses: a coercion such as JavaScript's `String(obj)` is lossy and usually not
    /// what a caller means by "the text of this value".
    fn try_into_string(&self) -> Result<String, Error> {
        Err(Error::conversion_error(
            self.identifier().as_ref(),
            "string",
        ))
    }

    /// JSON conversion, if the language can provide a faithful one. Refuses by default.
    fn try_into_json_value(&self) -> Result<serde_json::Value, Error> {
        Err(Error::conversion_error(self.identifier().as_ref(), "JSON"))
    }

    /// This value as a data node, for templates and store handlers.
    ///
    /// Override with an adapter that reads the language value in place; the receiver is an `Arc`,
    /// so the node can own the payload and outlive the `Value` it came from. The default is the
    /// JSON snapshot when [`ForeignValue::try_into_json_value`] succeeds, and an opaque node
    /// otherwise — the default `ValueExtension::data_node` gives every other value without a node
    /// of its own. See `specs/design/foreign-value-data-node/`.
    fn data_node(self: std::sync::Arc<Self>) -> liquers_core::data_node::AnyNode {
        match self.try_into_json_value() {
            Ok(json) => liquers_core::data_node::AnyNode::from_json(json),
            Err(_) => liquers_core::data_node::AnyNode::opaque(),
        }
    }

    /// Byte serialization. Bytes plus a media type are the only sanctioned path across a store,
    /// a process or another language runtime.
    ///
    /// Refusing is a legitimate and expected implementation: the asset layer already tolerates it,
    /// falling back to a time-based version and to metadata-only persistence, so an unserializable
    /// foreign value degrades instead of failing evaluation.
    ///
    /// The refusal is a [`ErrorType::SerializationError`], not a `ConversionError`: this is the
    /// byte-serialization boundary, and the design assigns those two error types to different
    /// boundaries deliberately — a *structural* conversion refusal (`try_into_string`,
    /// `try_into_json_value`) is a `ConversionError`, while failing to produce bytes is a
    /// serialization failure. Keeping them distinct is what lets a caller tell "this value has no
    /// text form" apart from "this value cannot be persisted".
    fn as_bytes(&self, format: &str) -> Result<Vec<u8>, Error> {
        Err(Error::from_error(
            ErrorType::SerializationError,
            format!(
                "Serialization to {} not supported by {}",
                format,
                self.type_name()
            ),
        ))
    }
}

/// Rebuilds a foreign value from bytes its [`ForeignValue::as_bytes`] wrote, given the data format.
///
/// A plain `fn`, not a closure: a decoder captures nothing, so the registry stays a table of code
/// pointers with no lifetime or thread-bound concerns on any target.
pub type ForeignDecoder =
    fn(bytes: &[u8], data_format: &str) -> Result<std::sync::Arc<dyn ForeignValue>, Error>;

type DecoderTable = std::collections::HashMap<&'static str, ForeignDecoder>;

fn decoders() -> &'static std::sync::RwLock<DecoderTable> {
    static DECODERS: std::sync::OnceLock<std::sync::RwLock<DecoderTable>> =
        std::sync::OnceLock::new();
    DECODERS.get_or_init(|| std::sync::RwLock::new(DecoderTable::new()))
}

/// Registers the decoder for one foreign type identifier, replacing any earlier one.
///
/// **Process-global**, because [`liquers_core::value::ValueInterface::deserialize_from_bytes`] is a
/// static method with no environment to consult. Whether an environment may *use* the decoder is
/// decided by its type registry, not here: the read path treats a registered type that declares no
/// data formats as having no byte form and never reaches the decoder (see
/// `specs/design/liquers-py/phase2-architecture.md`).
pub fn register_foreign_decoder(identifier: &'static str, decoder: ForeignDecoder) {
    // A poisoned lock means a writer panicked mid-insert into a map of `fn` pointers, which leaves
    // it consistent; recovering the guard is therefore safe.
    let mut table = match decoders().write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    table.insert(identifier, decoder);
}

/// The decoder registered for `identifier`, if any.
pub fn foreign_decoder(identifier: &str) -> Option<ForeignDecoder> {
    let table = match decoders().read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    table.get(identifier).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    const MOCK_TYPE_IDENTIFIER: &str = "mock.Value";

    /// A foreign value with no byte form — the ordinary case, and what `JsOpaque` is.
    #[derive(Debug)]
    struct Opaque;

    impl ForeignValue for Opaque {
        fn origin(&self) -> &'static str {
            "mock"
        }
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn identifier(&self) -> Cow<'static, str> {
            MOCK_TYPE_IDENTIFIER.into()
        }
        fn type_name(&self) -> Cow<'static, str> {
            "MockObject".into()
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
    }

    /// A foreign value that *can* serialize, and therefore overrides `type_info`.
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
        fn as_bytes(&self, _format: &str) -> Result<Vec<u8>, Error> {
            Ok(b"{}".to_vec())
        }
    }

    /// A foreign value whose language gives a faithful text and JSON form (a Python dataclass,
    /// say).
    #[derive(Debug)]
    struct Faithful;

    impl ForeignValue for Faithful {
        fn origin(&self) -> &'static str {
            "mock"
        }
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn identifier(&self) -> Cow<'static, str> {
            "mock.Faithful".into()
        }
        fn type_name(&self) -> Cow<'static, str> {
            "MockFaithful".into()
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
        fn try_into_string(&self) -> Result<String, Error> {
            Ok("point(1,2)".to_string())
        }
        fn try_into_json_value(&self) -> Result<serde_json::Value, Error> {
            Ok(serde_json::json!({"x": 1, "y": 2}))
        }
    }

    fn foreign(value: std::sync::Arc<dyn ForeignValue>) -> crate::value::Value {
        crate::value::Value::Extended(crate::value::ExtValue::Foreign { value })
    }

    /// AC-1 of `foreign-value-text-json-delegation`: the JSON hook is reached through `Value`.
    #[test]
    fn foreign_json_hook_is_delegated() -> Result<(), Error> {
        use liquers_core::value::ValueInterface;
        let value = foreign(std::sync::Arc::new(Faithful));
        assert_eq!(
            value.try_into_json_value()?,
            serde_json::json!({"x": 1, "y": 2})
        );
        Ok(())
    }

    /// AC-2: the text hook is reached, in both the plain and the option form.
    #[test]
    fn foreign_text_hook_is_delegated() -> Result<(), Error> {
        use liquers_core::value::ValueInterface;
        let value = foreign(std::sync::Arc::new(Faithful));
        assert_eq!(value.try_into_string()?, "point(1,2)");
        assert_eq!(
            value.try_into_string_option()?,
            Some("point(1,2)".to_string())
        );
        Ok(())
    }

    /// AC-3: a foreign value keeping the default hooks still refuses, naming its identifier.
    #[test]
    fn default_foreign_hooks_still_refuse() {
        use liquers_core::value::ValueInterface;
        let value = foreign(std::sync::Arc::new(Opaque));
        for error in [
            value.try_into_string().err(),
            value.try_into_json_value().err(),
        ] {
            let error = error.expect("an opaque foreign value has no text or JSON form");
            assert_eq!(error.error_type, ErrorType::ConversionError);
            assert!(
                error.message.contains(MOCK_TYPE_IDENTIFIER),
                "{}",
                error.message
            );
        }
    }

    /// A foreign value whose integration answers as a data node with its own adapter.
    #[derive(Debug)]
    struct Mapped {
        name: String,
    }

    impl ForeignValue for Mapped {
        fn origin(&self) -> &'static str {
            "mock"
        }
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn identifier(&self) -> Cow<'static, str> {
            "mock.Mapped".into()
        }
        fn type_name(&self) -> Cow<'static, str> {
            "MockMapped".into()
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
        fn data_node(self: std::sync::Arc<Self>) -> liquers_core::data_node::AnyNode {
            liquers_core::data_node::AnyNode::from_json(serde_json::json!({"name": self.name}))
        }
    }

    /// The text of field `name` of a map node.
    fn field_text(node: &liquers_core::data_node::AnyNode, name: &str) -> Option<String> {
        let node = node.as_sync().ok()?;
        let field = node.get(name)?;
        let text = field.node().scalar()?.to_text().into_owned();
        Some(text)
    }

    /// `foreign-value-data-node` AC-1: an overridden hook is reached through `Value::data_node`.
    #[test]
    fn foreign_data_node_hook_is_delegated() {
        use liquers_core::data_node::NodeKind;
        use liquers_core::value::ValueInterface;
        let value = std::sync::Arc::new(foreign(std::sync::Arc::new(Mapped {
            name: "Ada".to_string(),
        })));
        let node = crate::value::Value::data_node(value);
        assert_eq!(node.kind(), NodeKind::Map);
        assert_eq!(field_text(&node, "name").as_deref(), Some("Ada"));
    }

    /// AC-2: without an override, a value with a faithful JSON form answers with its snapshot,
    /// both directly and through `Value`.
    #[test]
    fn foreign_data_node_defaults_to_json_snapshot() {
        use liquers_core::data_node::NodeKind;
        use liquers_core::value::ValueInterface;
        let direct: std::sync::Arc<dyn ForeignValue> = std::sync::Arc::new(Faithful);
        let node = direct.data_node();
        assert_eq!(node.kind(), NodeKind::Map);
        assert_eq!(field_text(&node, "x").as_deref(), Some("1"));

        let value = std::sync::Arc::new(foreign(std::sync::Arc::new(Faithful)));
        assert_eq!(crate::value::Value::data_node(value).kind(), NodeKind::Map);
    }

    /// AC-3: a value with neither hook stays opaque, as `JsOpaque` and `PyObjectValue` do.
    #[test]
    fn foreign_data_node_defaults_to_opaque() {
        use liquers_core::data_node::NodeKind;
        use liquers_core::value::ValueInterface;
        let value = std::sync::Arc::new(foreign(std::sync::Arc::new(Opaque)));
        assert_eq!(
            crate::value::Value::data_node(value).kind(),
            NodeKind::Opaque
        );
    }

    /// AC-4: the node still answers after the `Value` it came from is dropped.
    #[test]
    fn foreign_data_node_owns_its_payload() {
        use liquers_core::value::ValueInterface;
        let value = std::sync::Arc::new(foreign(std::sync::Arc::new(Mapped {
            name: "Ada".to_string(),
        })));
        let node = crate::value::Value::data_node(value.clone());
        drop(value);
        assert_eq!(field_text(&node, "name").as_deref(), Some("Ada"));
    }

    /// `fvt3.1` — the default derives from the value's own methods and declares no formats.
    #[test]
    fn the_default_type_info_derives_from_the_value() {
        let info = Opaque.type_info();

        assert_eq!(info.type_identifier, MOCK_TYPE_IDENTIFIER);
        assert_eq!(info.type_name, "MockObject");
        assert_eq!(info.default_data_format, "json");
        assert_eq!(info.default_extension, "json");
        assert_eq!(info.default_media_type, "application/json");
        assert_eq!(info.default_filename, "value.json");
        assert!(
            info.supported_data_formats.is_empty(),
            "a handle with no byte form declares no formats, which is what exempts it from the \
             write path's format check"
        );
        assert!(
            !info.supports_data_format("json"),
            "and it therefore supports nothing, even its own default"
        );
    }

    /// `fvt3.2` — an implementation that serializes can declare what `as_bytes` accepts.
    #[test]
    fn an_implementation_that_serializes_can_declare_formats() {
        let info = Serializable.type_info();

        assert!(info.supports_data_format("json"));
        assert!(!info.supports_data_format("parquet"));
    }

    fn decode_serializable(
        bytes: &[u8],
        data_format: &str,
    ) -> Result<std::sync::Arc<dyn ForeignValue>, Error> {
        if bytes == b"{}" && data_format == "json" {
            Ok(std::sync::Arc::new(Serializable))
        } else {
            Err(Error::from_error(
                ErrorType::SerializationError,
                "unexpected bytes".to_string(),
            ))
        }
    }

    /// A registered decoder is found by its identifier and rebuilds the value `as_bytes` wrote.
    #[test]
    fn decoder_rebuilds_registered_identifier() -> Result<(), Box<dyn std::error::Error>> {
        assert!(foreign_decoder("mock.Unregistered").is_none());
        register_foreign_decoder("mock.Serializable", decode_serializable);
        let decoder = foreign_decoder("mock.Serializable").ok_or("decoder not registered")?;
        let bytes = Serializable.as_bytes("json")?;
        let value = decoder(&bytes, "json")?;
        assert_eq!(value.identifier(), "mock.Serializable");
        assert!(value.as_any().downcast_ref::<Serializable>().is_some());
        Ok(())
    }

    /// The decoder is reached through `ExtValue::deserialize_from_bytes`, the path the store uses.
    #[test]
    fn ext_value_deserialization_consults_the_decoder() -> Result<(), Box<dyn std::error::Error>> {
        use crate::value::ExtValue;
        use liquers_core::value::DefaultValueSerializer;
        register_foreign_decoder("mock.Serializable", decode_serializable);
        let value =
            crate::value::Value::deserialize_from_bytes(b"{}", "mock.Serializable", "json")?;
        let crate::value::Value::Extended(ExtValue::Foreign { value }) = value else {
            return Err("expected a foreign value".into());
        };
        assert_eq!(value.identifier(), "mock.Serializable");
        Ok(())
    }

    /// The identifier reaches the description unchanged — the property the registry depends on.
    #[test]
    fn the_identifier_and_the_description_agree() {
        assert_eq!(Opaque.type_info().type_identifier, Opaque.identifier());
        assert_eq!(
            Serializable.type_info().type_identifier,
            Serializable.identifier()
        );
    }
}
