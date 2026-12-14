//! The parser and code generator behind `register_command!`.
//!
//! It parses the macro's DSL (the function signature, parameter metadata such as defaults,
//! `gui:` hints and `enum:` alternatives, and the command-level statements) and emits the wrapper
//! function and the `CommandMetadata` registration. Numeric literals anywhere in the DSL may carry
//! a leading minus (`FloatSlider(-3.0, 3.0, 0.05)`, `= -1`): Rust literals are unsigned, so the
//! sign is read as a separate `-` token. The DSL is specified in
//! `specs/reference/REGISTER_COMMAND_FSD.md`.

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::parse_macro_input;

/// Parses an integer literal with an optional leading minus.
///
/// A Rust literal carries no sign: `-10` reaches the macro as the tokens `-` and `10`, so a
/// plain `syn::LitInt` refuses it. Used wherever the DSL takes a numeric literal (default and
/// enum values, the bounds and step of `IntegerRange` / `IntegerSlider`).
fn parse_signed_i64(input: ParseStream) -> syn::Result<i64> {
    let negative = input.parse::<Option<syn::Token![-]>>()?.is_some();
    let lit: syn::LitInt = input.parse()?;
    if negative {
        // Parse the digits with the sign attached, so `-9223372036854775808` (i64::MIN) is accepted.
        let digits = lit.base10_digits();
        format!("-{}", digits)
            .parse::<i64>()
            .map_err(|e| syn::Error::new(lit.span(), e))
    } else {
        lit.base10_parse::<i64>()
    }
}

/// Parses the optional trailing `, strict` of a range GUI hint (`IntegerSlider(0, 10, 1, strict)`):
/// the editor then clamps what the user enters. Any other word is an error naming `strict`.
fn parse_strict(input: ParseStream) -> syn::Result<bool> {
    if input.is_empty() {
        return Ok(false);
    }
    input.parse::<syn::Token![,]>()?;
    let word: syn::Ident = input.parse()?;
    if word != "strict" {
        return Err(syn::Error::new(word.span(), "expected `strict`"));
    }
    Ok(true)
}

/// Parses a float with an optional leading minus; an integer literal is accepted too, so
/// `FloatSlider(-3, 3, 0.5)` means `FloatSlider(-3.0, 3.0, 0.5)`.
fn parse_signed_f64(input: ParseStream) -> syn::Result<f64> {
    let negative = input.parse::<Option<syn::Token![-]>>()?.is_some();
    let value = if input.peek(syn::LitInt) {
        input.parse::<syn::LitInt>()?.base10_parse::<f64>()?
    } else {
        input.parse::<syn::LitFloat>()?.base10_parse::<f64>()?
    };
    Ok(if negative { -value } else { value })
}

/// True when the input starts with a numeric literal, signed or not.
fn peek_signed_number(input: ParseStream) -> bool {
    if input.peek(syn::Token![-]) {
        input.peek2(syn::LitInt) || input.peek2(syn::LitFloat)
    } else {
        input.peek(syn::LitInt) || input.peek(syn::LitFloat)
    }
}

/// True when a signed numeric literal is a float (`1.5`, `-2.0`, `1e3`) rather than an integer.
fn peek_signed_float(input: ParseStream) -> bool {
    if input.peek(syn::Token![-]) {
        input.peek2(syn::LitFloat)
    } else {
        input.peek(syn::LitFloat)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum DefaultValue {
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    Query(String),
}

impl Parse for DefaultValue {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(syn::LitStr) {
            let lit: syn::LitStr = input.parse()?;
            Ok(DefaultValue::Str(lit.value()))
        } else if input.peek(syn::LitBool) {
            let lit: syn::LitBool = input.parse()?;
            Ok(DefaultValue::Bool(lit.value))
        } else if peek_signed_number(input) {
            if peek_signed_float(input) {
                Ok(DefaultValue::Float(parse_signed_f64(input)?))
            } else {
                Ok(DefaultValue::Int(parse_signed_i64(input)?))
            }
        } else if input.peek(syn::Ident) {
            let ident: syn::Ident = input.parse()?;
            match ident.to_string().as_str() {
                "query" => {
                    let lit: syn::LitStr = input.parse()?; // TODO: Validate query
                    Ok(DefaultValue::Query(lit.value()))
                }
                id @ _ => Err(input.error(format!(
                    "Unsupported default value type starting with literal {id}"
                ))),
            }
        } else {
            Err(input.error("Unsupported default value type"))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum EnumTypeSpec {
    String,
    Integer,
    IntegerOption,
    Float,
    FloatOption,
    Boolean,
    BooleanOption,
    Any,
}

impl EnumTypeSpec {
    fn from_ident(ident: &syn::Ident) -> syn::Result<Self> {
        match ident.to_string().as_str() {
            "string" => Ok(EnumTypeSpec::String),
            "int" => Ok(EnumTypeSpec::Integer),
            "int_opt" => Ok(EnumTypeSpec::IntegerOption),
            "float" => Ok(EnumTypeSpec::Float),
            "float_opt" => Ok(EnumTypeSpec::FloatOption),
            "bool" => Ok(EnumTypeSpec::Boolean),
            "bool_opt" => Ok(EnumTypeSpec::BooleanOption),
            "any" => Ok(EnumTypeSpec::Any),
            other => Err(syn::Error::new(
                ident.span(),
                format!("Unknown enum type '{}'", other),
            )),
        }
    }

    /// Whether a literal of type `value` may appear in an enum declared as `self`: its own
    /// type, or the base type of an `_opt` type (`enum(type: int_opt): {"low" => 1}`).
    fn accepts(&self, value: &EnumTypeSpec) -> bool {
        match self {
            EnumTypeSpec::IntegerOption => {
                matches!(value, EnumTypeSpec::IntegerOption | EnumTypeSpec::Integer)
            }
            EnumTypeSpec::FloatOption => {
                matches!(value, EnumTypeSpec::FloatOption | EnumTypeSpec::Float)
            }
            EnumTypeSpec::BooleanOption => {
                matches!(value, EnumTypeSpec::BooleanOption | EnumTypeSpec::Boolean)
            }
            EnumTypeSpec::String
            | EnumTypeSpec::Integer
            | EnumTypeSpec::Float
            | EnumTypeSpec::Boolean
            | EnumTypeSpec::Any => self == value,
        }
    }

    fn to_core_expression(&self) -> proc_macro2::TokenStream {
        match self {
            EnumTypeSpec::String => {
                quote! { liquers_core::command_metadata::EnumArgumentType::String }
            }
            EnumTypeSpec::Integer => {
                quote! { liquers_core::command_metadata::EnumArgumentType::Integer }
            }
            EnumTypeSpec::IntegerOption => {
                quote! { liquers_core::command_metadata::EnumArgumentType::IntegerOption }
            }
            EnumTypeSpec::Float => {
                quote! { liquers_core::command_metadata::EnumArgumentType::Float }
            }
            EnumTypeSpec::FloatOption => {
                quote! { liquers_core::command_metadata::EnumArgumentType::FloatOption }
            }
            EnumTypeSpec::Boolean => {
                quote! { liquers_core::command_metadata::EnumArgumentType::Boolean }
            }
            EnumTypeSpec::BooleanOption => {
                quote! { liquers_core::command_metadata::EnumArgumentType::BooleanOption }
            }
            EnumTypeSpec::Any => quote! { liquers_core::command_metadata::EnumArgumentType::Any },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum EnumValueLiteral {
    Str(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    Query(String),
}

impl Parse for EnumValueLiteral {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(syn::LitStr) {
            let lit: syn::LitStr = input.parse()?;
            Ok(EnumValueLiteral::Str(lit.value()))
        } else if input.peek(syn::LitBool) {
            let lit: syn::LitBool = input.parse()?;
            Ok(EnumValueLiteral::Bool(lit.value))
        } else if peek_signed_number(input) {
            if peek_signed_float(input) {
                Ok(EnumValueLiteral::Float(parse_signed_f64(input)?))
            } else {
                Ok(EnumValueLiteral::Int(parse_signed_i64(input)?))
            }
        } else if input.peek(syn::Ident) {
            let ident: syn::Ident = input.parse()?;
            match ident.to_string().as_str() {
                "query" => {
                    let lit: syn::LitStr = input.parse()?;
                    Ok(EnumValueLiteral::Query(lit.value()))
                }
                other => Err(input.error(format!(
                    "Unsupported enum value starting with identifier {}",
                    other
                ))),
            }
        } else {
            Err(input.error("Unsupported enum value"))
        }
    }
}

impl EnumValueLiteral {
    fn inferred_type(&self) -> EnumTypeSpec {
        match self {
            EnumValueLiteral::Str(_) => EnumTypeSpec::String,
            EnumValueLiteral::Bool(_) => EnumTypeSpec::Boolean,
            EnumValueLiteral::Int(_) => EnumTypeSpec::Integer,
            EnumValueLiteral::Float(_) => EnumTypeSpec::Float,
            EnumValueLiteral::Query(_) => EnumTypeSpec::Any,
        }
    }

    fn to_cpv_expression(&self) -> proc_macro2::TokenStream {
        match self {
            EnumValueLiteral::Str(value) => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::String(#value.to_string())
                )
            },
            EnumValueLiteral::Bool(value) => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::Bool(#value)
                )
            },
            EnumValueLiteral::Int(value) => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::Number(serde_json::Number::from(#value))
                )
            },
            EnumValueLiteral::Float(value) => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::Number(
                        serde_json::Number::from_f64(#value).unwrap_or(
                            serde_json::Number::from_f64(0.0).unwrap()
                        )
                    )
                )
            },
            EnumValueLiteral::Query(value) => quote! {
                liquers_core::command_metadata::CommandParameterValue::Query(
                    liquers_core::query::TryToQuery::try_to_query(#value)?
                )
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct EnumAlternativeSpec {
    alias: String,
    value: EnumValueLiteral,
}

#[derive(Debug, Clone, PartialEq)]
enum EnumParameterSpec {
    Inline {
        value_type: Option<EnumTypeSpec>,
        others_allowed: bool,
        values: Vec<EnumAlternativeSpec>,
    },
    Ref(String),
}

impl EnumParameterSpec {
    fn count(&self) -> usize {
        match self {
            EnumParameterSpec::Inline { values, .. } => values.len(),
            EnumParameterSpec::Ref(_) => 0,
        }
    }

    fn has_alias(&self, alias: &str) -> bool {
        match self {
            EnumParameterSpec::Inline { values, .. } => values.iter().any(|x| x.alias == alias),
            EnumParameterSpec::Ref(_) => false,
        }
    }

    fn resolved_type(&self) -> syn::Result<EnumTypeSpec> {
        match self {
            EnumParameterSpec::Ref(_) => Ok(EnumTypeSpec::Any),
            EnumParameterSpec::Inline {
                value_type, values, ..
            } => {
                if let Some(value_type) = value_type {
                    for value in values.iter().map(|x| &x.value) {
                        let inferred = value.inferred_type();
                        if inferred == EnumTypeSpec::Any {
                            if *value_type != EnumTypeSpec::Any {
                                return Err(syn::Error::new(
                                    proc_macro2::Span::call_site(),
                                    "query enum values require enum(type: any)",
                                ));
                            }
                            continue;
                        }
                        if *value_type == EnumTypeSpec::Any {
                            continue;
                        }
                        if !value_type.accepts(&inferred) {
                            return Err(syn::Error::new(
                                proc_macro2::Span::call_site(),
                                "enum value type does not match enum(type: ...)",
                            ));
                        }
                    }
                    Ok(value_type.clone())
                } else {
                    let mut inferred_type: Option<EnumTypeSpec> = None;
                    for v in values {
                        let current = v.value.inferred_type();
                        if current == EnumTypeSpec::Any {
                            return Ok(EnumTypeSpec::Any);
                        }
                        if let Some(t) = &inferred_type {
                            if *t != current {
                                return Ok(EnumTypeSpec::Any);
                            }
                        } else {
                            inferred_type = Some(current);
                        }
                    }
                    Ok(inferred_type.unwrap_or(EnumTypeSpec::Any))
                }
            }
        }
    }

    fn to_argument_type_expression(
        &self,
        parameter_name: &str,
    ) -> syn::Result<proc_macro2::TokenStream> {
        match self {
            EnumParameterSpec::Ref(name) => Ok(quote! {
                liquers_core::command_metadata::ArgumentType::GlobalEnum(#name.to_string())
            }),
            EnumParameterSpec::Inline {
                others_allowed,
                values,
                ..
            } => {
                let value_type = self.resolved_type()?.to_core_expression();
                let values_expr: Vec<proc_macro2::TokenStream> = values
                    .iter()
                    .map(|x| {
                        let alias = &x.alias;
                        let value = x.value.to_cpv_expression();
                        quote! {
                            liquers_core::command_metadata::EnumArgumentAlternative{
                                alias: #alias.to_string(),
                                value: #value
                            }
                        }
                    })
                    .collect();
                Ok(quote! {
                    liquers_core::command_metadata::ArgumentType::Enum(
                        liquers_core::command_metadata::EnumArgument{
                            name: #parameter_name.to_string(),
                            values: vec![#(#values_expr),*],
                            others_allowed: #others_allowed,
                            value_type: #value_type
                        }
                    )
                })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct CommandPreset {
    action: String,
    ns: String,
    label: String,
    description: String,
}
use quote::ToTokens;

impl ToTokens for CommandPreset {
    fn to_tokens(&self, tokens: &mut proc_macro2::TokenStream) {
        let action = &self.action;
        let ns = &self.ns;
        let label = &self.label;
        let description = &self.description;
        tokens.extend(quote! {
            liquers_core::command_metadata::CommandPreset::new(#action, #label, #description)?
                .with_namespace(#ns)
        });
    }
}

impl Parse for CommandPreset {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        // Parse the action as a string literal
        if !input.peek(syn::LitStr) {
            return Err(input.error("string expected as a preset action"));
        }
        let action_lit: syn::LitStr = input.parse()?;
        let action = action_lit.value();

        let mut ns = String::new();
        let mut label = action.clone();
        let mut description = String::new();

        // Optionally parse (label: "...", description: "...")
        if input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in input);
            while !content.is_empty() {
                let ident: syn::Ident = content.parse()?;
                if !content.peek(syn::Token![:]) {
                    return Err(
                        input.error(format!("colon expected after '{ident}' in command preset"))
                    );
                }
                content.parse::<syn::Token![:]>()?;
                let value: syn::LitStr = content.parse()?;
                match ident.to_string().as_str() {
                    "ns" => ns = value.value(),
                    "label" => label = value.value(),
                    "description" => description = value.value(),
                    other => {
                        return Err(syn::Error::new(
                            ident.span(),
                            format!("Unknown field '{}' in CommandPreset", other),
                        ))
                    }
                }
                if content.peek(syn::Token![,]) {
                    content.parse::<syn::Token![,]>()?;
                }
            }
        }

        Ok(CommandPreset {
            action,
            ns,
            label,
            description,
        })
    }
}

/// This is a copy of ArgumentGUIInfo from liquers-core
#[derive(Debug, Clone, PartialEq)]
enum ArgumentGUIInfo {
    /// Text field for entering a short text, e.g. a name or a title.
    /// Argument is a width hint specified in characters.
    /// UI may interpret the hints differently, e.g. as width_pixels = 10*width.
    TextField(usize),
    CodeField(usize, String),
    /// Text area for entering of a larger text with a width and height hints.
    /// Width and hight should be specified in characters.
    /// UI may interpret the hints differently, e.g. as width_pixels = 10*width.
    TextArea(usize, usize),
    CodeArea(usize, usize, String),
    IntegerField,
    /// Integer range with min and max values, unspecified how it should be rendered
    IntegerRange {
        min: i64,
        max: i64,
        strict: bool,
    },
    /// Integer range with min and max values, should be rendered as a slider
    IntegerSlider {
        min: i64,
        max: i64,
        step: i64,
        strict: bool,
    },
    /// Float entry field    
    FloatField,
    /// Float range with min and max values, should be rendered as a slider
    FloatSlider {
        min: f64,
        max: f64,
        step: f64,
        strict: bool,
    },
    /// Used to enter boolean values, should be presented as a checkbox.
    Checkbox,
    /// Used to enter boolean values, presentable as radio buttons with custom labels for true and false.
    RadioBoolean {
        true_label: String,
        false_label: String,
    },
    /// Used to enter enum values, arranged horizontally.
    /// This is to be used when only up to 3-4 alternatives are expected with short enum labels.
    HorizontalRadioEnum,
    /// Used to enter enum values, arranged vertically.
    /// This is to be used when many alternatives are expected or if enum labels are long.
    VerticalRadioEnum,
    /// Select enum from a dropdown list.
    EnumSelector,
    /// Select a node of a recipe tree (filename and title), with rename.
    NodeSelector,
    /// Color picker for a color value
    /// Should edit the color in form of a color name or hex code RGB or RGBA.
    /// The hex code does NOT start with `#`, but is just a string of 6 or 8 hexadecimal digits.
    ColorString,
    DateField(usize),
    /// Parameter should not appear in the GUI
    Hide,
    /// No GUI information
    None,
}

/// The inner types an `Option<T>` argument may have.
///
/// Each one needs `TryFrom<Value> for Option<T>` on every value type a command can be registered
/// for: `liquers-core/src/value.rs` (`impl_try_from_value_option!`), and `SimpleValue` /
/// `CombinedValue` in `liquers-lib/src/value/`. Extend those impls before extending this list.
const SUPPORTED_OPTION_INNER: &[&str] = &[
    "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize", "f32", "f64", "bool",
];

/// If `ty` is `Option<…>`, returns the generic argument; otherwise `None`.
fn option_inner_type(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    if type_path.qself.is_some() || type_path.path.segments.len() != 1 {
        return None;
    }
    let segment = &type_path.path.segments[0];
    if segment.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(ref args) = segment.arguments else {
        return None;
    };
    if args.args.len() != 1 {
        return None;
    }
    match args.args.first() {
        Some(syn::GenericArgument::Type(inner)) => Some(inner),
        _ => None,
    }
}

/// Rejects an `Option<T>` argument whose `T` is not in [`SUPPORTED_OPTION_INNER`].
///
/// Without this, the registration expands but the generated code fails to compile with an
/// unsatisfied `TryFrom<Value>` bound, which names neither the argument nor the remedy.
fn check_option_argument(name: &str, ty: &syn::Type) -> syn::Result<()> {
    let Some(inner) = option_inner_type(ty) else {
        return Ok(());
    };
    let supported = match inner {
        syn::Type::Path(p) => p
            .path
            .get_ident()
            .is_some_and(|ident| SUPPORTED_OPTION_INNER.contains(&ident.to_string().as_str())),
        _ => false,
    };
    if supported {
        return Ok(());
    }
    let rendered = quote! { #inner }.to_string().replace(' ', "");
    let list = SUPPORTED_OPTION_INNER.join(", ");
    Err(syn::Error::new_spanned(
        ty,
        format!(
            "register_command!: argument '{name}' has type Option<{rendered}>, which is not \
             supported; supported: Option<{list}>. For an optional string, use \
             '{name}: String = \"\"'"
        ),
    ))
}

/// Returns the element type of a container that a `multiple` argument may be declared as.
///
/// Recognises `Vec<T>` today. This is the single place a future container type
/// (`VecDeque<T>`, `SmallVec<T>`, …) would be added: every `multiple`-related check and emission
/// asks this function rather than testing for `Vec` itself.
///
/// Note that adding one is not free at the other end — `CommandArguments::get_multiple` returns
/// `Vec<T>`, so another container needs either a `FromIterator` bound or its own accessor.
fn variadic_element_type(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    if type_path.qself.is_some() || type_path.path.segments.len() != 1 {
        return None;
    }
    let segment = &type_path.path.segments[0];
    if segment.ident != "Vec" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(ref args) = segment.arguments else {
        return None;
    };
    if args.args.len() != 1 {
        return None;
    }
    match args.args.first() {
        Some(syn::GenericArgument::Type(inner)) => Some(inner),
        _ => None,
    }
}

/// Element types a plain list (`Vec<T> multiple`) is made of: one parameter each. Any other
/// element type is read as a group of parameters through `FromParameterGroup`.
const SCALAR_ELEMENT_TYPES: &[&str] = &[
    "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize", "f32", "f64", "bool",
    "String", "Key", "Query", "Value", "Any", "CommandValue", "Option",
];

/// How the Rust type of a `multiple` argument reads the remaining parameters: the argument's
/// shape (`liquers_core::command_metadata::VariadicShape`) and its accessor.
enum VariadicKind<'a> {
    /// `Vec<T>`, `T` one parameter: the plain list.
    List(&'a syn::Type),
    /// `Vec<(A, B, …)>`: tuples of 2 to 4 components.
    Tuples(Vec<&'a syn::Type>),
    /// `Vec<P>`, `P` a type of the caller's implementing `FromParameterGroup`.
    Group(&'a syn::Type),
    /// `BTreeMap<String, V>`: key and value pairs, the value type given.
    Map(&'a syn::Type),
    /// `serde_json::Map<String, serde_json::Value>`: key and value pairs of JSON scalars.
    JsonMap,
    /// `serde_json::Value`: a JSON value whose form the parameters decide.
    Json,
}

impl VariadicKind<'_> {
    fn is_list(&self) -> bool {
        matches!(self, VariadicKind::List(_))
    }
}

/// The type arguments of a path segment (`<A, B>`), types only.
fn generic_types(segment: &syn::PathSegment) -> Vec<&syn::Type> {
    match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .filter_map(|arg| match arg {
                syn::GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
            .collect(),
        syn::PathArguments::None | syn::PathArguments::Parenthesized(_) => Vec::new(),
    }
}

/// The last identifier of a path type (`std::collections::BTreeMap<…>` gives `BTreeMap`).
fn last_ident(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(type_path) if type_path.qself.is_none() => {
            type_path.path.segments.last().map(|s| s.ident.to_string())
        }
        _ => None,
    }
}

/// Whether the type is `serde_json::<name>`, written with its crate.
fn is_serde_json(ty: &syn::Type, name: &str) -> bool {
    let syn::Type::Path(type_path) = ty else {
        return false;
    };
    let segments = &type_path.path.segments;
    type_path.qself.is_none()
        && segments.len() == 2
        && segments[0].ident == "serde_json"
        && segments[1].ident == name
}

/// A component of a tuple, or the value of a dictionary, is one parameter: not a container.
fn check_component(ty: &syn::Type, what: &str) -> syn::Result<()> {
    let nested = match ty {
        syn::Type::Tuple(_) => true,
        _ => matches!(last_ident(ty).as_deref(), Some("Vec" | "Option" | "BTreeMap" | "HashMap")),
    };
    if nested {
        let rendered = quote! { #ty }.to_string().replace(' ', "");
        return Err(syn::Error::new_spanned(
            ty,
            format!("{what} is one parameter; `{rendered}` is not (no `Vec`, `Option`, tuple or map)"),
        ));
    }
    Ok(())
}

/// Classifies the declared type of a `multiple` argument; `None` when it is not one a variadic
/// argument can have.
fn variadic_kind(ty: &syn::Type) -> syn::Result<Option<VariadicKind<'_>>> {
    if is_serde_json(ty, "Value") {
        return Ok(Some(VariadicKind::Json));
    }
    let syn::Type::Path(type_path) = ty else {
        return Ok(None);
    };
    if type_path.qself.is_some() {
        return Ok(None);
    }
    let Some(segment) = type_path.path.segments.last() else {
        return Ok(None);
    };
    let types = generic_types(segment);
    if is_serde_json(ty, "Map") {
        if let Some(key) = types.first() {
            if last_ident(key).as_deref() != Some("String") {
                return Err(syn::Error::new_spanned(key, "a dictionary argument has `String` keys"));
            }
        }
        return Ok(Some(VariadicKind::JsonMap));
    }
    if segment.ident == "BTreeMap" {
        let [key, value] = types.as_slice() else {
            return Ok(None);
        };
        if last_ident(key).as_deref() != Some("String") {
            return Err(syn::Error::new_spanned(key, "a dictionary argument has `String` keys"));
        }
        check_component(value, "the value of a dictionary argument")?;
        return Ok(Some(VariadicKind::Map(value)));
    }
    let Some(element) = variadic_element_type(ty) else {
        return Ok(None);
    };
    if let syn::Type::Tuple(tuple) = element {
        if tuple.elems.len() < 2 || tuple.elems.len() > 4 {
            return Err(syn::Error::new_spanned(
                element,
                format!(
                    "a tuple element takes 2 to 4 components; this one has {}",
                    tuple.elems.len()
                ),
            ));
        }
        for component in tuple.elems.iter() {
            check_component(component, "a component of a tuple element")?;
        }
        return Ok(Some(VariadicKind::Tuples(tuple.elems.iter().collect())));
    }
    let scalar = match element {
        syn::Type::Path(element_path) if element_path.qself.is_none() => {
            match element_path.path.segments.last() {
                Some(last) => SCALAR_ELEMENT_TYPES.iter().any(|name| last.ident == name),
                None => false,
            }
        }
        _ => true,
    };
    if scalar {
        Ok(Some(VariadicKind::List(element)))
    } else {
        Ok(Some(VariadicKind::Group(element)))
    }
}

/// A type that only a `multiple` argument can have, with the word for it in a diagnostic.
fn composite_only_type(ty: &syn::Type) -> Option<&'static str> {
    if matches!(ty, syn::Type::Tuple(tuple) if !tuple.elems.is_empty()) {
        return Some("a tuple");
    }
    match variadic_kind(ty) {
        Ok(Some(VariadicKind::Map(_))) | Ok(Some(VariadicKind::JsonMap)) => Some("a dictionary"),
        Ok(Some(VariadicKind::Json)) => Some("a JSON value"),
        Ok(Some(VariadicKind::List(_)))
        | Ok(Some(VariadicKind::Tuples(_)))
        | Ok(Some(VariadicKind::Group(_)))
        | Ok(None) => None,
        Err(_) => last_ident(ty).filter(|i| i == "BTreeMap" || i == "Map").map(|_| "a dictionary"),
    }
}

enum CommandParameter {
    Param {
        name: syn::Ident,
        ty: syn::Type,
        injected: bool,
        /// Variadic argument: consumes every remaining action parameter.
        /// Mutually exclusive with `injected`; requires a container type.
        multiple: bool,
        default_value: Option<DefaultValue>,
        label: Option<String>,
        /// `description: "..."` in the parenthesised options; `None` when not given.
        description: Option<String>,
        /// `columns: ["…", …]`: the names of a tuple element's components.
        columns: Vec<String>,
        gui: ArgumentGUIInfo,
        gui_explicit: bool,
        enum_spec: Option<EnumParameterSpec>,
        /// `node: local, ext: "…"` (and optionally `form: …`): a Node argument.
        node_spec: Option<NodeParameterSpec>,
    },
    Context,
}

/// How a Node argument's bare name becomes a link (`form:` in the DSL).
#[derive(Debug, Clone, Copy, PartialEq)]
enum NodeFormSpec {
    /// `-R/./<name>.<ext>` (the default).
    Resource,
    /// `-R-key/./<name>.<ext>`.
    Key,
    /// `-R-recipe/./<name>.<ext>`.
    Recipe,
}

/// The `node:` / `ext:` / `form:` options of an argument.
#[derive(Debug, Clone, PartialEq)]
struct NodeParameterSpec {
    extension: String,
    form: NodeFormSpec,
}

impl NodeParameterSpec {
    fn to_argument_type_expression(&self) -> proc_macro2::TokenStream {
        let ext = &self.extension;
        let form = match self.form {
            NodeFormSpec::Resource => {
                quote! { liquers_core::command_metadata::NodeLinkForm::Resource }
            }
            NodeFormSpec::Key => quote! { liquers_core::command_metadata::NodeLinkForm::Key },
            NodeFormSpec::Recipe => {
                quote! { liquers_core::command_metadata::NodeLinkForm::Recipe }
            }
        };
        quote! {
            liquers_core::command_metadata::ArgumentType::Node(
                liquers_core::command_metadata::NodeArgument::new(#ext).with_form(#form)
            )
        }
    }
}

impl CommandParameter {
    pub fn parameter_extractor(&self, i: usize) -> proc_macro2::TokenStream {
        match self {
            CommandParameter::Param {
                name,
                ty,
                injected,
                multiple,
                ..
            } => {
                let var_name = syn::Ident::new(&format!("{}__par", name), name.span());

                // Helper to check if type is Value or Any
                fn is_value_or_any(ty: &syn::Type) -> bool {
                    if let syn::Type::Path(type_path) = ty {
                        if let Some(ident) = type_path.path.get_ident() {
                            let name = ident.to_string().to_lowercase();
                            name == "value" || name == "any" || name == "commandvalue"
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }

                let name_str = name.to_string();
                if *multiple {
                    // A variadic argument never has a pre-materialised value, so it uses the
                    // accessor that walks `MultipleParameters` instead of `get`.
                    match variadic_kind(ty) {
                        Ok(Some(VariadicKind::Tuples(_))) | Ok(Some(VariadicKind::Group(_))) => quote! {
                            let #var_name: #ty = arguments.get_multiple_grouped(#i, #name_str)?;
                        },
                        Ok(Some(VariadicKind::Map(_))) => quote! {
                            let #var_name: #ty = arguments.get_multiple_map(#i, #name_str)?;
                        },
                        Ok(Some(VariadicKind::JsonMap)) => quote! {
                            let #var_name: #ty = arguments
                                .get_multiple_map::<serde_json::Value>(#i, #name_str)?
                                .into_iter()
                                .collect();
                        },
                        Ok(Some(VariadicKind::Json)) => quote! {
                            let #var_name: #ty = arguments.get_multiple_json(#i, #name_str)?;
                        },
                        Ok(Some(VariadicKind::List(_))) | Ok(None) | Err(_) => quote! {
                            let #var_name: #ty = arguments.get_multiple(#i, #name_str)?;
                        },
                    }
                } else if *injected {
                    quote! {
                        let #var_name: #ty = arguments.get_injected(#i, #name_str, context.clone())?;
                    }
                } else {
                    if is_value_or_any(ty) {
                        quote! {
                            let #var_name = arguments.get_value(#i, #name_str)?;
                        }
                    } else {
                        quote! {
                            let #var_name: #ty = arguments.get(#i, #name_str)?;
                        }
                    }
                }
            }
            _ => quote! {},
        }
    }

    pub fn parameter_name(&self) -> proc_macro2::TokenStream {
        match self {
            CommandParameter::Param { name, .. } => {
                let var_name = syn::Ident::new(&format!("{}__par", name), name.span());
                quote! {#var_name}
            }
            CommandParameter::Context => quote! {context},
        }
    }

    pub fn default_value_expression(&self) -> proc_macro2::TokenStream {
        match self {
            CommandParameter::Param {
                default_value: Some(DefaultValue::Str(value)),
                ..
            } => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::String(#value.to_string()))
            },
            CommandParameter::Param {
                default_value: Some(DefaultValue::Bool(value)),
                ..
            } => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::Bool(#value))
            },
            CommandParameter::Param {
                default_value: Some(DefaultValue::Int(value)),
                ..
            } => {
                quote! {
                    liquers_core::command_metadata::CommandParameterValue::Value(
                        serde_json::Value::Number(
                            serde_json::Number::from(#value)
                        )
                    )
                }
            }
            CommandParameter::Param {
                default_value: Some(DefaultValue::Float(value)),
                ..
            } => quote! {
                liquers_core::command_metadata::CommandParameterValue::Value(
                    serde_json::Value::Number(
                        serde_json::Number::from_f64(#value).unwrap_or(
                            serde_json::Number::from_f64(0.0).unwrap()
                        )
                    )
                )
            },
            CommandParameter::Param {
                default_value: Some(DefaultValue::Query(value)),
                ..
            } => quote! {
                liquers_core::command_metadata::CommandParameterValue::Query(
                    liquers_core::query::TryToQuery::try_to_query(#value)?
                )
            },
            _ => {
                quote! {
                    liquers_core::command_metadata::CommandParameterValue::None
                }
            }
        }
    }

    pub fn argument_type_expression(&self) -> proc_macro2::TokenStream {
        match self {
            CommandParameter::Param {
                ty,
                enum_spec,
                node_spec,
                name,
                multiple,
                ..
            } => {
                if let Some(node_spec) = node_spec {
                    return node_spec.to_argument_type_expression();
                }
                if let Some(enum_spec) = enum_spec {
                    let name_str = name.to_string();
                    return enum_spec
                        .to_argument_type_expression(&name_str)
                        .unwrap_or_else(syn::Error::into_compile_error);
                }
                // Refactored helper: returns (is_option, Some(inner_ident)) or (false, Some(ident)) for plain types
                fn is_option_of(ty: &syn::Type) -> (bool, Option<String>) {
                    if let syn::Type::Path(type_path) = ty {
                        if type_path.path.segments.len() == 1
                            && type_path.path.segments[0].ident == "Option"
                        {
                            if let syn::PathArguments::AngleBracketed(ref args) =
                                type_path.path.segments[0].arguments
                            {
                                if let Some(syn::GenericArgument::Type(syn::Type::Path(inner_ty))) =
                                    args.args.first()
                                {
                                    if let Some(inner_ident) = inner_ty.path.get_ident() {
                                        return (true, Some(inner_ident.to_string()));
                                    }
                                }
                            }
                        } else if let Some(ident) = type_path.path.get_ident() {
                            return (false, Some(ident.to_string()));
                        }
                    }
                    (false, None)
                }

                // For a variadic argument the declared type is the container; the argument
                // type describes one ELEMENT. This is not cosmetic: `ParameterValue::from_string`
                // parses each action parameter through `ArgumentType`, so leaving `Vec<i64>` as
                // `Any` would deliver every element as a string and fail at retrieval.
                let effective_ty = if *multiple {
                    match variadic_kind(ty) {
                        Ok(Some(VariadicKind::List(element))) => element,
                        // The value type of a dictionary names its own argument type.
                        Ok(Some(VariadicKind::Map(value))) => {
                            return quote! {
                                <#value as liquers_core::commands::ParameterComponent>::argument_type()
                            };
                        }
                        // The component types are in the shape; the argument itself is `any`.
                        Ok(Some(VariadicKind::Tuples(_)))
                        | Ok(Some(VariadicKind::Group(_)))
                        | Ok(Some(VariadicKind::JsonMap))
                        | Ok(Some(VariadicKind::Json)) => {
                            return quote! { liquers_core::command_metadata::ArgumentType::Any };
                        }
                        Ok(None) | Err(_) => ty,
                    }
                } else {
                    ty
                };
                let (is_option, inner) = is_option_of(effective_ty);
                match (is_option, inner.as_deref()) {
                    (
                        false,
                        Some(
                            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64"
                            | "usize",
                        ),
                    ) => {
                        quote! { liquers_core::command_metadata::ArgumentType::Integer }
                    }
                    (
                        true,
                        Some(
                            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64"
                            | "usize",
                        ),
                    ) => {
                        quote! { liquers_core::command_metadata::ArgumentType::IntegerOption }
                    }
                    (false, Some("f32" | "f64")) => {
                        quote! { liquers_core::command_metadata::ArgumentType::Float }
                    }
                    (true, Some("f32" | "f64")) => {
                        quote! { liquers_core::command_metadata::ArgumentType::FloatOption }
                    }
                    (true, Some("bool")) => {
                        quote! { liquers_core::command_metadata::ArgumentType::BooleanOption }
                    }
                    (false, Some("bool")) => {
                        quote! { liquers_core::command_metadata::ArgumentType::Boolean }
                    }
                    (false, Some("String")) => {
                        quote! { liquers_core::command_metadata::ArgumentType::String }
                    }
                    (false, Some("Value")) => {
                        quote! { liquers_core::command_metadata::ArgumentType::Any }
                    }
                    _ => quote! { liquers_core::command_metadata::ArgumentType::Any },
                }
            }
            _ => {
                quote! { liquers_core::command_metadata::ArgumentType::None }
            }
        }
    }
    pub fn argument_info_expression(&self) -> Option<proc_macro2::TokenStream> {
        match self {
            CommandParameter::Param {
                name,
                ty,
                injected,
                multiple,
                default_value: _default_value,
                label,
                description,
                columns,
                gui,
                gui_explicit,
                enum_spec,
                node_spec,
            } => {
                let name_str = name.to_string();
                let default_label = name_str.replace('_', " ");
                let label_str = label
                    .as_ref()
                    .map(|s| s.as_str())
                    .unwrap_or(default_label.as_str());
                let description_field = match description {
                    Some(d) => quote! { description: #d.to_string(), },
                    None => quote! {},
                };
                let argument_type = self.argument_type_expression();
                let default_value_expression = self.default_value_expression();
                let shape_kind = if *multiple { variadic_kind(ty).ok().flatten() } else { None };
                let shape_field = match shape_kind {
                    Some(VariadicKind::Tuples(components)) => quote! {
                        shape: liquers_core::command_metadata::VariadicShape::Tuples(vec![
                            #(<#components as liquers_core::commands::ParameterComponent>::argument_type()),*
                        ]),
                    },
                    Some(VariadicKind::Group(element)) => quote! {
                        shape: liquers_core::command_metadata::VariadicShape::Tuples(
                            <#element as liquers_core::commands::FromParameterGroup>::component_types()
                        ),
                    },
                    Some(VariadicKind::Map(_)) | Some(VariadicKind::JsonMap) => quote! {
                        shape: liquers_core::command_metadata::VariadicShape::Map,
                    },
                    Some(VariadicKind::Json) => quote! {
                        shape: liquers_core::command_metadata::VariadicShape::Json,
                    },
                    Some(VariadicKind::List(_)) | None => quote! {},
                };
                let columns_field = if columns.is_empty() {
                    quote! {}
                } else {
                    quote! { columns: vec![#(#columns.to_string()),*], }
                };
                let gui_expr = if !*gui_explicit {
                    if node_spec.is_some() {
                        quote! { liquers_core::command_metadata::ArgumentGUIInfo::NodeSelector }
                    } else if let Some(enum_spec) = enum_spec {
                        match enum_spec {
                            EnumParameterSpec::Ref(_) => quote! {
                                liquers_core::command_metadata::ArgumentGUIInfo::EnumSelector
                            },
                            EnumParameterSpec::Inline { .. } => {
                                if enum_spec.count() <= 3 {
                                    quote! {
                                        liquers_core::command_metadata::ArgumentGUIInfo::VerticalRadioEnum
                                    }
                                } else {
                                    quote! {
                                        liquers_core::command_metadata::ArgumentGUIInfo::EnumSelector
                                    }
                                }
                            }
                        }
                    } else {
                        quote! { liquers_core::command_metadata::DEFAULT_GUI.clone() }
                    }
                } else {
                    quote! { #gui }
                };

                Some(quote! {
                    liquers_core::command_metadata::ArgumentInfo{
                        name: #name_str.to_string(),
                        label: #label_str.to_string(),
                        #description_field
                        default: #default_value_expression,
                        argument_type: #argument_type,
                        multiple: #multiple,
                        #shape_field
                        #columns_field
                        injected: #injected,
                        gui_info: #gui_expr,
                        ..Default::default()
                    }
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum StateParameter {
    Value,
    State,
    Text,
    None,
}

enum ResultType {
    Value,
    Result,
}

enum CommandSignatureStatement {
    Volatile(bool),
    /// `cached: false` — the command's output is not worth keeping for reuse.
    Cached(bool),
    /// `payload: required` / `payload: none`.
    ///
    /// Kept as a bool because only two states exist today; `PayloadRequirement` reserves an
    /// `Optional` state that this would become an enum for. The generated code names the
    /// `liquers_core` enum variant, so no compile-time dependency is introduced here.
    PayloadRequired(bool),
    Expires(String),
    Version(CommandImplVersionSpec),
    Label(String),
    Doc(String),
    /// `hint <key>: "<value>"` — a command-level hint; the key is kept for its span, so that a
    /// duplicate can be reported where it occurs.
    Hint(syn::Ident, String),
    Namespace(String),
    Realm(String),
    Preset(CommandPreset),
    Next(CommandPreset),
    Filename(String),
}

#[derive(Debug, Clone, PartialEq)]
enum CommandImplVersionSpec {
    Auto,
    StringHash(u128),
    Value(u128),
    Now,
}

impl Parse for CommandSignatureStatement {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let ident: syn::Ident = input.parse()?;
        // `hint` names its key before the colon: `hint icon: "download"`.
        if ident == "hint" && !input.peek(syn::Token![:]) {
            let key: syn::Ident = input.call(syn::Ident::parse_any)?;
            input.parse::<syn::Token![:]>()?;
            let lit: syn::LitStr = input.parse()?;
            return Ok(CommandSignatureStatement::Hint(key, lit.value()));
        }
        if !input.peek(syn::Token![:]) {
            return Err(input.error(format!(
                "colon expected after '{ident}' in command signature statement"
            )));
        }

        input.parse::<syn::Token![:]>()?;
        match ident.to_string().as_str() {
            "volatile" => {
                let lit: syn::LitBool = input.parse()?;
                Ok(CommandSignatureStatement::Volatile(lit.value()))
            }
            "cached" => {
                let lit: syn::LitBool = input.parse()?;
                Ok(CommandSignatureStatement::Cached(lit.value()))
            }
            "payload" => {
                // Takes a bare ident (`required` / `none`), not a bool literal.
                let value: syn::Ident = input.parse()?;
                match value.to_string().as_str() {
                    "required" => Ok(CommandSignatureStatement::PayloadRequired(true)),
                    "none" => Ok(CommandSignatureStatement::PayloadRequired(false)),
                    other => Err(syn::Error::new(
                        value.span(),
                        format!(
                            "unknown payload requirement '{other}', expected 'required' or 'none'"
                        ),
                    )),
                }
            }
            "label" => {
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandSignatureStatement::Label(lit.value()))
            }
            "doc" => {
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandSignatureStatement::Doc(lit.value()))
            }
            "namespace" | "ns" => {
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandSignatureStatement::Namespace(lit.value()))
            }
            "realm" => {
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandSignatureStatement::Realm(lit.value()))
            }
            "preset" => {
                let preset: CommandPreset = input.parse()?;
                Ok(CommandSignatureStatement::Preset(preset))
            }
            "next" => {
                let next: CommandPreset = input.parse()?;
                Ok(CommandSignatureStatement::Next(next))
            }
            "filename" => {
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandSignatureStatement::Filename(lit.value()))
            }
            "expires" => {
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandSignatureStatement::Expires(lit.value()))
            }
            "version" => {
                if input.peek(syn::LitStr) {
                    let lit: syn::LitStr = input.parse()?;
                    let hash = blake3::hash(lit.value().as_bytes());
                    let version =
                        u128::from_be_bytes(hash.as_bytes()[0..16].try_into().unwrap_or([0u8; 16]));
                    Ok(CommandSignatureStatement::Version(
                        CommandImplVersionSpec::StringHash(version),
                    ))
                } else if input.peek(syn::LitInt) {
                    let lit: syn::LitInt = input.parse()?;
                    Ok(CommandSignatureStatement::Version(
                        CommandImplVersionSpec::Value(lit.base10_parse::<u128>()?),
                    ))
                } else if input.peek(syn::Ident) {
                    let ident: syn::Ident = input.parse()?;
                    match ident.to_string().as_str() {
                        "auto" => Ok(CommandSignatureStatement::Version(
                            CommandImplVersionSpec::Auto,
                        )),
                        "now" => Ok(CommandSignatureStatement::Version(
                            CommandImplVersionSpec::Now,
                        )),
                        other => Err(syn::Error::new(
                            ident.span(),
                            format!(
                                "Unknown version specification '{}', expected auto, now, string, or integer",
                                other
                            ),
                        )),
                    }
                } else {
                    Err(input.error(
                        "Expected version specification: auto, now, string literal, or integer literal",
                    ))
                }
            }
            other => Err(syn::Error::new(
                ident.span(),
                format!("Unknown command signature statement '{}'", other),
            )),
        }
    }
}

fn parse_inline_enum_parameter_spec(input: ParseStream) -> syn::Result<EnumParameterSpec> {
    let mut value_type: Option<EnumTypeSpec> = None;
    let mut others_allowed = false;

    if input.peek(syn::token::Paren) {
        let options;
        syn::parenthesized!(options in input);
        while !options.is_empty() {
            let key: syn::Ident = options.call(syn::Ident::parse_any)?;
            options.parse::<syn::Token![:]>()?;
            match key.to_string().as_str() {
                "type" => {
                    let ty: syn::Ident = options.parse()?;
                    value_type = Some(EnumTypeSpec::from_ident(&ty)?);
                }
                "others" => {
                    let lit: syn::LitBool = options.parse()?;
                    others_allowed = lit.value;
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("Unknown enum option '{}'", other),
                    ))
                }
            }
            if options.peek(syn::Token![,]) {
                options.parse::<syn::Token![,]>()?;
            }
        }
    }

    input.parse::<syn::Token![:]>()?;

    let mut values = Vec::<EnumAlternativeSpec>::new();
    if input.peek(syn::token::Bracket) {
        let content;
        syn::bracketed!(content in input);
        while !content.is_empty() {
            let alias: syn::LitStr = content.parse()?;
            let alias_text = alias.value();
            values.push(EnumAlternativeSpec {
                alias: alias_text.clone(),
                value: EnumValueLiteral::Str(alias_text),
            });
            if content.peek(syn::Token![,]) {
                content.parse::<syn::Token![,]>()?;
            }
        }
    } else if input.peek(syn::token::Brace) {
        let content;
        syn::braced!(content in input);
        while !content.is_empty() {
            let alias: syn::LitStr = content.parse()?;
            content.parse::<syn::Token![=>]>()?;
            let value: EnumValueLiteral = content.parse()?;
            values.push(EnumAlternativeSpec {
                alias: alias.value(),
                value,
            });
            if content.peek(syn::Token![,]) {
                content.parse::<syn::Token![,]>()?;
            }
        }
    } else {
        return Err(input.error("enum expects [\"a\", ...] or {\"alias\" => value, ...}"));
    }

    let mut aliases = std::collections::HashSet::<String>::new();
    for alias in values.iter().map(|x| x.alias.clone()) {
        if !aliases.insert(alias.clone()) {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                format!("Duplicate enum alias '{}'", alias),
            ));
        }
    }

    Ok(EnumParameterSpec::Inline {
        value_type,
        others_allowed,
        values,
    })
}

fn default_value_fits_enum(
    default: &Option<DefaultValue>,
    enum_spec: &EnumParameterSpec,
) -> syn::Result<()> {
    let Some(default) = default else {
        return Ok(());
    };
    match enum_spec {
        EnumParameterSpec::Ref(_) => Ok(()),
        EnumParameterSpec::Inline { others_allowed, .. } => match default {
            DefaultValue::Str(value) => {
                if enum_spec.has_alias(value) || *others_allowed {
                    Ok(())
                } else {
                    Err(syn::Error::new(
                        proc_macro2::Span::call_site(),
                        "Enum default string must match an alias (or use others: true)",
                    ))
                }
            }
            DefaultValue::Bool(_)
            | DefaultValue::Int(_)
            | DefaultValue::Float(_)
            | DefaultValue::Query(_) => {
                if *others_allowed {
                    Ok(())
                } else {
                    Err(syn::Error::new(
                        proc_macro2::Span::call_site(),
                        "Enum default literal requires others: true unless default is an alias string",
                    ))
                }
            }
        },
    }
}

/// Checks the `node:` / `ext:` / `form:` options of one argument and builds its spec.
///
/// `node` and `ext` come together; the key form passes a key, so the argument must be a `Key`
/// or a `Value`.
fn node_parameter_spec(
    name: &syn::Ident,
    ty: &syn::Type,
    kind: Option<syn::Ident>,
    ext: Option<syn::LitStr>,
    form: Option<syn::Ident>,
    has_enum: bool,
    multiple: bool,
) -> syn::Result<Option<NodeParameterSpec>> {
    match (kind, ext) {
        (None, None) => {
            if let Some(form) = form {
                return Err(syn::Error::new(
                    form.span(),
                    "`form` applies to a Node argument; add `node: local, ext: \"…\"`",
                ));
            }
            Ok(None)
        }
        (Some(_), None) => Err(syn::Error::new(
            name.span(),
            "a Node argument needs `ext: \"…\"` (its file extension)",
        )),
        (None, Some(ext)) => Err(syn::Error::new(
            ext.span(),
            "`ext` applies to a Node argument; add `node: local`",
        )),
        (Some(_), Some(ext)) => {
            if has_enum {
                return Err(syn::Error::new(
                    name.span(),
                    "a Node argument cannot also be an enum",
                ));
            }
            if multiple {
                return Err(syn::Error::new(
                    name.span(),
                    "a Node argument cannot be `multiple`",
                ));
            }
            let form = match form {
                Some(f) if f == "key" => NodeFormSpec::Key,
                Some(f) if f == "recipe" => NodeFormSpec::Recipe,
                Some(_) | None => NodeFormSpec::Resource,
            };
            let type_name = match ty {
                syn::Type::Path(p) => p.path.get_ident().map(|i| i.to_string()),
                _ => None,
            };
            match (form, type_name.as_deref()) {
                (NodeFormSpec::Resource, _)
                | (NodeFormSpec::Key, Some("Key" | "Value"))
                | (NodeFormSpec::Recipe, Some("Value")) => {}
                (NodeFormSpec::Key, _) => {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "a Node argument with `form: key` must be a `Key` or a `Value`",
                    ));
                }
                (NodeFormSpec::Recipe, _) => {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "a Node argument with `form: recipe` must be a `Value`",
                    ));
                }
            }
            Ok(Some(NodeParameterSpec {
                extension: ext.value(),
                form,
            }))
        }
    }
}

enum CommandParameterStatement {
    Label(String),
    Description(String),
    /// `columns: ["Old name", "New name"]` — the names of a tuple element's components.
    Columns(Vec<String>, proc_macro2::Span),
    Gui(ArgumentGUIInfo),
    Enum(EnumParameterSpec),
    EnumRef(String),
    /// `node: local` — the node kind (only `local` exists).
    Node(syn::Ident),
    /// `ext: "glb"` — the node's file extension.
    Ext(syn::LitStr),
    /// `form: resource|key|recipe` — how the bare name becomes a link.
    Form(syn::Ident),
}

impl Parse for CommandParameterStatement {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let ident: syn::Ident = input.call(syn::Ident::parse_any)?;
        match ident.to_string().as_str() {
            "label" => {
                input.parse::<syn::Token![:]>()?;
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandParameterStatement::Label(lit.value()))
            }
            "description" => {
                input.parse::<syn::Token![:]>()?;
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandParameterStatement::Description(lit.value()))
            }
            "columns" => {
                input.parse::<syn::Token![:]>()?;
                let content;
                syn::bracketed!(content in input);
                let names = content.parse_terminated(|p| p.parse::<syn::LitStr>(), syn::Token![,])?;
                Ok(CommandParameterStatement::Columns(
                    names.iter().map(syn::LitStr::value).collect(),
                    ident.span(),
                ))
            }
            "gui" => {
                input.parse::<syn::Token![:]>()?;
                let gui_info: ArgumentGUIInfo = input.parse()?;
                Ok(CommandParameterStatement::Gui(gui_info))
            }
            "enum" => {
                let enum_spec = parse_inline_enum_parameter_spec(input)?;
                Ok(CommandParameterStatement::Enum(enum_spec))
            }
            "enum_ref" => {
                input.parse::<syn::Token![:]>()?;
                let lit: syn::LitStr = input.parse()?;
                Ok(CommandParameterStatement::EnumRef(lit.value()))
            }
            "node" => {
                input.parse::<syn::Token![:]>()?;
                let kind: syn::Ident = input.call(syn::Ident::parse_any)?;
                if kind != "local" {
                    return Err(syn::Error::new(
                        kind.span(),
                        format!("unknown node kind `{kind}`; expected `local`"),
                    ));
                }
                Ok(CommandParameterStatement::Node(kind))
            }
            "ext" => {
                input.parse::<syn::Token![:]>()?;
                let lit: syn::LitStr = input.parse()?;
                let ext = lit.value();
                if ext.is_empty() || ext.contains('/') || ext.starts_with('.') {
                    return Err(syn::Error::new(
                        lit.span(),
                        "`ext` must be a file extension without the dot, such as \"glb\"",
                    ));
                }
                Ok(CommandParameterStatement::Ext(lit))
            }
            "form" => {
                input.parse::<syn::Token![:]>()?;
                let form: syn::Ident = input.call(syn::Ident::parse_any)?;
                if form != "resource" && form != "key" && form != "recipe" {
                    return Err(syn::Error::new(
                        form.span(),
                        format!(
                            "unknown node form `{form}`; expected `resource`, `key` or `recipe`"
                        ),
                    ));
                }
                Ok(CommandParameterStatement::Form(form))
            }
            // Argument hints were once parsed and silently dropped. Until `ArgumentInfo` hints
            // can be set from the macro (design `command-metadata-descriptions-and-hints`), a
            // hint is an error rather than an option that does nothing.
            "hint" => Err(syn::Error::new(
                ident.span(),
                "argument hints are not supported; `hint` would be ignored",
            )),
            other => Err(syn::Error::new(
                ident.span(),
                format!("Unknown command parameter statement '{}'", other),
            )),
        }
    }
}

enum WrapperVersion {
    V2,
}

struct CommandSignature {
    pub is_async: bool,
    pub name: syn::Ident,
    pub label: Option<String>,
    pub doc: Option<String>,
    /// Command-level hints in declaration order, keys unique.
    pub hints: Vec<(String, String)>,
    pub state_parameter: StateParameter,
    pub parameters: Vec<CommandParameter>,
    pub result_type: ResultType,
    pub namespace: String,
    pub realm: String,
    pub presets: Vec<CommandPreset>,
    pub next: Vec<CommandPreset>,
    pub filename: String,
    pub volatile: bool,
    /// `None` when the signature has no `cached:` statement, so undeclared commands keep
    /// `CommandMetadata::cached == None`.
    pub cached: Option<bool>,
    pub payload_required: bool,
    pub expires: String,
    pub impl_version: Option<CommandImplVersionSpec>,
    /// Index in `parameters` before which the state is passed: 1 when `context` precedes the
    /// state, otherwise 0. Unused when `state_parameter` is `StateParameter::None`.
    pub state_position: usize,
    pub wrapper_version: WrapperVersion,
}

impl CommandSignature {
    pub fn extract_all_parameters(&self) -> proc_macro2::TokenStream {
        let extractors: Vec<proc_macro2::TokenStream> = match self.wrapper_version {
            WrapperVersion::V2 => {
                let mut extractors = Vec::new();
                let mut arg_index = 0usize;
                for p in self.parameters.iter() {
                    extractors.push(p.parameter_extractor(arg_index));
                    // Keep indexing aligned with command metadata arguments:
                    // Context is not a command argument slot, but both normal and injected
                    // parameters are.
                    if matches!(p, CommandParameter::Param { .. }) {
                        arg_index += 1;
                    }
                }
                extractors
            }
        };
        quote! {
            #(#extractors)*
        }
    }
    pub fn state_argument_parameter(&self) -> Option<proc_macro2::TokenStream> {
        match self.state_parameter {
            StateParameter::Value => Some(quote! {(&*(state.data)).clone()}),
            StateParameter::State => Some(quote! {state}),
            StateParameter::Text => Some(quote! {state.try_into_string()?.as_str()}),
            StateParameter::None => None,
        }
    }

    pub fn wrapper_arguments(&self) -> proc_macro2::TokenStream {
        // Arguments are passed in declared order, so the state goes where it was declared.
        let mut args: Vec<proc_macro2::TokenStream> = self
            .parameters
            .iter()
            .map(|param| param.parameter_name())
            .collect();
        if let Some(state_param) = self.state_argument_parameter() {
            args.insert(self.state_position.min(args.len()), state_param);
        }
        quote! {
            #(#args),*
        }
    }

    /// Name of the wrapper function, that can be registered as a command
    pub fn wrapper_fn_name(&self) -> syn::Ident {
        syn::Ident::new(&format!("{}__CMD_", self.name), self.name.span())
    }

    /// Name of a function that does the registration of the command
    pub fn register_fn_name(&self) -> syn::Ident {
        syn::Ident::new(&format!("REGISTER__{}", self.name), self.name.span())
    }

    pub fn wrapper_fn_signature(&self) -> proc_macro2::TokenStream {
        let wrapper_name = self.wrapper_fn_name();
        if self.is_async {
            quote! {
                #[allow(non_snake_case)]
                fn #wrapper_name(
                    state: liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                    arguments: liquers_core::commands::CommandArguments<CommandEnvironment>,
                    context: Context<CommandEnvironment>,
                ) -> liquers_core::maybe_send::BoxFuture<
                    'static,
                    core::result::Result<<CommandEnvironment as liquers_core::context::Environment>::Value, liquers_core::error::Error>
                >
            }
        } else {
            quote! {
                #[allow(non_snake_case)]
                fn #wrapper_name(
                    state: &liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                    arguments: liquers_core::commands::CommandArguments<CommandEnvironment>,
                    context: Context<CommandEnvironment>,
                ) -> core::result::Result<<CommandEnvironment as liquers_core::context::Environment>::Value, liquers_core::error::Error>
            }
        }
    }

    pub fn command_call(&self) -> proc_macro2::TokenStream {
        let fn_name = &self.name;
        let ret = self.result_type.convert_result();
        let wrapper_args = self.wrapper_arguments();
        if self.is_async {
            quote! {
                let res = #fn_name(#wrapper_args).await;
                #ret
            }
        } else {
            quote! {
                let res = #fn_name(#wrapper_args);
                #ret
            }
        }
    }
    pub fn command_wrapper(&self) -> proc_macro2::TokenStream {
        let signature = self.wrapper_fn_signature();
        let extract_parameters = self.extract_all_parameters();
        let call = self.command_call();
        if self.is_async {
            quote! {
                #signature {
                    liquers_core::maybe_send::MaybeBoxed::maybe_boxed(async move {
                        #extract_parameters
                        #call
                    })
                }
            }
        } else {
            quote! {
                #signature {
                    #extract_parameters
                    #call
                }
            }
        }
    }

    pub fn register_command(&self) -> proc_macro2::TokenStream {
        let wrapper_fn_name = self.wrapper_fn_name();
        let key = self.command_key_expression();
        if self.is_async {
            quote! {
                 registry.register_async_command(#key, #wrapper_fn_name)?
            }
        } else {
            quote! {
                 registry.register_command(#key, #wrapper_fn_name)?
            }
        }
    }

    pub fn command_registration(&self) -> proc_macro2::TokenStream {
        let fn_name = &self.name;
        let register_fn_name = self.register_fn_name();
        let command_wrapper = self.command_wrapper();
        let reg_command = self.register_command();
        let default_label = fn_name.to_string().replace('_', " ");
        let label = self
            .label
            .as_ref()
            .map(|s| s.as_str())
            .unwrap_or(default_label.as_str());
        let doc = self.doc.as_ref().map(|s| s.as_str()).unwrap_or("");
        let doc_cmd = if doc.is_empty() {
            quote! {}
        } else {
            quote! { cm.with_doc(#doc); }
        };
        let hints_code: Vec<proc_macro2::TokenStream> = self
            .hints
            .iter()
            .map(|(key, value)| quote! { cm.hints.insert(#key.to_string(), #value.into()); })
            .collect();
        let hints_code = quote! { #(#hints_code)* };
        let arguments = self.command_arguments_expression();
        let presets_code = if self.presets.is_empty() {
            // If no presets are defined, we can use an empty vector
            quote! {}
        } else {
            let presets = self.presets_expression();
            quote! { cm.presets = #presets; }
        };
        let filename: proc_macro2::TokenStream = {
            let filename_str = &self.filename;
            quote! { #filename_str }
        };
        let next_code = if self.next.is_empty() {
            // If no next commands are defined, we can use an empty vector
            quote! {}
        } else {
            let next = self.next_expression();
            quote! { cm.next = #next; }
        };

        let registry_type = match self.wrapper_version {
            WrapperVersion::V2 => quote! {
                liquers_core::commands::CommandRegistry<CommandEnvironment>
            },
        };
        let volatile_code = if self.volatile {
            quote!(cm.volatile = true;)
        } else {
            quote!()
        };
        let cached_code = match self.cached {
            Some(cached) => quote!(cm.cached = Some(#cached);),
            None => quote!(),
        };
        // A payload requirement always implies volatility: setting `volatile` here means
        // every existing volatility-propagation path applies to payload commands unchanged.
        let payload_required_code = if self.payload_required {
            quote!(
                cm.payload_required =
                    liquers_core::command_metadata::PayloadRequirement::Required;
                cm.volatile = true;
            )
        } else {
            quote!()
        };
        let expires_code = if !self.expires.is_empty() {
            let expires_str = &self.expires;
            quote! {
                cm.expires = #expires_str.parse().map_err(|e: liquers_core::error::Error| e)?;
            }
        } else {
            quote!()
        };
        let is_async_code = if self.is_async {
            quote!(cm.with_async(true);)
        } else {
            quote!()
        };
        let impl_version_code = match &self.impl_version {
            Some(CommandImplVersionSpec::Auto) => {
                let version_function_name = format_ident!("{}__VERSION_", fn_name);
                quote! {
                    cm.impl_version = liquers_core::metadata::Version::new(#version_function_name());
                }
            }
            Some(CommandImplVersionSpec::StringHash(v))
            | Some(CommandImplVersionSpec::Value(v)) => {
                let v_lit = proc_macro2::Literal::u128_unsuffixed(*v);
                quote! {
                    cm.impl_version = liquers_core::metadata::Version::new(#v_lit);
                }
            }
            Some(CommandImplVersionSpec::Now) => {
                quote! {
                    cm.impl_version = liquers_core::metadata::Version::from_time_now();
                }
            }
            None => quote!(),
        };
        // A shape whose size the macro cannot see (a custom element type) is checked here, with
        // the rest of the metadata rules, when the command is registered.
        let shaped = self.parameters.iter().any(|p| match p {
            CommandParameter::Param { ty, multiple, .. } => {
                *multiple && matches!(variadic_kind(ty), Ok(Some(kind)) if !kind.is_list())
            }
            CommandParameter::Context => false,
        });
        let shape_check_code = if shaped {
            quote! {
                if let Some(error) = cm.check().to_error("Command metadata") {
                    return Err(error);
                }
            }
        } else {
            quote!()
        };
        quote! {
            #[allow(non_snake_case)]
            pub fn #register_fn_name(
                registry: &mut #registry_type
            ) -> core::result::Result<&mut liquers_core::command_metadata::CommandMetadata, liquers_core::error::Error>
            {
                #command_wrapper

                let mut cm = #reg_command;
                cm.with_label(#label);
                #doc_cmd
                #hints_code
                cm.arguments = #arguments;
                #shape_check_code
                #presets_code
                #next_code
                cm.with_filename(#filename);
                #volatile_code
                #cached_code
                #payload_required_code
                #expires_code
                #is_async_code
                #impl_version_code
                Ok(cm)
            }
        }
    }

    /// Returns a TokenStream expression constructing a CommandKey from realm, namespace, and function name.
    pub fn command_key_expression(&self) -> proc_macro2::TokenStream {
        let realm = &self.realm;
        let namespace = &self.namespace;
        let name = self.name.to_string();
        quote! {
            liquers_core::command_metadata::CommandKey::new(#realm, #namespace, #name)
        }
    }

    /// Generates a TokenStream that creates a Vec of ArgumentInfo for all defined arguments.
    pub fn command_arguments_expression(&self) -> proc_macro2::TokenStream {
        let args: Vec<proc_macro2::TokenStream> = self
            .parameters
            .iter()
            .filter_map(|p| p.argument_info_expression())
            .collect();
        quote! {
            vec![
                #(#args),*
            ]
        }
    }
    /// Generates a TokenStream that creates a Vec of CommandPreset for all defined presets.
    pub fn presets_expression(&self) -> proc_macro2::TokenStream {
        let presets: Vec<proc_macro2::TokenStream> =
            self.presets.iter().map(|p| quote! { #p }).collect();
        quote! {
            vec![
                #(#presets),*
            ]
        }
    }
    /// Generates a TokenStream that creates a Vec of CommandPreset for all defined presets.
    pub fn next_expression(&self) -> proc_macro2::TokenStream {
        let next: Vec<proc_macro2::TokenStream> = self.next.iter().map(|p| quote! { #p }).collect();
        quote! {
            vec![
                #(#next),*
            ]
        }
    }
}

impl Parse for ArgumentGUIInfo {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let ident: syn::Ident = input.parse()?;
        match ident.to_string().as_str() {
            "TextField" => {
                let width: syn::LitInt = input.parse()?;
                Ok(ArgumentGUIInfo::TextField(width.base10_parse()?))
            }
            "CodeField" => {
                let width: syn::LitInt = input.parse()?;
                input.parse::<syn::Token![,]>()?;
                let lang: syn::LitStr = input.parse()?;
                Ok(ArgumentGUIInfo::CodeField(
                    width.base10_parse()?,
                    lang.value(),
                ))
            }
            "TextArea" => {
                let width: syn::LitInt = input.parse()?;
                input.parse::<syn::Token![,]>()?;
                let height: syn::LitInt = input.parse()?;
                Ok(ArgumentGUIInfo::TextArea(
                    width.base10_parse()?,
                    height.base10_parse()?,
                ))
            }
            "CodeArea" => {
                let width: syn::LitInt = input.parse()?;
                input.parse::<syn::Token![,]>()?;
                let height: syn::LitInt = input.parse()?;
                input.parse::<syn::Token![,]>()?;
                let lang: syn::LitStr = input.parse()?;
                Ok(ArgumentGUIInfo::CodeArea(
                    width.base10_parse()?,
                    height.base10_parse()?,
                    lang.value(),
                ))
            }
            "IntegerField" => Ok(ArgumentGUIInfo::IntegerField),
            "IntegerRange" => {
                let content;
                syn::parenthesized!(content in input);
                let min = parse_signed_i64(&content)?;
                content.parse::<syn::Token![,]>()?;
                let max = parse_signed_i64(&content)?;
                let strict = parse_strict(&content)?;
                Ok(ArgumentGUIInfo::IntegerRange { min, max, strict })
            }
            "IntegerSlider" => {
                let content;
                syn::parenthesized!(content in input);
                let min = parse_signed_i64(&content)?;
                content.parse::<syn::Token![,]>()?;
                let max = parse_signed_i64(&content)?;
                content.parse::<syn::Token![,]>()?;
                let step = parse_signed_i64(&content)?;
                let strict = parse_strict(&content)?;
                Ok(ArgumentGUIInfo::IntegerSlider { min, max, step, strict })
            }
            "FloatField" => Ok(ArgumentGUIInfo::FloatField),
            "FloatSlider" => {
                let content;
                syn::parenthesized!(content in input);
                let min = parse_signed_f64(&content)?;
                content.parse::<syn::Token![,]>()?;
                let max = parse_signed_f64(&content)?;
                content.parse::<syn::Token![,]>()?;
                let step = parse_signed_f64(&content)?;
                let strict = parse_strict(&content)?;
                Ok(ArgumentGUIInfo::FloatSlider { min, max, step, strict })
            }
            "Checkbox" => Ok(ArgumentGUIInfo::Checkbox),
            "RadioBoolean" => {
                let content;
                syn::parenthesized!(content in input);
                let true_label: syn::LitStr = content.parse()?;
                content.parse::<syn::Token![,]>()?;
                let false_label: syn::LitStr = content.parse()?;
                Ok(ArgumentGUIInfo::RadioBoolean {
                    true_label: true_label.value(),
                    false_label: false_label.value(),
                })
            }
            "HorizontalRadioEnum" => Ok(ArgumentGUIInfo::HorizontalRadioEnum),
            "VerticalRadioEnum" => Ok(ArgumentGUIInfo::VerticalRadioEnum),
            "EnumSelector" => Ok(ArgumentGUIInfo::EnumSelector),
            "NodeSelector" => Ok(ArgumentGUIInfo::NodeSelector),
            "ColorString" => Ok(ArgumentGUIInfo::ColorString),
            "DateField" => {
                let width: syn::LitInt = input.parse()?;
                Ok(ArgumentGUIInfo::DateField(width.base10_parse()?))
            }
            "Hide" => Ok(ArgumentGUIInfo::Hide),
            "None" => Ok(ArgumentGUIInfo::None),
            other => Err(syn::Error::new(
                ident.span(),
                format!("Unknown ArgumentGUIInfo variant '{}'", other),
            )),
        }
    }
}

impl ToTokens for ArgumentGUIInfo {
    fn to_tokens(&self, tokens: &mut proc_macro2::TokenStream) {
        let gui = match self {
            ArgumentGUIInfo::TextField(n) => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::TextField(#n) }
            }
            ArgumentGUIInfo::CodeField(w, lang) => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::CodeField(#w, #lang.to_string()) }
            }
            ArgumentGUIInfo::TextArea(w, h) => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::TextArea(#w, #h) }
            }
            ArgumentGUIInfo::CodeArea(w, h, lang) => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::CodeArea(#w, #h, #lang.to_string()) }
            }
            ArgumentGUIInfo::IntegerField => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::IntegerField }
            }
            ArgumentGUIInfo::IntegerRange { min, max, strict } => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::IntegerRange { min: #min, max: #max, strict: #strict } }
            }
            ArgumentGUIInfo::IntegerSlider { min, max, step, strict } => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::IntegerSlider { min: #min, max: #max, step: #step, strict: #strict } }
            }
            ArgumentGUIInfo::FloatField => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::FloatField }
            }
            ArgumentGUIInfo::FloatSlider { min, max, step, strict } => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::FloatSlider { min: #min, max: #max, step: #step, strict: #strict } }
            }
            ArgumentGUIInfo::Checkbox => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::Checkbox }
            }
            ArgumentGUIInfo::RadioBoolean {
                true_label,
                false_label,
            } => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::RadioBoolean { true_label: #true_label.to_string(), false_label: #false_label.to_string() } }
            }
            ArgumentGUIInfo::HorizontalRadioEnum => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::HorizontalRadioEnum }
            }
            ArgumentGUIInfo::VerticalRadioEnum => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::VerticalRadioEnum }
            }
            ArgumentGUIInfo::EnumSelector => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::EnumSelector }
            }
            ArgumentGUIInfo::NodeSelector => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::NodeSelector }
            }
            ArgumentGUIInfo::ColorString => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::ColorString }
            }
            ArgumentGUIInfo::DateField(width) => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::DateField(#width) }
            }
            ArgumentGUIInfo::Hide => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::Hide }
            }
            ArgumentGUIInfo::None => {
                quote! { liquers_core::command_metadata::ArgumentGUIInfo::None }
            }
        };
        gui.to_tokens(tokens);
    }
}

impl Parse for CommandParameter {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(syn::Ident) {
            let fork = input.fork();
            let ident: syn::Ident = fork.parse()?;
            if is_context_keyword(&ident) {
                input.parse::<syn::Ident>()?;
                if input.peek(syn::Token![:]) {
                    return Err(syn::Error::new(
                        ident.span(),
                        "`context` is reserved for the execution context and takes no type",
                    ));
                }
                Ok(CommandParameter::Context)
            } else {
                let name: syn::Ident = input.parse()?;
                let name_str = name.to_string();
                if name_str.starts_with('_') {
                    return Err(syn::Error::new(
                        name.span(),
                        "Parameter name must not start with underscore (_).",
                    ));
                }
                if name_str.contains("__") {
                    return Err(syn::Error::new(
                        name.span(),
                        "Parameter name must not contain double underscore (__).",
                    ));
                }
                input.parse::<syn::Token![:]>()?;
                let ty: syn::Type = input.parse()?;

                // Argument flags occupy one slot, immediately after the type and before any
                // `= default` or parenthesised metadata:
                //
                //     <name>: <Type> [injected | multiple] [= <default>] [(label: "...", ...)]
                //
                // `injected` and `multiple` are mutually exclusive, so at most one ever appears.
                // The loop exists so that a repeat or a combination gets its own message rather
                // than a confusing parse failure at the following comma.
                //
                // Unknown identifiers are rejected. They used to be silently discarded (the flag
                // was parsed and compared to "injected"), which turned any typo into a silent
                // change of meaning.
                let mut injected = false;
                let mut multiple = false;
                while input.peek(syn::Ident) {
                    let flag: syn::Ident = input.parse()?;
                    match flag.to_string().as_str() {
                        "injected" => {
                            if injected {
                                return Err(syn::Error::new(
                                    flag.span(),
                                    "duplicate argument flag `injected`",
                                ));
                            }
                            if multiple {
                                return Err(syn::Error::new(
                                    flag.span(),
                                    "an argument cannot be both `injected` and `multiple`: \
                                     an injected argument consumes no query parameters",
                                ));
                            }
                            injected = true;
                        }
                        "multiple" => {
                            if multiple {
                                return Err(syn::Error::new(
                                    flag.span(),
                                    "duplicate argument flag `multiple`",
                                ));
                            }
                            if injected {
                                return Err(syn::Error::new(
                                    flag.span(),
                                    "an argument cannot be both `injected` and `multiple`: \
                                     an injected argument consumes no query parameters",
                                ));
                            }
                            multiple = true;
                        }
                        other => {
                            return Err(syn::Error::new(
                                flag.span(),
                                format!(
                                    "unknown argument flag `{other}`; \
                                     expected `injected` or `multiple`"
                                ),
                            ));
                        }
                    }
                }

                // A variadic argument holds several values, so its Rust type must be a container.
                // A dictionary (`BTreeMap<String, V>`, `serde_json::Map`) and a JSON value
                // (`serde_json::Value`) are containers too: each is read from all the parameters.
                let kind = if multiple { variadic_kind(&ty)? } else { None };
                if multiple && kind.is_none() {
                    let rendered = quote! { #ty }.to_string().replace(' ', "");
                    return Err(syn::Error::new_spanned(
                        &ty,
                        format!(
                            "a `multiple` argument must have a container type; \
                             `{rendered}` is not one. Expected `Vec<{rendered}>`"
                        ),
                    ));
                }
                // The reverse: a tuple, a dictionary or a JSON value takes several parameters,
                // which only the variadic argument can.
                if !multiple && !injected {
                    if let Some(what) = composite_only_type(&ty) {
                        let rendered = quote! { #ty }.to_string().replace(' ', "");
                        return Err(syn::Error::new_spanned(
                            &ty,
                            format!(
                                "{what} (`{rendered}`) is read from several parameters, so the \
                                 argument must be `multiple`; for a tuple use `Vec<{rendered}> multiple`"
                            ),
                        ));
                    }
                }

                // Injected arguments come from the context, not from a `Value`, so the option
                // conversions do not apply to them.
                if !injected {
                    match &kind {
                        Some(VariadicKind::List(element)) => {
                            check_option_argument(&name.to_string(), element)?
                        }
                        // Components and dictionary values were checked by `variadic_kind`.
                        Some(VariadicKind::Tuples(_))
                        | Some(VariadicKind::Group(_))
                        | Some(VariadicKind::Map(_))
                        | Some(VariadicKind::JsonMap)
                        | Some(VariadicKind::Json) => {}
                        None => check_option_argument(&name.to_string(), &ty)?,
                    }
                }

                let default_value = if input.peek(syn::Token![=]) {
                    let eq: syn::Token![=] = input.parse()?;
                    // A variadic argument defaults to the empty list and cannot carry another
                    // default, as in Python's `*args` and C varargs.
                    if multiple {
                        return Err(syn::Error::new(
                            eq.span,
                            "a `multiple` argument cannot have a default value; \
                             it defaults to the empty list",
                        ));
                    }
                    Some(DefaultValue::parse(input)?)
                } else {
                    None
                };

                let mut label = None;
                let mut description: Option<String> = None;
                let mut columns: Vec<String> = Vec::new();
                let mut gui = ArgumentGUIInfo::TextField(40);
                let mut gui_explicit = false;
                let mut enum_spec: Option<EnumParameterSpec> = None;
                let mut node_kind: Option<syn::Ident> = None;
                let mut node_ext: Option<syn::LitStr> = None;
                let mut node_form: Option<syn::Ident> = None;
                if input.peek(syn::token::Paren) {
                    let content;
                    syn::parenthesized!(content in input);
                    while !content.is_empty() {
                        let stmt: CommandParameterStatement = content.parse()?;
                        match stmt {
                            CommandParameterStatement::Label(l) => label = Some(l),
                            CommandParameterStatement::Description(d) => description = Some(d),
                            CommandParameterStatement::Columns(names, span) => {
                                // A custom element type's size is only known at registration,
                                // where the metadata check compares the two.
                                let expected = match &kind {
                                    Some(VariadicKind::Tuples(components)) => Some(components.len()),
                                    Some(VariadicKind::Group(_)) => None,
                                    Some(VariadicKind::List(_))
                                    | Some(VariadicKind::Map(_))
                                    | Some(VariadicKind::JsonMap)
                                    | Some(VariadicKind::Json)
                                    | None => {
                                        return Err(syn::Error::new(
                                            span,
                                            "`columns` names the components of a tuple element; \
                                             it applies to a `Vec<(A, B, …)> multiple` argument",
                                        ));
                                    }
                                };
                                if let Some(expected) = expected {
                                    if names.len() != expected {
                                        return Err(syn::Error::new(
                                            span,
                                            format!(
                                                "`columns` has {} names, but the element has {expected} components",
                                                names.len()
                                            ),
                                        ));
                                    }
                                }
                                columns = names;
                            }
                            CommandParameterStatement::Gui(g) => {
                                gui = g;
                                gui_explicit = true;
                            }
                            CommandParameterStatement::Enum(spec) => {
                                if enum_spec.is_some() {
                                    return Err(syn::Error::new(
                                        name.span(),
                                        "Duplicate enum/enum_ref specification",
                                    ));
                                }
                                enum_spec = Some(spec);
                            }
                            CommandParameterStatement::EnumRef(spec) => {
                                if enum_spec.is_some() {
                                    return Err(syn::Error::new(
                                        name.span(),
                                        "Cannot combine enum and enum_ref",
                                    ));
                                }
                                enum_spec = Some(EnumParameterSpec::Ref(spec));
                            }
                            CommandParameterStatement::Node(kind) => {
                                if node_kind.is_some() {
                                    return Err(syn::Error::new(kind.span(), "duplicate `node`"));
                                }
                                node_kind = Some(kind);
                            }
                            CommandParameterStatement::Ext(ext) => {
                                if node_ext.is_some() {
                                    return Err(syn::Error::new(ext.span(), "duplicate `ext`"));
                                }
                                node_ext = Some(ext);
                            }
                            CommandParameterStatement::Form(form) => {
                                if node_form.is_some() {
                                    return Err(syn::Error::new(form.span(), "duplicate `form`"));
                                }
                                node_form = Some(form);
                            }
                        }
                        if content.peek(syn::Token![,]) {
                            content.parse::<syn::Token![,]>()?;
                        }
                    }
                }

                if enum_spec.is_some() && kind.as_ref().is_some_and(|k| !k.is_list()) {
                    return Err(syn::Error::new(
                        name.span(),
                        "an enum applies to a plain list (`Vec<T> multiple`), not to tuples, a dictionary or a JSON value",
                    ));
                }
                if let Some(spec) = &enum_spec {
                    let _ = spec.resolved_type()?;
                    default_value_fits_enum(&default_value, spec)?;
                }

                let node_spec = node_parameter_spec(
                    &name,
                    &ty,
                    node_kind,
                    node_ext,
                    node_form,
                    enum_spec.is_some(),
                    multiple,
                )?;

                Ok(CommandParameter::Param {
                    name,
                    ty,
                    injected,
                    multiple,
                    default_value,
                    label,
                    description,
                    columns,
                    gui,
                    gui_explicit,
                    enum_spec,
                    node_spec,
                })
            }
        } else {
            Err(input.error("Expected parameter or 'context'"))
        }
    }
}

impl Parse for CommandSignature {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let is_async = input.parse::<syn::Token![async]>().is_ok();
        input.parse::<syn::Token![fn]>()?;
        let name: syn::Ident = input.parse()?;
        let content;
        syn::parenthesized!(content in input);

        // The state keyword and `context` are recognised by form, not by position: `context` may
        // appear anywhere, and the state must precede every argument (only `context` may come
        // before it). The state is kept out of `parameters`; `state_position` records where the
        // wrapper passes it.
        let items = content.parse_terminated(SignatureItem::parse, syn::Token![,])?;
        let mut state_parameter = StateParameter::None;
        let mut state_keyword: Option<syn::Ident> = None;
        let mut state_position = 0usize;
        let mut context_seen = false;
        let mut parameters = Vec::new();
        for item in items {
            match item {
                SignatureItem::State(state, keyword) => {
                    if state_keyword.is_some() {
                        return Err(syn::Error::new(
                            keyword.span(),
                            "the state parameter is declared twice",
                        ));
                    }
                    let follows_argument = parameters.iter().any(|p| match p {
                        CommandParameter::Param { .. } => true,
                        CommandParameter::Context => false,
                    });
                    if follows_argument {
                        return Err(syn::Error::new(
                            keyword.span(),
                            format!(
                                "the state parameter `{keyword}` must come before every argument; \
                                 only `context` may precede it"
                            ),
                        ));
                    }
                    state_position = parameters.len();
                    state_parameter = state;
                    state_keyword = Some(keyword);
                }
                SignatureItem::Context(span) => {
                    if context_seen {
                        return Err(syn::Error::new(span, "`context` is declared twice"));
                    }
                    context_seen = true;
                    parameters.push(CommandParameter::Context);
                }
                SignatureItem::Param(parameter) => parameters.push(parameter),
            }
        }

        // A `multiple` argument consumes every remaining action parameter, so any argument
        // declared after it can never receive one: it would silently take its default, or report
        // "missing" for a value the caller did supply. Reject the declaration instead.
        //
        // Injected arguments and `context` are exempt - neither consumes a query parameter, so
        // neither is starved.
        //
        // This is VARIADIC-ARGUMENT-STARVES-LATER-ARGUMENTS, closed at compile time for
        // macro-registered commands. Hand-built `CommandMetadata` remains unguarded.
        let mut variadic: Option<&syn::Ident> = None;
        for parameter in parameters.iter() {
            match parameter {
                CommandParameter::Param {
                    name,
                    injected,
                    multiple,
                    ..
                } => {
                    if let Some(variadic_name) = variadic {
                        if !*injected {
                            return Err(syn::Error::new(
                                name.span(),
                                format!(
                                    "argument `{name}` follows the `multiple` argument \
                                     `{variadic_name}` and can never receive a value"
                                ),
                            ));
                        }
                    } else if *multiple {
                        variadic = Some(name);
                    }
                }
                CommandParameter::Context => {}
            }
        }

        input.parse::<syn::Token![->]>()?;
        let result_type = input.parse()?;

        // Parse command signature statements (e.g. label: "foo", doc: "bar")
        let mut command_statements = Vec::new();
        while input.peek(syn::Ident) {
            command_statements.push(input.parse()?);
        }

        // Optionally, set namespace/realm from statements if present
        let mut namespace = String::new();
        let mut realm = String::new();
        let mut label = None;
        let mut doc = None;
        let mut hints: Vec<(String, String)> = Vec::new();
        let mut presets = Vec::new();
        let mut next = Vec::new();
        let mut filename = String::new();
        let mut volatile: bool = false;
        let mut cached: Option<bool> = None;
        let mut payload_required: bool = false;
        let mut expires: String = String::new();
        let mut impl_version: Option<CommandImplVersionSpec> = None;
        for stmt in &command_statements {
            match stmt {
                CommandSignatureStatement::Namespace(ns) => namespace = ns.clone(),
                CommandSignatureStatement::Realm(r) => realm = r.clone(),
                CommandSignatureStatement::Label(l) => label = Some(l.clone()),
                CommandSignatureStatement::Doc(d) => doc = Some(d.clone()),
                CommandSignatureStatement::Hint(key, value) => {
                    let key_str = key.to_string();
                    if hints.iter().any(|(k, _)| *k == key_str) {
                        return Err(syn::Error::new(
                            key.span(),
                            format!("duplicate command hint `{key_str}`"),
                        ));
                    }
                    hints.push((key_str, value.clone()));
                }
                CommandSignatureStatement::Preset(command_preset) => {
                    presets.push(command_preset.clone());
                }
                CommandSignatureStatement::Next(command_preset) => {
                    next.push(command_preset.clone());
                }
                CommandSignatureStatement::Filename(f) => filename = f.clone(),
                CommandSignatureStatement::Volatile(b) => {
                    volatile = *b;
                }
                CommandSignatureStatement::Cached(b) => {
                    cached = Some(*b);
                }
                CommandSignatureStatement::PayloadRequired(b) => {
                    payload_required = *b;
                }
                CommandSignatureStatement::Expires(s) => {
                    expires = s.clone();
                }
                CommandSignatureStatement::Version(v) => {
                    impl_version = Some(v.clone());
                }
            }
        }

        Ok(CommandSignature {
            is_async,
            name,
            label,
            doc,
            hints,
            state_parameter,
            parameters,
            result_type,
            namespace,
            realm,
            presets,
            next,
            filename,
            volatile,
            cached,
            payload_required,
            expires,
            impl_version,
            state_position,
            wrapper_version: WrapperVersion::V2,
        })
    }
}

/// `context` and its alias `Context` name the execution context, never an argument.
fn is_context_keyword(ident: &syn::Ident) -> bool {
    ident == "context" || ident == "Context"
}

impl StateParameter {
    /// The state kind a keyword names: `Some` for `state`, `value` and `text`, never
    /// `StateParameter::None`. Whether the identifier *is* the keyword depends on its form - a
    /// keyword is bare, while `value: String` is an argument - which the caller checks.
    fn from_keyword(ident: &syn::Ident) -> Option<StateParameter> {
        match ident.to_string().as_str() {
            "state" => Some(StateParameter::State),
            "value" => Some(StateParameter::Value),
            "text" => Some(StateParameter::Text),
            _ => None,
        }
    }
}

/// One entry of a command's parenthesised parameter list, before it is split into
/// `CommandSignature::state_parameter` and `CommandSignature::parameters`.
enum SignatureItem {
    /// A bare state keyword, kept with its identifier for error messages.
    State(StateParameter, syn::Ident),
    /// `context` or `Context`.
    Context(proc_macro2::Span),
    /// A command argument.
    Param(CommandParameter),
}

impl Parse for SignatureItem {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(syn::Ident) {
            let fork = input.fork();
            let ident: syn::Ident = fork.parse()?;
            // A state keyword is bare; followed by `:` the same word names an argument.
            if !fork.peek(syn::Token![:]) {
                if let Some(state) = StateParameter::from_keyword(&ident) {
                    input.parse::<syn::Ident>()?;
                    return Ok(SignatureItem::State(state, ident));
                }
            }
            if is_context_keyword(&ident) {
                return match input.parse::<CommandParameter>()? {
                    CommandParameter::Context => Ok(SignatureItem::Context(ident.span())),
                    parameter @ CommandParameter::Param { .. } => {
                        Ok(SignatureItem::Param(parameter))
                    }
                };
            }
        }
        Ok(SignatureItem::Param(input.parse()?))
    }
}

impl Parse for ResultType {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(syn::Ident) {
            let ident: syn::Ident = input.parse()?;
            match ident.to_string().as_str() {
                "value" => Ok(ResultType::Value),
                "result" => Ok(ResultType::Result),
                other => Err(syn::Error::new(
                    ident.span(),
                    format!("Unknown result type '{}'", other),
                )),
            }
        } else {
            Err(input.error("Expected result type identifier (Value or Result)"))
        }
    }
}

impl ResultType {
    pub fn convert_result(&self) -> proc_macro2::TokenStream {
        match self {
            ResultType::Result => quote! { res },
            ResultType::Value => quote! { Ok(res) },
        }
    }
}

struct CommandSignatureExt {
    cr: syn::Ident,
    sig: CommandSignature,
}

impl Parse for CommandSignatureExt {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        // Parse the identifier for the command registry (e.g., cr)
        let cr: syn::Ident = input.parse()?;
        // Parse a comma
        input.parse::<syn::Token![,]>()?;
        // Parse the command signature
        let sig: CommandSignature = input.parse()?;
        Ok(CommandSignatureExt { cr, sig })
    }
}

pub(crate) fn register_command_impl(input: TokenStream) -> TokenStream {
    let mut sig = parse_macro_input!(input as CommandSignatureExt);
    sig.sig.wrapper_version = WrapperVersion::V2;
    let register_fn = sig.sig.command_registration();
    let register_fn_name = sig.sig.register_fn_name();
    let cr = sig.cr;
    let gen = quote! {
        {
            use futures::FutureExt;
            #register_fn
            #register_fn_name(#cr)
        }
    };
    gen.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;
    use syn::parse_quote;

    #[test]
    fn extract_all_parameters_basic() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32, b: String injected, c: f64) -> result
        };
        let tokens = sig.extract_all_parameters();
        let expected = quote! {
            let a__par: i32 = arguments.get(0usize, "a")?;
            let b__par: String = arguments.get_injected(1usize, "b", context.clone())?;
            let c__par: f64 = arguments.get(2usize, "c")?;
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn extract_all_parameters_with_context_first() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, context, a: i32) -> result
        };
        let tokens = sig.extract_all_parameters();
        let expected = quote! {
            let a__par: i32 = arguments.get(0usize, "a")?;
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn extract_all_parameters_with_context_middle_and_injected() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32, context, b: String injected, c: f64) -> result
        };
        let tokens = sig.extract_all_parameters();
        let expected = quote! {
            let a__par: i32 = arguments.get(0usize, "a")?;
            let b__par: String = arguments.get_injected(1usize, "b", context.clone())?;
            let c__par: f64 = arguments.get(2usize, "c")?;
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn extract_all_parameters_with_context_last() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32, b: String injected, context) -> result
        };
        let tokens = sig.extract_all_parameters();
        let expected = quote! {
            let a__par: i32 = arguments.get(0usize, "a")?;
            let b__par: String = arguments.get_injected(1usize, "b", context.clone())?;
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn wrapper_fn_signature_sync() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state) -> result
        };
        let tokens = sig.wrapper_fn_signature();
        let expected = quote! {
            #[allow(non_snake_case)]
            fn test_fn__CMD_(
                state : &liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                arguments : liquers_core::commands::CommandArguments<CommandEnvironment>,
                context : Context<CommandEnvironment>,
            ) -> core::result::Result<<CommandEnvironment as liquers_core::context::Environment>::Value, liquers_core::error::Error>
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn wrapper_fn_signature_text() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(text) -> result
        };
        let tokens = sig.state_argument_parameter().unwrap();
        let expected = quote! {
            state.try_into_string()?.as_str()
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn wrapper_fn_signature_async() {
        let sig: CommandSignature = syn::parse_quote! {
            async fn test_fn(state) -> result
        };
        let tokens = sig.wrapper_fn_signature();
        let expected = quote! {
            #[allow(non_snake_case)]
            fn test_fn__CMD_(
                state : liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                arguments : liquers_core::commands::CommandArguments<CommandEnvironment>,
                context : Context<CommandEnvironment>,
            ) -> liquers_core::maybe_send::BoxFuture<
                'static,
                core::result::Result<<CommandEnvironment as liquers_core::context::Environment>::Value, liquers_core::error::Error>
            >
        };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn command_wrapper_basic() {
        let _input: proc_macro2::TokenStream = quote! {
            fn test_fn(state, a: i32, b: String injected, c: f64) -> result
        };
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32, b: String injected, c: f64) -> result
        };
        let expanded = sig.command_wrapper();
        /*
        let expected1 = quote! {
            fn test_fn__CMD_(
                state: &liquers_core::state::State<CommandValue>,
                arguments: &mut liquers_core::commands::CommandArguments<CommandValue>,
                context: CommandContext,
            ) -> core::result::Result<CommandValue, liquers_core::error::Error>
            {
                let a__par: i32 = arguments.get()?;
                let b__par: String = arguments.get_injected("b", context.clone())?;
                let c__par: f64 = arguments.get()?;
                let res = test_fn(state, a__par, b__par, c__par);
                res
            }
        };
        */
        let expected = quote! {
            #[allow(non_snake_case)]
            fn test_fn__CMD_(
                state : &liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                arguments : liquers_core::commands::CommandArguments<CommandEnvironment>,
                context : Context<CommandEnvironment>,
            ) -> core::result::Result<<CommandEnvironment as liquers_core::context::Environment>::Value, liquers_core::error::Error>
            {
                let a__par:i32 = arguments.get(0usize , "a")?;
                let b__par:String = arguments.get_injected (1usize, "b", context.clone())?;
                let c__par : f64 = arguments.get(2usize , "c")?;
                let res = test_fn(state, a__par, b__par, c__par);
                res
            }
        };
        assert_eq!(
            expanded.to_string().replace(" ", ""),
            expected.to_string().replace(" ", "")
        );
    }

    #[test]
    fn test_argument_type_expression_i32() {
        let param = CommandParameter::Param {
            name: parse_quote! { a },
            ty: parse_quote! { i32 },
            injected: false,
            multiple: false,
            default_value: None,
            label: None,
            gui: ArgumentGUIInfo::TextField(20),
            description: None,
            columns: Vec::new(),
            gui_explicit: false,
            enum_spec: None,
            node_spec: None,
        };
        let tokens = param.argument_type_expression();
        let expected = quote! { liquers_core::command_metadata::ArgumentType::Integer };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn test_argument_type_expression_option_i32() {
        let param = CommandParameter::Param {
            name: parse_quote! { a },
            ty: parse_quote! { Option<i32> },
            injected: false,
            multiple: false,
            default_value: None,
            label: None,
            gui: ArgumentGUIInfo::TextField(20),
            description: None,
            columns: Vec::new(),
            gui_explicit: false,
            enum_spec: None,
            node_spec: None,
        };
        let tokens = param.argument_type_expression();
        let expected = quote! { liquers_core::command_metadata::ArgumentType::IntegerOption };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn test_argument_type_expression_f64() {
        let param = CommandParameter::Param {
            name: parse_quote! { a },
            ty: parse_quote! { f64 },
            injected: false,
            multiple: false,
            default_value: None,
            label: None,
            gui: ArgumentGUIInfo::TextField(20),
            description: None,
            columns: Vec::new(),
            gui_explicit: false,
            enum_spec: None,
            node_spec: None,
        };
        let tokens = param.argument_type_expression();
        let expected = quote! { liquers_core::command_metadata::ArgumentType::Float };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn option_f64_maps_to_float_option() {
        let param = CommandParameter::Param {
            name: parse_quote! { a },
            ty: parse_quote! { Option<f64> },
            injected: false,
            multiple: false,
            default_value: None,
            label: None,
            gui: ArgumentGUIInfo::TextField(20),
            description: None,
            columns: Vec::new(),
            gui_explicit: false,
            enum_spec: None,
            node_spec: None,
        };
        let tokens = param.argument_type_expression();
        let expected = quote! { liquers_core::command_metadata::ArgumentType::FloatOption };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn test_argument_type_expression_string() {
        let param = CommandParameter::Param {
            name: parse_quote! { a },
            ty: parse_quote! { String },
            injected: false,
            multiple: false,
            default_value: None,
            label: None,
            gui: ArgumentGUIInfo::TextField(20),
            description: None,
            columns: Vec::new(),
            gui_explicit: false,
            enum_spec: None,
            node_spec: None,
        };
        let tokens = param.argument_type_expression();
        let expected = quote! { liquers_core::command_metadata::ArgumentType::String };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn test_argument_type_expression_value() {
        let param = CommandParameter::Param {
            name: parse_quote! { a },
            ty: parse_quote! { Value },
            injected: false,
            multiple: false,
            default_value: None,
            label: None,
            gui: ArgumentGUIInfo::TextField(20),
            description: None,
            columns: Vec::new(),
            gui_explicit: false,
            enum_spec: None,
            node_spec: None,
        };
        let tokens = param.argument_type_expression();
        let expected = quote! { liquers_core::command_metadata::ArgumentType::Any };
        assert_eq!(tokens.to_string(), expected.to_string());
    }

    #[test]
    fn test_parse_preset_command_signature_statement() {
        let stmt: CommandSignatureStatement = syn::parse_quote! {
            preset: "action1" (label: "Preset 1", description: "First preset")
        };

        match stmt {
            CommandSignatureStatement::Preset(preset) => {
                assert_eq!(preset.action, "action1");
                assert_eq!(preset.label, "Preset 1");
                assert_eq!(preset.description, "First preset");
            }
            _ => panic!("Expected CommandSignatureStatement::Preset"),
        }
    }

    #[test]
    fn test_command_signature_with_label() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            label: "Test label"
        };

        assert_eq!(sig.label, Some("Test label".to_string()));
    }

    #[test]
    fn test_command_signature_with_hints() {
        let sig: CommandSignature = syn::parse_quote! {
            fn export(state) -> result
            label: "Export"
            hint icon: "download"
            hint toolbar: "main"
        };
        assert_eq!(
            sig.hints,
            vec![
                ("icon".to_string(), "download".to_string()),
                ("toolbar".to_string(), "main".to_string())
            ]
        );
        let code = sig.command_registration().to_string();
        assert!(
            code.contains("cm . hints . insert (\"icon\" . to_string () , \"download\" . into ())"),
            "{code}"
        );
    }

    /// AC-3: a repeated command hint key is a compile error, reported at the second key.
    #[test]
    fn register_command_rejects_duplicate_command_hint() {
        let parsed: syn::Result<CommandSignature> = syn::parse2(quote! {
            fn export(state) -> result
            hint icon: "download"
            hint icon: "upload"
        });
        let err = match parsed {
            Ok(_) => panic!("a duplicate hint key must be rejected"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("duplicate command hint `icon`"),
            "{err}"
        );
    }

    #[test]
    fn test_command_parameter_with_description() {
        let parsed: CommandParameter = syn::parse_quote! {
            width: i32 = 80 (label: "Width", description: "Maximum line width in characters")
        };
        let code = parsed
            .argument_info_expression()
            .map(|t| t.to_string())
            .unwrap_or_default();
        assert!(
            code.contains("description : \"Maximum line width in characters\" . to_string ()"),
            "{code}"
        );
    }

    #[test]
    fn test_command_signature_with_version_auto() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            version: auto
        };
        assert_eq!(sig.impl_version, Some(CommandImplVersionSpec::Auto));
    }

    #[test]
    fn test_command_signature_with_version_integer() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            version: 42
        };
        assert_eq!(sig.impl_version, Some(CommandImplVersionSpec::Value(42)));
    }

    #[test]
    fn test_command_signature_with_version_string() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            version: "short"
        };
        let expected = {
            let hash = blake3::hash("short".as_bytes());
            u128::from_be_bytes(hash.as_bytes()[0..16].try_into().unwrap_or([0u8; 16]))
        };
        assert_eq!(
            sig.impl_version,
            Some(CommandImplVersionSpec::StringHash(expected))
        );
    }

    #[test]
    fn test_command_signature_with_version_now() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            version: now
        };
        assert_eq!(sig.impl_version, Some(CommandImplVersionSpec::Now));
    }

    #[test]
    fn test_command_signature_with_default_value() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32 = 42) -> result
        };

        // Find the parameter 'a'
        let param = sig.parameters.iter().find_map(|p| {
            if let CommandParameter::Param {
                name,
                default_value,
                ..
            } = p
            {
                if name == "a" {
                    return Some(default_value);
                }
            }
            None
        });

        assert_eq!(param, Some(&Some(DefaultValue::Int(42))));

        let param = sig
            .parameters
            .iter()
            .find(|p| {
                if let CommandParameter::Param { name, .. } = p {
                    name == "a"
                } else {
                    false
                }
            })
            .unwrap();

        let info_tokens = param.argument_info_expression().unwrap();
        let info_string = info_tokens.to_string();

        assert!(info_string.contains("name : \"a\""));
        assert!(info_string.contains(
            "default : liquers_core :: command_metadata :: CommandParameterValue :: Value"
        ));
        assert!(info_string.contains("serde_json :: Number :: from (42i64)"));
        assert!(info_string.contains(
            "argument_type : liquers_core :: command_metadata :: ArgumentType :: Integer"
        ));
    }

    #[test]
    fn test_command_signature_with_default_query_value() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: String = query "abc/def") -> result
        };

        // Find the parameter 'a'
        let param = sig.parameters.iter().find_map(|p| {
            if let CommandParameter::Param {
                name,
                default_value,
                ..
            } = p
            {
                if name == "a" {
                    return Some(default_value);
                }
            }
            None
        });

        assert_eq!(
            param,
            Some(&Some(DefaultValue::Query("abc/def".to_string())))
        );

        let param = sig
            .parameters
            .iter()
            .find(|p| {
                if let CommandParameter::Param { name, .. } = p {
                    name == "a"
                } else {
                    false
                }
            })
            .unwrap();

        let info_tokens = param.argument_info_expression().unwrap();
        let info_string = info_tokens.to_string();

        assert!(info_string.contains("name : \"a\""));
        assert!(info_string.contains(
            "default : liquers_core :: command_metadata :: CommandParameterValue :: Query"
        ));
        assert!(info_string.contains("\"abc/def\""));
        assert!(info_string.contains(
            "argument_type : liquers_core :: command_metadata :: ArgumentType :: String"
        ));
    }

    #[test]
    fn test_command_signature_with_default_query_value_any() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: Value = query "abc/def") -> result
        };

        // Find the parameter 'a'
        let param = sig.parameters.iter().find_map(|p| {
            if let CommandParameter::Param {
                name,
                default_value,
                ..
            } = p
            {
                if name == "a" {
                    return Some(default_value);
                }
            }
            None
        });

        assert_eq!(
            param,
            Some(&Some(DefaultValue::Query("abc/def".to_string())))
        );

        let param = sig
            .parameters
            .iter()
            .find(|p| {
                if let CommandParameter::Param { name, .. } = p {
                    name == "a"
                } else {
                    false
                }
            })
            .unwrap();

        let info_tokens = param.argument_info_expression().unwrap();
        let info_string = info_tokens.to_string();

        assert!(info_string.contains("name : \"a\""));
        assert!(info_string.contains(
            "default : liquers_core :: command_metadata :: CommandParameterValue :: Query"
        ));
        assert!(info_string.contains("\"abc/def\""));
        assert!(info_string
            .contains("argument_type : liquers_core :: command_metadata :: ArgumentType :: Any"));
    }

    /// Tests for variadic (`multiple`) argument declarations.
    ///
    /// See `specs/design/register-command-option-value/`.
    mod option_arguments {
        use super::*;

        fn parse_err(ts: proc_macro2::TokenStream) -> String {
            match syn::parse2::<CommandSignature>(ts) {
                Ok(_) => panic!("declaration must not parse"),
                Err(e) => e.to_string(),
            }
        }

        fn registration_of(ts: proc_macro2::TokenStream) -> String {
            let mut sig: CommandSignature = syn::parse2(ts).expect("declaration must parse");
            sig.wrapper_version = WrapperVersion::V2;
            fuzzy(&sig.command_registration().to_string())
        }

        #[test]
        fn option_unsupported_inner_is_rejected() {
            for (decl, rendered) in [
                (
                    quote! { fn f(state, x: Option<Value>) -> result },
                    "Option<Value>",
                ),
                (
                    quote! { fn f(state, x: Option<String>) -> result },
                    "Option<String>",
                ),
                (
                    quote! { fn f(state, x: Option<Vec<u8>>) -> result },
                    "Option<Vec<u8>>",
                ),
            ] {
                let message = parse_err(decl);
                assert!(message.contains("argument 'x'"), "message: {message}");
                assert!(message.contains(rendered), "message: {message}");
                assert!(message.contains("x: String = \"\""), "message: {message}");
            }
        }

        #[test]
        fn option_widths_and_bool_map_to_option_types() {
            for (decl, expected) in [
                (
                    quote! { fn f(state, x: Option<i8>) -> result },
                    "ArgumentType::IntegerOption",
                ),
                (
                    quote! { fn f(state, x: Option<u16>) -> result },
                    "ArgumentType::IntegerOption",
                ),
                (
                    quote! { fn f(state, x: Option<usize>) -> result },
                    "ArgumentType::IntegerOption",
                ),
                (
                    quote! { fn f(state, x: Option<f32>) -> result },
                    "ArgumentType::FloatOption",
                ),
                (
                    quote! { fn f(state, x: Option<bool>) -> result },
                    "ArgumentType::BooleanOption",
                ),
            ] {
                let tokens = registration_of(decl);
                assert!(tokens.contains(expected), "expected {expected}: {tokens}");
            }
        }

        #[test]
        fn injected_option_is_not_checked() {
            registration_of(quote! { fn f(state, x: Option<String> injected) -> result });
        }
    }

    /// See `specs/design/variadic-arguments-declaration/`. Every check lives in `impl Parse`,
    /// so `syn::parse2` reaches it and the messages can be asserted directly - no `trybuild`
    /// dependency and no `.stderr` fixtures to keep in sync.
    mod variadic {
        use super::*;

        fn parse_err(ts: proc_macro2::TokenStream) -> String {
            match syn::parse2::<CommandSignature>(ts) {
                Ok(_) => panic!("declaration must not parse"),
                Err(e) => e.to_string(),
            }
        }

        fn registration_of(ts: proc_macro2::TokenStream) -> String {
            let mut sig: CommandSignature = syn::parse2(ts).expect("declaration must parse");
            sig.wrapper_version = WrapperVersion::V2;
            fuzzy(&sig.command_registration().to_string())
        }

        /// U7-U9 - a variadic declaration produces the right metadata and the right accessor.
        #[test]
        fn generates_multiple_metadata_and_accessor() {
            let tokens = registration_of(quote! {
                fn select_columns(state, columns: Vec<String> multiple) -> result
            });

            assert!(tokens.contains("multiple:true"), "tokens: {tokens}");
            assert!(
                tokens.contains("ArgumentType::String"),
                "argument type must come from the ELEMENT type, not be Any: {tokens}"
            );
            assert!(
                tokens.contains("arguments.get_multiple(0usize,\"columns\")?"),
                "tokens: {tokens}"
            );
            assert!(
                !tokens.contains("arguments.get(0usize,\"columns\")?"),
                "must not use `get`: {tokens}"
            );
        }

        /// The element type drives `ArgumentType`, which is what makes a non-string variadic
        /// argument work at all: `from_string` parses each parameter through it.
        #[test]
        fn element_type_drives_argument_type() {
            let ints = registration_of(quote! {
                fn pick_rows(state, rows: Vec<i64> multiple) -> result
            });
            assert!(ints.contains("ArgumentType::Integer"), "tokens: {ints}");

            let floats = registration_of(quote! {
                fn scale(state, factors: Vec<f64> multiple) -> result
            });
            assert!(floats.contains("ArgumentType::Float"), "tokens: {floats}");
        }

        /// U10 - the non-variadic path is untouched. Guards the claim that every existing
        /// `register_command!` invocation expands identically.
        #[test]
        fn scalar_expansion_is_unchanged() {
            let tokens = registration_of(quote! {
                fn test_fn(state, a: i32) -> result
                label: "Test label"
            });

            assert!(tokens.contains("multiple:false"), "tokens: {tokens}");
            assert!(
                tokens.contains("arguments.get(0usize,\"a\")?"),
                "tokens: {tokens}"
            );
            assert!(!tokens.contains("get_multiple"), "tokens: {tokens}");
        }

        /// The Rust type of a `multiple` argument selects its shape, argument type and accessor.
        #[test]
        fn variadic_shape_from_rust_type() {
            let tokens = registration_of(quote! {
                fn weights(state, pairs: Vec<(String, f64)> multiple) -> result
            });
            assert!(tokens.contains("shape:liquers_core::command_metadata::VariadicShape::Tuples(vec![<StringasParameterComponent>::argument_type(),<f64asParameterComponent>::argument_type()])")
                || tokens.contains("VariadicShape::Tuples(vec![<Stringasliquers_core::commands::ParameterComponent>::argument_type(),<f64asliquers_core::commands::ParameterComponent>::argument_type()])"),
                "tokens: {tokens}");
            assert!(tokens.contains("argument_type:liquers_core::command_metadata::ArgumentType::Any"), "tokens: {tokens}");
            assert!(tokens.contains("arguments.get_multiple_grouped(0usize,\"pairs\")?"), "tokens: {tokens}");
            assert!(tokens.contains("cm.check().to_error("), "a shaped command is checked: {tokens}");

            let tokens = registration_of(quote! {
                fn path(state, points: Vec<Point> multiple) -> result
            });
            assert!(tokens.contains("VariadicShape::Tuples(<Pointasliquers_core::commands::FromParameterGroup>::component_types())"), "tokens: {tokens}");
            assert!(tokens.contains("arguments.get_multiple_grouped(0usize,\"points\")?"), "tokens: {tokens}");

            let tokens = registration_of(quote! {
                fn place(state, word: String, layout: BTreeMap<String, i64> multiple) -> result
            });
            assert!(tokens.contains("VariadicShape::Map"), "tokens: {tokens}");
            assert!(tokens.contains("argument_type:<i64asliquers_core::commands::ParameterComponent>::argument_type()"), "tokens: {tokens}");
            assert!(tokens.contains("arguments.get_multiple_map(1usize,\"layout\")?"), "tokens: {tokens}");

            let tokens = registration_of(quote! {
                fn place(state, layout: serde_json::Map<String, serde_json::Value> multiple) -> result
            });
            assert!(tokens.contains("VariadicShape::Map"), "tokens: {tokens}");
            assert!(tokens.contains("get_multiple_map::<serde_json::Value>(0usize,\"layout\")?.into_iter().collect()"), "tokens: {tokens}");

            let tokens = registration_of(quote! {
                fn set_data(state, data: serde_json::Value multiple) -> result
            });
            assert!(tokens.contains("VariadicShape::Json"), "tokens: {tokens}");
            assert!(tokens.contains("arguments.get_multiple_json(0usize,\"data\")?"), "tokens: {tokens}");

            // A plain list is unchanged: no shape, no check.
            let tokens = registration_of(quote! {
                fn select_columns(state, columns: Vec<String> multiple) -> result
            });
            assert!(!tokens.contains("VariadicShape"), "tokens: {tokens}");
            assert!(!tokens.contains("cm.check()"), "tokens: {tokens}");
            let tokens = registration_of(quote! { fn load(state, keys: Vec<Key> multiple) -> result });
            assert!(tokens.contains("arguments.get_multiple(0usize,\"keys\")?"), "tokens: {tokens}");
        }

        /// What cannot be a shaped argument is refused when the macro expands.
        #[test]
        fn variadic_shape_rejections() {
            let m = parse_err(quote! { fn f(state, a: Vec<(String,)> multiple) -> result });
            assert!(m.contains("2 to 4"), "{m}");
            let m = parse_err(quote! { fn f(state, a: Vec<(i64, i64, i64, i64, i64)> multiple) -> result });
            assert!(m.contains("2 to 4"), "{m}");
            let m = parse_err(quote! { fn f(state, a: Vec<(String, Vec<i64>)> multiple) -> result });
            assert!(m.contains("one parameter"), "{m}");
            let m = parse_err(quote! { fn f(state, a: Vec<(String, Option<i64>)> multiple) -> result });
            assert!(m.contains("one parameter"), "{m}");
            let m = parse_err(quote! { fn f(state, a: BTreeMap<i64, String> multiple) -> result });
            assert!(m.contains("`String` keys"), "{m}");
            let m = parse_err(quote! { fn f(state, a: BTreeMap<String, Vec<String>> multiple) -> result });
            assert!(m.contains("one parameter"), "{m}");
            // No composite in a non-variadic position.
            for declaration in [
                quote! { fn f(state, a: (String, i64)) -> result },
                quote! { fn f(state, a: BTreeMap<String, String>) -> result },
                quote! { fn f(state, a: serde_json::Map<String, serde_json::Value>) -> result },
                quote! { fn f(state, a: serde_json::Value) -> result },
            ] {
                let m = parse_err(declaration);
                assert!(m.contains("must be `multiple`"), "{m}");
            }
            let m = parse_err(quote! { fn f(state, a: serde_json::Value multiple = "x") -> result });
            assert!(m.contains("cannot have a default"), "{m}");
            let m = parse_err(quote! { fn f(state, a: HashMap<String, String> multiple) -> result });
            assert!(m.contains("container type"), "{m}");
        }

        /// `columns:` names the components of a tuple element.
        #[test]
        fn variadic_shape_columns() {
            let tokens = registration_of(quote! {
                fn rename(state, pairs: Vec<(String, String)> multiple
                    (label: "Renames", columns: ["Old name", "New name"])) -> result
            });
            assert!(tokens.contains("columns:vec![\"Oldname\".to_string(),\"Newname\".to_string()]")
                || tokens.contains("columns:vec![\"Old name\".to_string(),\"New name\".to_string()]"), "tokens: {tokens}");

            // A custom element type: the count is checked at registration.
            let tokens = registration_of(quote! {
                fn path(state, points: Vec<Point> multiple (columns: ["x", "y"])) -> result
            });
            assert!(tokens.contains("columns:vec!["), "tokens: {tokens}");

            let m = parse_err(quote! {
                fn f(state, a: Vec<(String, String)> multiple (columns: ["only"])) -> result
            });
            assert!(m.contains("1 names") && m.contains("2 components"), "{m}");
            for declaration in [
                quote! { fn f(state, a: Vec<String> multiple (columns: ["a", "b"])) -> result },
                quote! { fn f(state, a: BTreeMap<String, String> multiple (columns: ["a", "b"])) -> result },
                quote! { fn f(state, a: String (columns: ["a"])) -> result },
            ] {
                let m = parse_err(declaration);
                assert!(m.contains("`columns` names the components"), "{m}");
            }
        }

        /// U11 - `multiple` needs a container type. The most likely mistake when converting an
        /// existing command, so the message renders the declared type and suggests the fix.
        #[test]
        fn rejects_non_container_type() {
            let m = parse_err(quote! { fn f(state, columns: String multiple) -> result });
            assert!(m.contains("container"), "{m}");
            assert!(m.contains("Vec<String>"), "must suggest the fix: {m}");
        }

        /// U12 - unknown flags are rejected. Before this, any identifier was parsed and compared
        /// to "injected", so a typo was silently discarded.
        #[test]
        fn rejects_unknown_flag() {
            let m = parse_err(quote! { fn f(state, columns: Vec<String> multipel) -> result });
            assert!(m.contains("multipel"), "{m}");
            assert!(m.contains("injected"), "must name the valid flags: {m}");
            assert!(m.contains("multiple"), "must name the valid flags: {m}");
        }

        /// U13 - mutually exclusive: an injected argument consumes no query parameters.
        #[test]
        fn rejects_injected_and_multiple_together() {
            let m = parse_err(quote! { fn f(state, c: Vec<String> injected multiple) -> result });
            assert!(m.contains("injected") && m.contains("multiple"), "{m}");

            let m = parse_err(quote! { fn f(state, c: Vec<String> multiple injected) -> result });
            assert!(m.contains("injected") && m.contains("multiple"), "{m}");
        }

        /// U14 - a repeated flag.
        #[test]
        fn rejects_duplicate_flag() {
            let m = parse_err(quote! { fn f(state, c: Vec<String> multiple multiple) -> result });
            assert!(m.to_lowercase().contains("duplicate"), "{m}");
        }

        /// U15 - a variadic argument defaults to the empty list and can carry no other default.
        #[test]
        fn rejects_default_on_variadic() {
            let m = parse_err(quote! { fn f(state, c: Vec<String> multiple = "x") -> result });
            assert!(m.contains("default"), "{m}");
            assert!(
                m.contains("empty list"),
                "must say what the default IS: {m}"
            );
        }

        /// U16 - VARIADIC-ARGUMENT-STARVES-LATER-ARGUMENTS, caught at compile time. Reports on
        /// the starved argument, because that is where the author must edit.
        #[test]
        fn rejects_argument_after_variadic() {
            let m = parse_err(quote! { fn f(state, a: Vec<String> multiple, b: i32) -> result });
            assert!(m.contains("`b`"), "must name the starved argument: {m}");
            assert!(m.contains("`a`"), "must name the variadic argument: {m}");
        }

        /// U17 - the exemptions. Neither an injected argument nor `context` consumes a query
        /// parameter, so neither is starved by a preceding variadic argument.
        #[test]
        fn injected_and_context_may_follow_a_variadic() {
            let ok = syn::parse2::<CommandSignature>(quote! {
                fn f(state, a: Vec<String> multiple, p: MyPayload injected, context) -> result
            });
            assert!(ok.is_ok(), "err: {:?}", ok.err().map(|e| e.to_string()));

            // ...and a plain argument after the injected one is still rejected.
            let m = parse_err(quote! {
                fn f(state, a: Vec<String> multiple, p: MyPayload injected, b: i32) -> result
            });
            assert!(m.contains("`b`"), "{m}");
        }

        /// `variadic_element_type` recognises `Vec<T>` and nothing else.
        #[test]
        fn element_type_helper_recognises_vec_only() {
            let vec_ty: syn::Type = parse_quote! { Vec<String> };
            assert!(variadic_element_type(&vec_ty).is_some());

            for ty in [
                parse_quote! { String },
                parse_quote! { Option<String> },
                parse_quote! { VecDeque<String> },
                parse_quote! { Vec<String, Global> },
            ] {
                let ty: syn::Type = ty;
                assert!(
                    variadic_element_type(&ty).is_none(),
                    "unexpectedly accepted {}",
                    quote! { #ty }
                );
            }
        }
    }

    fn fuzzy(s: &str) -> String {
        s.replace(' ', "").replace('\n', "")
    }

    #[test]
    fn test_command_registration_generates_function() {
        let mut sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            label: "Test label"
        };

        sig.wrapper_version = WrapperVersion::V2;

        let tokens = sig.command_registration();

        let expected = r#"
        #[allow(non_snake_case)]
        pub fn REGISTER__test_fn(
            registry: &mut liquers_core::commands::CommandRegistry<CommandEnvironment>
        ) -> core::result::Result<
            &mut liquers_core::command_metadata::CommandMetadata,
            liquers_core::error::Error
        > {
            #[allow(non_snake_case)]
            fn test_fn__CMD_(
                state: &liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                arguments: liquers_core::commands::CommandArguments<CommandEnvironment>,
                context: Context<CommandEnvironment>,
            ) -> core::result::Result<<CommandEnvironment as liquers_core::context::Environment>::Value, liquers_core::error::Error> {
                let a__par: i32 = arguments.get(0usize, "a")?;
                let res = test_fn(state, a__par);
                res
            }
            let mut cm = registry.register_command(
                liquers_core::command_metadata::CommandKey::new("", "", "test_fn"),
                test_fn__CMD_
            )?;
            cm.with_label("Test label");
            cm.arguments = vec![liquers_core::command_metadata::ArgumentInfo {
                name: "a".to_string(),
                label: "a".to_string(),
                default: liquers_core::command_metadata::CommandParameterValue::None,
                argument_type: liquers_core::command_metadata::ArgumentType::Integer,
                multiple: false,
                injected: false,
                gui_info: liquers_core::command_metadata::DEFAULT_GUI.clone(),
                ..Default::default()
            }];
            cm.with_filename("");
            Ok(cm)
        }
        "#;

        for (a, b) in fuzzy(&tokens.to_string())
            .split(",")
            .zip(fuzzy(expected).split(","))
        {
            assert_eq!(a, b);
        }
        assert!(tokens.to_string().contains("pub fn"));
        assert!(fuzzy(&tokens.to_string()).contains("cm.with_label"));
        assert!(fuzzy(&tokens.to_string()).contains("arguments.get(0usize,\"a\")?"));
        assert_eq!(fuzzy(&tokens.to_string()), fuzzy(expected));
    }

    #[test]
    fn test_command_registration_generates_async_function() {
        let mut sig: CommandSignature = syn::parse_quote! {
            async fn test_fn(state, a: i32) -> result
            label: "Test label"
        };

        sig.wrapper_version = WrapperVersion::V2;

        let tokens = sig.command_registration();

        let expected = r#"
        #[allow(non_snake_case)]
        pub fn REGISTER__test_fn(
            registry: &mut liquers_core::commands::CommandRegistry<CommandEnvironment>
        ) -> core::result::Result<
            &mut liquers_core::command_metadata::CommandMetadata,
            liquers_core::error::Error
        > {
            #[allow(non_snake_case)]
            fn test_fn__CMD_(
                state: liquers_core::state::State<<CommandEnvironment as liquers_core::context::Environment>::Value>,
                arguments: liquers_core::commands::CommandArguments<CommandEnvironment>,
                context: Context<CommandEnvironment>,
            ) -> liquers_core::maybe_send::BoxFuture<
                'static,
                core::result::Result<
                    <CommandEnvironment as liquers_core::context::Environment>::Value,
                    liquers_core::error::Error
                >
            > {
                liquers_core::maybe_send::MaybeBoxed::maybe_boxed(async move {
                    let a__par: i32 = arguments.get(0usize, "a")?;
                    let res = test_fn(state, a__par).await;
                    res
                })
            }
            let mut cm = registry.register_async_command(
                liquers_core::command_metadata::CommandKey::new("", "", "test_fn"),
                test_fn__CMD_
            )?;
            cm.with_label("Test label");
            cm.arguments = vec![liquers_core::command_metadata::ArgumentInfo {
                name: "a".to_string(),
                label: "a".to_string(),
                default: liquers_core::command_metadata::CommandParameterValue::None,
                argument_type: liquers_core::command_metadata::ArgumentType::Integer,
                multiple: false,
                injected: false,
                gui_info: liquers_core::command_metadata::DEFAULT_GUI.clone(),
                ..Default::default()
            }];
            cm.with_filename("");
            cm.with_async(true);
            Ok(cm)
        }
        "#;

        for (a, b) in fuzzy(&tokens.to_string())
            .split(",")
            .zip(fuzzy(expected).split(","))
        {
            assert_eq!(a, b);
        }
        assert!(tokens.to_string().contains("pub fn"));
        assert!(fuzzy(&tokens.to_string()).contains("cm.with_label"));
        assert!(fuzzy(&tokens.to_string()).contains("arguments.get(0usize,\"a\")?"));
        assert_eq!(fuzzy(&tokens.to_string()), fuzzy(expected));
    }

    #[test]
    fn test_command_registration_with_doc() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            label: "Test label"
            doc: "This is a test function"
        };

        let tokens = sig.command_registration();

        let expected_doc = "cm . with_doc (\"This is a test function\") ;";
        let expected_label = "cm . with_label (\"Test label\") ;";

        let tokens_str = tokens.to_string();

        assert!(&tokens_str.contains("pub fn REGISTER__test_fn"));
        assert!(&tokens_str.contains(expected_label));
        assert!(&tokens_str.contains(expected_doc));
    }

    #[test]
    fn test_command_registration_with_version_auto() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            version: auto
        };
        let tokens = sig.command_registration();
        let tokens_str = tokens.to_string();
        assert!(tokens_str.contains(
            "cm . impl_version = liquers_core :: metadata :: Version :: new (test_fn__VERSION_ ()) ;"
        ));
    }

    #[test]
    fn test_command_registration_with_version_now() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            version: now
        };
        let tokens = sig.command_registration();
        let tokens_str = tokens.to_string();
        assert!(tokens_str.contains(
            "cm . impl_version = liquers_core :: metadata :: Version :: from_time_now () ;"
        ));
    }

    #[test]
    fn test_command_registration_with_presets() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_fn(state, a: i32) -> result
            label: "Test label"
            doc: "This is a test function"
            preset: "action1"
            preset: "action2-x-y" (label: "Preset 2", description: "Second preset")
            next: "nextaction1"
        };

        let tokens = sig.command_registration();

        let tokens_str = tokens.to_string();

        // Check that the generated code contains the presets vector and both presets
        assert!(tokens_str.contains("cm . presets = vec ! ["));
        assert!(tokens_str.contains("liquers_core :: command_metadata :: CommandPreset :: new (\"action1\" , \"action1\" , \"\")"));
        assert!(tokens_str.contains("liquers_core :: command_metadata :: CommandPreset :: new (\"action2-x-y\" , \"Preset 2\" , \"Second preset\")"));
        assert!(tokens_str.contains("cm . with_label (\"Test label\") ;"));
        assert!(tokens_str.contains("cm . with_doc (\"This is a test function\") ;"));
        assert!(tokens_str.contains("cm . next = vec ! ["));
        assert!(tokens_str.contains("liquers_core :: command_metadata :: CommandPreset :: new (\"nextaction1\" , \"nextaction1\" , \"\")"));
    }

    #[test]
    fn test_nostate_command_registration1() {
        let sig: CommandSignature = syn::parse_quote! {
            fn nostate() -> result
        };

        let tokens = sig.command_registration();

        let tokens = fuzzy(&tokens.to_string());
        assert!(tokens.contains("letres=nostate();"));
        assert!(tokens.contains("cm.arguments=vec![];"));
    }

    #[test]
    fn test_nostate_command_registration2() {
        let sig: CommandSignature = syn::parse_quote! {
            fn nostate(context) -> result
        };

        let tokens = sig.command_registration();

        // `context` is passed to the function but occupies no argument slot.
        let tokens = fuzzy(&tokens.to_string());
        assert!(tokens.contains("letres=nostate(context);"));
        assert!(tokens.contains("cm.arguments=vec![];"));
    }

    #[test]
    fn test_config_command_registration() {
        let sig: CommandSignature = syn::parse_quote! {
            async fn config(
                default: Value = query "-R/config/config.yaml/-/from_yaml",
                context
            ) -> result
            label:    "Config"
            doc:      "Returns the default configuration parameters."
        };

        let tokens = sig.command_registration();

        let tokens = fuzzy(&tokens.to_string());
        assert!(tokens.contains("letdefault__par=arguments.get_value(0usize,\"default\")?;"));
        assert!(tokens.contains("letres=config(default__par,context).await;"));
        assert!(tokens.contains("try_to_query(\"-R/config/config.yaml/-/from_yaml\")"));
    }

    #[test]
    fn test_command_parameter_with_label_argument_info() {
        let param: CommandParameter = syn::parse_quote! {
            a: i32 = 42 (label: "My Argument")
        };

        // Generate ArgumentInfo token stream
        let info_tokens = param.argument_info_expression().unwrap();
        let info_string = info_tokens.to_string();

        // Check that the label is present and correct
        assert!(info_string.contains("label : \"My Argument\""));
        // Check that the name is present and correct
        assert!(info_string.contains("name : \"a\""));
        // Check that the argument type is correct
        assert!(info_string.contains(
            "argument_type : liquers_core :: command_metadata :: ArgumentType :: Integer"
        ));
    }

    #[test]
    fn gui_hints_accept_signed_numeric_literals() {
        let gui: ArgumentGUIInfo = syn::parse_quote! { FloatSlider(-3.0, 3.0, 0.05) };
        assert_eq!(
            gui,
            ArgumentGUIInfo::FloatSlider {
                min: -3.0,
                max: 3.0,
                step: 0.05,
                strict: false
            }
        );
        let gui: ArgumentGUIInfo = syn::parse_quote! { FloatSlider(-3, 3, 1) };
        assert_eq!(
            gui,
            ArgumentGUIInfo::FloatSlider {
                min: -3.0,
                max: 3.0,
                step: 1.0,
                strict: false
            }
        );
        let gui: ArgumentGUIInfo = syn::parse_quote! { IntegerSlider(-10, 10, 1) };
        assert_eq!(
            gui,
            ArgumentGUIInfo::IntegerSlider {
                min: -10,
                max: 10,
                step: 1,
                strict: false
            }
        );
        let gui: ArgumentGUIInfo = syn::parse_quote! { IntegerRange(-9223372036854775808, -1) };
        assert_eq!(
            gui,
            ArgumentGUIInfo::IntegerRange {
                min: i64::MIN,
                max: -1,
                strict: false
            }
        );
        // A float is still not an integer bound.
        assert!(syn::parse2::<ArgumentGUIInfo>(quote! { IntegerSlider(-1.5, 10, 1) }).is_err());
    }

    #[test]
    fn gui_hints_accept_strict() {
        let gui: ArgumentGUIInfo = syn::parse_quote! { FloatSlider(0.0, 1.0, 0.01, strict) };
        assert_eq!(
            gui,
            ArgumentGUIInfo::FloatSlider { min: 0.0, max: 1.0, step: 0.01, strict: true }
        );
        let gui: ArgumentGUIInfo = syn::parse_quote! { IntegerSlider(0, 10, 1, strict) };
        assert_eq!(
            gui,
            ArgumentGUIInfo::IntegerSlider { min: 0, max: 10, step: 1, strict: true }
        );
        let gui: ArgumentGUIInfo = syn::parse_quote! { IntegerRange(-5, 5, strict) };
        assert_eq!(gui, ArgumentGUIInfo::IntegerRange { min: -5, max: 5, strict: true });
        let tokens = gui.to_token_stream().to_string();
        assert!(tokens.contains("strict : true"), "{tokens}");
    }

    #[test]
    fn gui_hints_reject_an_unknown_trailing_word() {
        let error = syn::parse2::<ArgumentGUIInfo>(quote! { IntegerSlider(0, 10, 1, clamp) })
            .expect_err("unknown word");
        assert!(error.to_string().contains("expected `strict`"), "{error}");
        assert!(syn::parse2::<ArgumentGUIInfo>(quote! { FloatSlider(0.0, 1.0, 0.1, 2.0) }).is_err());
        assert!(syn::parse2::<ArgumentGUIInfo>(quote! { IntegerRange(0, 10, strict, strict) }).is_err());
    }

    #[test]
    fn default_and_enum_values_accept_a_leading_minus() {
        assert_eq!(
            syn::parse2::<DefaultValue>(quote! { -7 }).unwrap(),
            DefaultValue::Int(-7)
        );
        assert_eq!(
            syn::parse2::<DefaultValue>(quote! { -0.25 }).unwrap(),
            DefaultValue::Float(-0.25)
        );
        assert_eq!(
            syn::parse2::<EnumValueLiteral>(quote! { -6 }).unwrap(),
            EnumValueLiteral::Int(-6)
        );
        assert_eq!(
            syn::parse2::<EnumValueLiteral>(quote! { -1e3 }).unwrap(),
            EnumValueLiteral::Float(-1000.0)
        );
        assert!(syn::parse2::<DefaultValue>(quote! { - "x" }).is_err());
    }

    #[test]
    fn implicit_gui_uses_the_core_default_and_explicit_gui_overrides_it() {
        let implicit: CommandParameter = syn::parse_quote! { value: String };
        let implicit_info = implicit.argument_info_expression().unwrap().to_string();
        assert!(implicit_info.contains("DEFAULT_GUI . clone"));

        let explicit: CommandParameter = syn::parse_quote! {
            value: String (gui: TextField 12)
        };
        let explicit_info = explicit.argument_info_expression().unwrap().to_string();
        assert!(explicit_info.contains("ArgumentGUIInfo :: TextField (12usize)"));
        assert!(!explicit_info.contains("DEFAULT_GUI"));
    }

    #[test]
    fn test_async_command_sets_is_async_flag() {
        let sig: CommandSignature = syn::parse_quote! {
            async fn test_async(state) -> result
        };

        // Generate the registration code
        let tokens = sig.command_registration();
        let generated = tokens.to_string();

        // Verify that .with_async(true) is called for async commands
        assert!(
            generated.contains("with_async"),
            "Async command should call with_async()"
        );
        assert!(
            generated.contains("true"),
            "Async command should set is_async to true"
        );
    }

    #[test]
    fn test_sync_command_does_not_set_is_async_flag() {
        let sig: CommandSignature = syn::parse_quote! {
            fn test_sync(state) -> result
        };

        let tokens = sig.command_registration();
        let generated = tokens.to_string();

        // Sync commands should not call with_async()
        // (relying on the default false value)
        // OR they could explicitly call with_async(false) - either is acceptable
        // Just verify the code compiles and doesn't error
        assert!(
            !fuzzy(&generated).contains("with_async(true)"),
            "Sync command must not be registered as async"
        );
        assert!(
            !sig.is_async,
            "Sync command should have is_async=false in signature"
        );
    }

    #[test]
    fn test_parse_enum_list_metadata() {
        let param: CommandParameter = syn::parse_quote! {
            method: String (enum: ["nearest", "lanczos3"])
        };
        let info = param.argument_info_expression().unwrap().to_string();
        assert!(info.contains("ArgumentType :: Enum"));
        assert!(info.contains("alias : \"nearest\""));
        assert!(info.contains("EnumArgumentType :: String"));
        assert!(info.contains("others_allowed : false"));
        assert!(info.contains(
            "gui_info : liquers_core :: command_metadata :: ArgumentGUIInfo :: VerticalRadioEnum"
        ));
    }

    #[test]
    fn test_parse_enum_map_with_type_and_others() {
        let param: CommandParameter = syn::parse_quote! {
            quality: i32 (enum(type: int, others: true): {"low" => 1, "high" => 3})
        };
        let info = param.argument_info_expression().unwrap().to_string();
        assert!(info.contains("ArgumentType :: Enum"));
        assert!(info.contains("EnumArgumentType :: Integer"));
        assert!(info.contains("others_allowed : true"));
        assert!(info.contains("alias : \"low\""));
    }

    #[test]
    fn test_parse_enum_ref_metadata() {
        let param: CommandParameter = syn::parse_quote! {
            method: String (enum_ref: "img.resize_method")
        };
        let info = param.argument_info_expression().unwrap().to_string();
        assert!(info.contains("ArgumentType :: GlobalEnum (\"img.resize_method\""));
        assert!(info.contains(
            "gui_info : liquers_core :: command_metadata :: ArgumentGUIInfo :: EnumSelector"
        ));
    }

    /// recipe-tree AC-17: `node:` / `ext:` / `form:` build a Node argument type.
    #[test]
    fn test_parse_node_argument() {
        let param: CommandParameter = syn::parse_quote! {
            part: Value (node: local, ext: "glb")
        };
        let info = param.argument_info_expression().unwrap().to_string();
        assert!(info.contains("ArgumentType :: Node"), "{info}");
        assert!(info.contains("NodeArgument :: new (\"glb\")"), "{info}");
        assert!(info.contains("NodeLinkForm :: Resource"), "{info}");
        assert!(info.contains("ArgumentGUIInfo :: NodeSelector"), "{info}");
        let param: CommandParameter = syn::parse_quote! {
            dir: Key (node: local, ext: "glb", form: key)
        };
        let info = param.argument_info_expression().unwrap().to_string();
        assert!(info.contains("NodeLinkForm :: Key"), "{info}");
        // node-argument-recipe-form AC-3.
        let param: CommandParameter = syn::parse_quote! {
            part: Value (node: local, ext: "glb", form: recipe)
        };
        let info = param.argument_info_expression().unwrap().to_string();
        assert!(info.contains("NodeLinkForm :: Recipe"), "{info}");
    }

    /// recipe-tree AC-17: the options that do not fit together are compile errors.
    #[test]
    fn test_node_argument_errors() {
        let cases = [
            quote! { part: Value (ext: "glb") },
            quote! { part: Value (node: local) },
            quote! { part: Value (form: key) },
            quote! { part: Value (node: remote, ext: "glb") },
            quote! { part: Value (node: local, ext: ".glb") },
            quote! { part: String (node: local, ext: "glb", form: key) },
            quote! { part: String (node: local, ext: "glb", enum: ["a"]) },
            // node-argument-recipe-form AC-3.
            quote! { part: Key (node: local, ext: "glb", form: recipe) },
            quote! { part: String (node: local, ext: "glb", form: recipe) },
            quote! { part: Value (node: local, ext: "glb", form: other) },
        ];
        for case in cases {
            let parsed: syn::Result<CommandParameter> = syn::parse2(case.clone());
            assert!(parsed.is_err(), "{case} should be refused");
        }
    }

    #[test]
    fn test_enum_rejects_duplicate_alias() {
        let parsed: syn::Result<CommandParameter> = syn::parse2(quote! {
            method: String (enum: ["nearest", "nearest"])
        });
        assert!(parsed.is_err());
    }

    #[test]
    fn test_enum_rejects_combined_enum_and_enum_ref() {
        let parsed: syn::Result<CommandParameter> = syn::parse2(quote! {
            method: String (enum: ["nearest"], enum_ref: "img.resize_method")
        });
        assert!(parsed.is_err());
    }

    #[test]
    fn test_enum_default_alias_validation() {
        let parsed: syn::Result<CommandParameter> = syn::parse2(quote! {
            method: String = "unknown" (enum: ["nearest", "lanczos3"])
        });
        assert!(parsed.is_err());
    }

    /// Parses a signature that must be rejected and returns the error message.
    fn signature_error(tokens: proc_macro2::TokenStream) -> String {
        match syn::parse2::<CommandSignature>(tokens) {
            Ok(_) => panic!("the signature should have been rejected"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn signature_context_before_state_calls_in_declared_order() {
        let sig: CommandSignature = syn::parse_quote! {
            fn t(context, state, n: i64) -> result
        };
        assert_eq!(sig.state_parameter, StateParameter::State);
        assert_eq!(
            fuzzy(&sig.wrapper_arguments().to_string()),
            "context,state,n__par"
        );
        assert_eq!(
            fuzzy(&sig.extract_all_parameters().to_string()),
            fuzzy(&quote! { let n__par: i64 = arguments.get(0usize, "n")?; }.to_string())
        );

        let sig: CommandSignature = syn::parse_quote! { fn t(context, text) -> result };
        assert_eq!(
            fuzzy(&sig.wrapper_arguments().to_string()),
            "context,state.try_into_string()?.as_str()"
        );
    }

    #[test]
    fn signature_context_between_arguments_calls_in_declared_order() {
        let sig: CommandSignature = syn::parse_quote! {
            fn t(state, a: i64, context, b: String injected, c: String) -> result
        };
        assert_eq!(
            fuzzy(&sig.wrapper_arguments().to_string()),
            "state,a__par,context,b__par,c__par"
        );
    }

    #[test]
    fn signature_context_twice_is_rejected() {
        assert_eq!(
            signature_error(quote! { fn t(state, context, a: i64, context) -> result }),
            "`context` is declared twice"
        );
        assert_eq!(
            signature_error(quote! { fn t(context, state, Context) -> result }),
            "`context` is declared twice"
        );
    }

    #[test]
    fn signature_bare_keyword_is_state_typed_keyword_is_argument() {
        let sig: CommandSignature = syn::parse_quote! { fn t(value: String) -> result };
        assert_eq!(sig.state_parameter, StateParameter::None);
        assert_eq!(sig.parameters.len(), 1);
        assert_eq!(fuzzy(&sig.wrapper_arguments().to_string()), "value__par");

        let sig: CommandSignature = syn::parse_quote! { fn t(state, state: String) -> result };
        assert_eq!(sig.state_parameter, StateParameter::State);
        assert_eq!(
            fuzzy(&sig.wrapper_arguments().to_string()),
            "state,state__par"
        );

        let sig: CommandSignature = syn::parse_quote! { fn t(value) -> result };
        assert_eq!(sig.state_parameter, StateParameter::Value);
        assert!(sig.parameters.is_empty());
    }

    #[test]
    fn signature_state_after_argument_is_rejected() {
        assert_eq!(
            signature_error(quote! { fn t(a: i64, state) -> result }),
            "the state parameter `state` must come before every argument; \
             only `context` may precede it"
        );
    }

    #[test]
    fn signature_state_twice_is_rejected() {
        assert_eq!(
            signature_error(quote! { fn t(value, text) -> result }),
            "the state parameter is declared twice"
        );
    }

    #[test]
    fn signature_context_with_type_is_rejected() {
        assert_eq!(
            signature_error(quote! { fn t(state, context: i64) -> result }),
            "`context` is reserved for the execution context and takes no type"
        );
    }

    #[test]
    fn signature_empty_and_trailing_comma_still_parse() {
        let sig: CommandSignature = syn::parse_quote! { fn t() -> result };
        assert_eq!(sig.state_parameter, StateParameter::None);
        assert!(sig.parameters.is_empty());

        let sig: CommandSignature = syn::parse_quote! { fn t(state, a: i64,) -> result };
        assert_eq!(sig.state_parameter, StateParameter::State);
        assert_eq!(sig.parameters.len(), 1);
    }

    #[test]
    fn argument_hint_option_is_rejected() {
        assert_eq!(
            signature_error(quote! { fn t(state, a: i64 (hint icon: "x")) -> result }),
            "argument hints are not supported; `hint` would be ignored"
        );
    }

    /// plan-policy: `cached: <bool>` is a command statement like `volatile:`; an undeclared
    /// command leaves the metadata field `None`.
    #[test]
    fn parse_cached_statement() {
        let sig: CommandSignature = syn::parse_quote! {
            fn t(state) -> result
            cached: false
        };
        assert_eq!(sig.cached, Some(false));
        let sig: CommandSignature = syn::parse_quote! { fn t(state) -> result };
        assert_eq!(sig.cached, None);
        let bad = syn::parse_str::<CommandSignature>(r#"fn t(state) -> result cached: "x""#);
        assert!(bad.is_err(), "cached takes a boolean literal");
    }
}
