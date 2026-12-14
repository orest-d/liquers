//! Command metadata: what a command is called, what arguments it takes and how they are shown.
//!
//! # Purpose
//!
//! Every registered command has a [`CommandMetadata`] record, separate from the code that runs it.
//! The planner reads it to convert a query's text parameters into typed values, to resolve
//! defaults, links and enum aliases, and to refuse a wrong argument before anything runs; user
//! interfaces, validation and the MCP and language bindings read it to describe the command.
//!
//! # Main components
//!
//! - [`CommandMetadataRegistry`]: all commands, looked up by [`CommandKey`] (realm, namespace,
//!   name), with the default namespaces.
//! - [`CommandMetadata`]: one command — label, doc, arguments, presets, `next`, `filename`,
//!   caching and payload settings ([`PayloadRequirement`]).
//! - [`ArgumentInfo`] and [`ArgumentType`]: one argument and how its text is converted; an
//!   [`EnumArgument`] restricts it to named alternatives, and a [`NodeArgument`]
//!   (`ArgumentType::Node`) makes it name a file of the working folder, a recipe-tree node; its
//!   [`NodeLinkForm`] passes the node's value (`-R/`), key (`-R-key/`) or recipe (`-R-recipe/`).
//! - [`VariadicShape`] (`ArgumentInfo::shape`): how the parameters of a variadic (`multiple`)
//!   argument form its value — a plain list, tuples, a dictionary or a JSON value — with
//!   `ArgumentInfo::columns` naming a tuple's components.
//! - [`CommandParameterValue`]: a default — a literal, a query link or a pipeline.
//! - [`ArgumentGUIInfo`]: the widget a user interface draws for the argument.
//!
//! # Where it is used
//!
//! `register_command!` (`liquers-macro`) builds the records; `crate::plan` and
//! `crate::pipeline` plan against them; `crate::validate` checks queries offline against an
//! exported registry; the editors in `liquers-lib`, `liquers-mcp`'s tool schemas and the Python
//! bindings describe commands from them.
//!
//! # Related concepts
//!
//! [`crate::commands`] (the executable side of a command), `specs/reference/REGISTER_COMMAND_FSD.md`,
//! `specs/reference/RECIPE_TREES.md` (Node arguments).
//!
//! # Examples
//!
//! ```
//! use liquers_core::command_metadata::{ArgumentType, NodeArgument, NodeLinkForm};
//!
//! let node = ArgumentType::Node(NodeArgument::new("glb").with_form(NodeLinkForm::Key));
//! assert_ne!(node, ArgumentType::Node(NodeArgument::new("glb")));
//! ```

#![allow(unused_imports)]
#![allow(dead_code)]

use std::collections::HashMap;
use std::fmt::Display;

use crate::error::Error;
use crate::expiration::Expires;
use crate::issue_report::{Issue, IssueReport, IssueSeverity};
use crate::metadata::Version;
use crate::query::{ActionParameter, ActionRequest, Query, TryToQuery, RESERVED_ACTION_NAMES};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
mod validation_tests {
    use super::*;

    #[test]
    fn instruction_names_are_reserved_command_names() {
        for name in ["ns", "q", "v"] {
            for namespace in ["", "pl"] {
                let mut cm = CommandMetadata::new(name);
                cm.namespace = namespace.to_string();
                let report = cm.check();
                assert!(
                    report.has_errors(),
                    "{name} in '{namespace}' must be refused"
                );
                let text = format!("{report:?}");
                assert!(
                    text.contains(&format!("'{name}' is reserved")),
                    "{name}: {text}"
                );
            }
        }
    }

    #[test]
    fn names_resembling_instructions_are_not_reserved() {
        for name in ["qq", "vv", "nsx", "value"] {
            assert!(!CommandMetadata::new(name).check().has_errors(), "{name}");
        }
    }

    fn argument(name: &str, multiple: bool, injected: bool) -> ArgumentInfo {
        let mut argument = ArgumentInfo::argument(name);
        argument.multiple = multiple;
        argument.injected = injected;
        argument
    }

    fn shaped(shape: VariadicShape) -> CommandMetadata {
        let mut metadata = CommandMetadata::new("shaped");
        metadata.arguments = vec![ArgumentInfo::string_argument("items").set_multiple().with_shape(shape)];
        metadata
    }

    /// AC-5: a shape serializes beside `multiple`, and a plain list has no `shape` key at all,
    /// so registries written before shapes existed are unchanged.
    #[test]
    fn shape_round_trips_and_list_is_omitted() {
        let list = ArgumentInfo::string_argument("items").set_multiple();
        let json = serde_json::to_value(&list).expect("serialize");
        assert!(json.get("shape").is_none(), "{json}");
        assert!(json.get("columns").is_none(), "{json}");

        for (shape, expected) in [
            (
                VariadicShape::Tuples(vec![ArgumentType::String, ArgumentType::Integer]),
                serde_json::json!({"tuples": ["string", "int"]}),
            ),
            (VariadicShape::Map, serde_json::json!("map")),
            (VariadicShape::Json, serde_json::json!("json")),
        ] {
            let argument = ArgumentInfo::argument("items").set_multiple().with_shape(shape);
            let json = serde_json::to_value(&argument).expect("serialize");
            assert_eq!(json["shape"], expected);
            let back: ArgumentInfo = serde_json::from_value(json).expect("deserialize");
            assert_eq!(back, argument);
            let yaml = serde_yaml::to_string(&argument).expect("yaml");
            let back: ArgumentInfo = serde_yaml::from_str(&yaml).expect("from yaml");
            assert_eq!(back, argument);
        }
    }

    /// AC-6: hand-built metadata with a wrong shape is refused.
    #[test]
    fn shape_requires_multiple_and_valid_components() {
        let pairs = VariadicShape::Tuples(vec![ArgumentType::String, ArgumentType::String]);
        assert!(!shaped(pairs.clone()).check().has_errors());
        assert!(!shaped(VariadicShape::Map).check().has_errors());
        assert!(!shaped(VariadicShape::Json).check().has_errors());

        for shape in [pairs, VariadicShape::Map, VariadicShape::Json] {
            let mut metadata = shaped(shape);
            metadata.arguments[0].multiple = false;
            assert!(metadata.check().has_errors(), "a shape needs multiple");
        }
        let one = VariadicShape::Tuples(vec![ArgumentType::String]);
        assert!(shaped(one).check().has_errors(), "one component");
        let five = VariadicShape::Tuples(vec![ArgumentType::Integer; 5]);
        assert!(shaped(five).check().has_errors(), "five components");
        let option = VariadicShape::Tuples(vec![ArgumentType::String, ArgumentType::IntegerOption]);
        assert!(shaped(option).check().has_errors(), "an option component");
    }

    /// AC-14: component names are optional, and when given there is one per component.
    #[test]
    fn shape_columns_match_arity() {
        let pairs = VariadicShape::Tuples(vec![ArgumentType::String, ArgumentType::String]);
        let mut metadata = shaped(pairs);
        metadata.arguments[0] = metadata.arguments[0].clone().with_columns(&["Old name", "New name"]);
        assert!(!metadata.check().has_errors());
        let json = serde_json::to_value(&metadata.arguments[0]).expect("serialize");
        assert_eq!(json["columns"], serde_json::json!(["Old name", "New name"]));

        metadata.arguments[0] = metadata.arguments[0].clone().with_columns(&["Only one"]);
        assert!(metadata.check().has_errors(), "wrong number of columns");

        let mut map = shaped(VariadicShape::Map);
        map.arguments[0] = map.arguments[0].clone().with_columns(&["Key", "Value"]);
        assert!(map.check().has_errors(), "columns need a tuple shape");
    }

    #[test]
    fn multiple_must_be_last_query_consuming_argument() {
        let mut metadata = CommandMetadata::new("test");
        metadata.arguments = vec![
            argument("values", true, false),
            argument("tail", false, false),
        ];
        let report = metadata.check();
        assert!(report.has_errors());
        assert!(report
            .issues()
            .iter()
            .any(|issue| issue.message().contains("starved")));
    }

    #[test]
    fn injected_argument_may_follow_multiple() {
        let mut metadata = CommandMetadata::new("test");
        metadata.arguments = vec![
            argument("values", true, false),
            argument("context", false, true),
        ];
        assert!(!metadata.check().has_errors());
    }

    #[test]
    fn injected_multiple_is_invalid() {
        let mut metadata = CommandMetadata::new("test");
        metadata.arguments = vec![argument("values", true, true)];
        assert!(metadata.check().has_errors());
    }
}

// TODO: Label and description for alternatives
/// Single alternative of an enum argument, see EnumArgument
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct EnumArgumentAlternative {
    pub alias: String,
    pub value: CommandParameterValue,
}

/// Type of an enum argument, see EnumArgument
/// This is a restricted version of ArgumentType to prevent circular type definition
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub enum EnumArgumentType {
    #[serde(rename = "string")]
    #[default]
    String,
    #[serde(rename = "int", alias = "integer")]
    Integer,
    #[serde(rename = "int_opt")]
    IntegerOption,
    #[serde(rename = "float", alias = "number")]
    Float,
    #[serde(rename = "float_opt")]
    FloatOption,
    #[serde(rename = "bool", alias = "boolean")]
    Boolean,
    #[serde(rename = "bool_opt")]
    BooleanOption,
    #[serde(rename = "any")]
    Any,
}

//TODO: add support for value with type_identifier

/// Enum argument type specification
/// EnumArgument specifies string aliases for values via vector of EnumArgumentAlternative.
/// Besides alternatives (values) EnumArgument has name and a value type.
/// If others_allowed is false, then only the values from the vector 'values' are allowed.
/// If others_allowed is true, then any value is allowed, but it must conform to the value_type.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct EnumArgument {
    pub name: String,
    pub values: Vec<EnumArgumentAlternative>,
    pub others_allowed: bool,
    pub value_type: EnumArgumentType,
}

impl EnumArgument {
    pub fn new(name: &str) -> Self {
        EnumArgument {
            name: name.to_string(),
            values: Vec::new(),
            others_allowed: false,
            value_type: EnumArgumentType::Any,
        }
    }
    pub fn with_string_value(mut self, alias: &str, value: &str) -> Self {
        self.value_type = EnumArgumentType::String;
        self.values.push(EnumArgumentAlternative {
            alias: alias.to_string(),
            value: CommandParameterValue::Value(Value::String(value.to_string())),
        });
        self
    }
    pub fn with_alternative(self, alias: &str) -> Self {
        self.with_string_value(alias, alias)
    }
    pub fn with_int_value(mut self, alias: &str, value: i32) -> Self {
        self.value_type = EnumArgumentType::Integer;
        self.values.push(EnumArgumentAlternative {
            alias: alias.to_string(),
            value: CommandParameterValue::Value(Value::Number(serde_json::Number::from(value))),
        });
        self
    }
    pub fn with_value<T: Into<Value>>(mut self, alias: &str, value: T) -> Self {
        self.values.push(EnumArgumentAlternative {
            alias: alias.to_string(),
            value: CommandParameterValue::from_value(value.into()),
        });
        self
    }

    pub fn with_link(mut self, alias: &str, query: Query) -> Self {
        self.values.push(EnumArgumentAlternative {
            alias: alias.to_string(),
            value: CommandParameterValue::Query(query),
        });
        self
    }
    pub fn with_value_type(mut self, value_type: EnumArgumentType) -> Self {
        self.value_type = value_type;
        self
    }
    pub fn with_others_allowed(mut self) -> Self {
        self.others_allowed = true;
        self
    }

    /// Convert alias of an enum alternative
    /// If the name is not found in the alternatives, then DefaultValue::NoDefault is returned
    pub fn expand_alias(&self, alias: &str) -> CommandParameterValue {
        for alternative in &self.values {
            if alternative.alias == alias {
                return alternative.value.clone();
            }
        }
        CommandParameterValue::None
    }
}

//TODO: add support for value with type_identifier
/// Argument type specification
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub enum ArgumentType {
    #[serde(rename = "string", alias = "str", alias = "text")]
    String,
    #[serde(rename = "int", alias = "integer")]
    Integer,
    #[serde(rename = "int_opt")]
    IntegerOption,
    #[serde(rename = "float", alias = "number")]
    Float,
    #[serde(rename = "float_opt")]
    FloatOption,
    #[serde(rename = "bool", alias = "boolean")]
    Boolean,
    #[serde(rename = "bool_opt")]
    BooleanOption,
    Enum(EnumArgument),
    GlobalEnum(String),
    #[serde(rename = "any")]
    #[default]
    Any,
    #[serde(rename = "none")]
    None,
    /// A node of a recipe folder: a bare name the plan turns into a link to `./<name>.<ext>`, or
    /// any link (`specs/reference/RECIPE_TREES.md`).
    #[serde(rename = "node")]
    Node(NodeArgument),
}

/// What kind of node a [`ArgumentType::Node`] argument names. Only nodes directly in the
/// recipe folder exist today; sub-folders and asset folders may follow.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// A file directly in the working folder: `./<name>.<ext>`.
    #[default]
    Local,
}

/// How a node name becomes a link: the node's value, its key, or its recipe.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeLinkForm {
    /// `-R/./<name>.<ext>`: the command receives the node's value.
    #[default]
    Resource,
    /// `-R-key/./<name>.<ext>`: the command receives the node's key.
    Key,
    /// `-R-recipe/./<name>.<ext>`: the command receives the node's recipe (`Value::Recipe`), or
    /// the none value when the node has no recipe.
    Recipe,
}

/// The declaration of a Node argument: its kind, the extension of the files it names and the
/// form of the link a name becomes.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct NodeArgument {
    #[serde(default)]
    pub kind: NodeKind,
    /// The extension without the dot, e.g. `glb`.
    pub extension: String,
    #[serde(default)]
    pub form: NodeLinkForm,
}

impl NodeArgument {
    /// A local node argument with the resource link form.
    pub fn new(extension: &str) -> Self {
        NodeArgument {
            kind: NodeKind::Local,
            extension: extension.to_owned(),
            form: NodeLinkForm::Resource,
        }
    }

    /// Sets the link form.
    pub fn with_form(mut self, form: NodeLinkForm) -> Self {
        self.form = form;
        self
    }

    /// The filename a node name stands for: `<name>.<ext>`, or `name` itself when it is a
    /// `.node` filename (`1.node`), which every Node argument accepts (design
    /// `strict-tree-editing`, AC-12).
    pub fn filename(&self, name: &str) -> String {
        if Self::is_node_file(name) {
            name.to_owned()
        } else {
            format!("{}.{}", name, self.extension)
        }
    }

    /// The name a Node argument uses for `filename`: the stem for `<stem>.<ext>`, the whole
    /// filename for a `.node` file, `None` for a file of another extension.
    pub fn name_for(&self, filename: &str) -> Option<String> {
        if Self::is_node_file(filename) {
            return Some(filename.to_owned());
        }
        filename
            .strip_suffix(&format!(".{}", self.extension))
            .filter(|stem| !stem.is_empty())
            .map(str::to_owned)
    }

    /// Whether `name` is a filename with the universal extension `node`.
    fn is_node_file(name: &str) -> bool {
        name.strip_suffix(&format!(".{}", crate::metadata::NODE_EXTENSION))
            .is_some_and(|stem| !stem.is_empty())
    }

    /// The link `name` becomes: `-R/./<name>.<ext>`, `-R-key/./<name>.<ext>` or
    /// `-R-recipe/./<name>.<ext>`.
    ///
    /// Refuses a name that is not a single resource name (a `/`, an empty name, …).
    pub fn link(&self, name: &str) -> Result<crate::query::Query, Error> {
        let filename = self.filename(name);
        if name.is_empty() || !crate::escape::is_resource_name(&filename) {
            return Err(Error::invalid_token(name, "a node name"));
        }
        let text = match self.form {
            NodeLinkForm::Resource => format!("-R/./{filename}"),
            NodeLinkForm::Key => format!("-R-key/./{filename}"),
            NodeLinkForm::Recipe => format!("-R-recipe/./{filename}"),
        };
        crate::parse::parse_query(&text)
    }

    /// The node name, when `query` is exactly the link [`Self::link`] builds for some name.
    pub fn name_of(&self, query: &crate::query::Query) -> Option<String> {
        let text = query.encode();
        let prefix = match self.form {
            NodeLinkForm::Resource => "-R/./",
            NodeLinkForm::Key => "-R-key/./",
            NodeLinkForm::Recipe => "-R-recipe/./",
        };
        let filename = text.strip_prefix(prefix)?;
        let name = self.name_for(filename)?;
        match self.link(&name) {
            Ok(link) if link.encode() == text => Some(name),
            Ok(_) | Err(_) => None,
        }
    }
}

impl ArgumentType {
    pub fn is_option(&self) -> bool {
        match self {
            ArgumentType::IntegerOption => true,
            ArgumentType::FloatOption => true,
            ArgumentType::BooleanOption => true,
            ArgumentType::String
            | ArgumentType::Integer
            | ArgumentType::Float
            | ArgumentType::Boolean
            | ArgumentType::Enum(_)
            | ArgumentType::GlobalEnum(_)
            | ArgumentType::Any
            | ArgumentType::None
            | ArgumentType::Node(_) => false,
        }
    }
    /// Whether this type may be one component of a tuple element of a `multiple` argument
    /// ([`VariadicShape::Tuples`]): a plain scalar, or `Any`, which reads a number or a string.
    pub fn is_tuple_component(&self) -> bool {
        match self {
            ArgumentType::String
            | ArgumentType::Integer
            | ArgumentType::Float
            | ArgumentType::Boolean
            | ArgumentType::Any => true,
            ArgumentType::IntegerOption
            | ArgumentType::FloatOption
            | ArgumentType::BooleanOption
            | ArgumentType::Enum(_)
            | ArgumentType::GlobalEnum(_)
            | ArgumentType::None
            | ArgumentType::Node(_) => false,
        }
    }
    /// The node declaration, when this is a Node argument.
    pub fn node(&self) -> Option<&NodeArgument> {
        match self {
            ArgumentType::Node(n) => Some(n),
            ArgumentType::String
            | ArgumentType::Integer
            | ArgumentType::IntegerOption
            | ArgumentType::Float
            | ArgumentType::FloatOption
            | ArgumentType::Boolean
            | ArgumentType::BooleanOption
            | ArgumentType::Enum(_)
            | ArgumentType::GlobalEnum(_)
            | ArgumentType::Any
            | ArgumentType::None => None,
        }
    }
    pub fn resolve_global_enums(&self, cmr: &CommandMetadataRegistry) -> Result<Self, Error> {
        match self {
            ArgumentType::GlobalEnum(name) => {
                if let Some(global_enum) = cmr.get_global_enum(name) {
                    Ok(ArgumentType::Enum(global_enum.clone()))
                } else {
                    Err(Error::general_error(format!(
                        "Global enum {name} not defined"
                    )))
                }
            }
            _ => Ok(self.clone()),
        }
    }
    pub fn is_any(&self) -> bool {
        match self {
            ArgumentType::Any => true,
            _ => false,
        }
    }
    pub fn is_none(&self) -> bool {
        match self {
            ArgumentType::None => true,
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum ArgumentGUIInfo {
    /// Text field for entering a short text, e.g. a name or a title.
    /// Argument is a width hint specified in characters.
    /// UI may interpret the hints differently, e.g. as width_pixels = 10*width.
    TextField(usize),
    /// A text field for entering a code snippet, e.g. a script or a query.
    /// First parameter is width hint in characters, second parameter is a language identifier (e.g. "sql", "python", "liquers-query").
    /// UI may interpret the hints differently, e.g. as width_pixels = 10*width.
    CodeField(usize, String),
    /// Text area for entering of a larger text with a width and height hints.
    /// Width and hight should be specified in characters.
    /// UI may interpret the hints differently, e.g. as width_pixels = 10*width.
    TextArea(usize, usize),
    /// Text area for entering of a larger text with a width and height hints and a language identifier.
    /// Width and hight should be specified in characters.
    /// Second parameter is a language identifier (e.g. "sql", "python", "liquers-query").
    /// UI may interpret the hints differently, e.g. as width_pixels
    CodeArea(usize, usize, String),
    IntegerField,
    /// Integer range with min and max values, unspecified how it should be rendered.
    ///
    /// The range of this and the two slider hints is read by editors only: the planner never
    /// checks it, and a value outside it reaches the command, which decides what it means. By
    /// default an editor shows and accepts any value; with `strict` it clamps what the user
    /// enters (an existing value is still shown as it is).
    IntegerRange {
        min: i64,
        max: i64,
        /// The editor clamps what the user enters to the range.
        #[serde(default, skip_serializing_if = "is_false")]
        strict: bool,
    },
    /// Integer range with min and max values, should be rendered as a slider
    /// (an editor hint; see [`ArgumentGUIInfo::IntegerRange`]).
    IntegerSlider {
        min: i64,
        max: i64,
        step: i64,
        /// The editor clamps what the user enters to the range.
        #[serde(default, skip_serializing_if = "is_false")]
        strict: bool,
    },
    /// Float entry field
    FloatField,
    /// Float range with min and max values, should be rendered as a slider
    /// (an editor hint; see [`ArgumentGUIInfo::IntegerRange`]).
    FloatSlider {
        min: f64,
        max: f64,
        step: f64,
        /// The editor clamps what the user enters to the range.
        #[serde(default, skip_serializing_if = "is_false")]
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
    /// Select a node of the recipe folder (an [`ArgumentType::Node`] argument): the folder's
    /// files with the argument's extension, shown by name and title.
    NodeSelector,
    /// Color picker for a color value
    /// Should edit the color in form of a color name or hex code RGB or RGBA.
    /// The hex code does NOT start with `#`, but is just a string of 6 or 8 hexadecimal digits.
    ColorString,
    /// Combined text field with date picker
    /// Date picker creates YYYYMMDD formatted date string, but other text can be entered as well
    /// Alternatively, date can be in format YYYY-MM-DD, which in the query will appear as YYYY~MM~DD,
    /// so commands need to be able to interpret both.
    /// The size parameter should be at least 8 to accommodate the date string
    /// UI may interpret the size differently, e.g. as width_pixels = 10*size.
    /// Zero size may be interpreted as no text field, only date picker.
    DateField(usize),
    /// Parameter should not appear in the GUI
    Hide,
    /// No GUI information
    None,
}

/// GUI hint used when an argument declaration omits `gui_info`.
pub const DEFAULT_GUI: ArgumentGUIInfo = ArgumentGUIInfo::TextField(40);

fn default_gui() -> ArgumentGUIInfo {
    DEFAULT_GUI.clone()
}

impl ArgumentGUIInfo {
    /// Whether this is a range hint with `strict` set: an editor clamps what the user enters.
    pub fn is_strict(&self) -> bool {
        match self {
            ArgumentGUIInfo::IntegerRange { strict, .. }
            | ArgumentGUIInfo::IntegerSlider { strict, .. }
            | ArgumentGUIInfo::FloatSlider { strict, .. } => *strict,
            ArgumentGUIInfo::TextField(_)
            | ArgumentGUIInfo::CodeField(_, _)
            | ArgumentGUIInfo::TextArea(_, _)
            | ArgumentGUIInfo::CodeArea(_, _, _)
            | ArgumentGUIInfo::IntegerField
            | ArgumentGUIInfo::FloatField
            | ArgumentGUIInfo::Checkbox
            | ArgumentGUIInfo::RadioBoolean { .. }
            | ArgumentGUIInfo::HorizontalRadioEnum
            | ArgumentGUIInfo::VerticalRadioEnum
            | ArgumentGUIInfo::EnumSelector
            | ArgumentGUIInfo::NodeSelector
            | ArgumentGUIInfo::ColorString
            | ArgumentGUIInfo::DateField(_)
            | ArgumentGUIInfo::Hide
            | ArgumentGUIInfo::None => false,
        }
    }

    /// Whether this is a range hint whose minimum exceeds its maximum.
    fn has_inverted_range(&self) -> bool {
        match self {
            ArgumentGUIInfo::IntegerRange { min, max, .. }
            | ArgumentGUIInfo::IntegerSlider { min, max, .. } => min > max,
            ArgumentGUIInfo::FloatSlider { min, max, .. } => min > max,
            ArgumentGUIInfo::TextField(_)
            | ArgumentGUIInfo::CodeField(_, _)
            | ArgumentGUIInfo::TextArea(_, _)
            | ArgumentGUIInfo::CodeArea(_, _, _)
            | ArgumentGUIInfo::IntegerField
            | ArgumentGUIInfo::FloatField
            | ArgumentGUIInfo::Checkbox
            | ArgumentGUIInfo::RadioBoolean { .. }
            | ArgumentGUIInfo::HorizontalRadioEnum
            | ArgumentGUIInfo::VerticalRadioEnum
            | ArgumentGUIInfo::EnumSelector
            | ArgumentGUIInfo::NodeSelector
            | ArgumentGUIInfo::ColorString
            | ArgumentGUIInfo::DateField(_)
            | ArgumentGUIInfo::Hide
            | ArgumentGUIInfo::None => false,
        }
    }
}

impl Default for ArgumentGUIInfo {
    fn default() -> Self {
        default_gui()
    }
}

/// CommandParameterValue represents a value of a command parameter.
/// This is used to represent a default value of an argument
/// defined in the CommandMetadata.
/// In Plan building phase, the CommandParameterValue is used to fill the default values
/// where needed when creating the ResolvedParameterValues for an Action.
/// CommandParameterValue can be a JSON Value, a Query, a Pipeline or None.
#[derive(Serialize, Debug, Clone, PartialEq, Default)]
pub enum CommandParameterValue {
    Value(Value),
    Query(Query),
    /// A pipeline default, written `{pipeline: …}`: tagged, because a bare list reads as a value.
    /// Planned as `ParameterValue::DefaultPipeline`, or as a link when it has a query form.
    #[serde(rename = "pipeline")]
    Pipeline(crate::pipeline::Pipeline),
    #[default]
    None,
}

/// Accepts both the tagged form the exporter writes and the bare form an author writes.
///
/// `Serialize` is left derived and untouched, so `specs/command_registry.yaml` does not move.
/// Deserialization additionally accepts a bare scalar or array as shorthand for
/// [`CommandParameterValue::Value`], which is what a hand-written declaration or a JavaScript
/// object literal produces.
///
/// | Written | Reads as |
/// |---|---|
/// | `!Value 2` / `{"Value": 2}` | `Value(2)` |
/// | `!Query "a/b"` / `{"Query": …}` | `Query(…)` |
/// | `!pipeline […]` / `{"pipeline": …}` | `Pipeline(…)` (also tagged `Pipeline`) |
/// | `None` (the bare string) | `None` — the absent-default marker the exporter writes |
/// | `2`, `"hello"`, `true`, `[…]` | `Value(…)` |
/// | `null` | `Value(Null)`, preserving what the JavaScript parser did with a null default |
///
/// The one trap, inherited from the exported form rather than introduced here: a default whose
/// literal value is the **string** `"None"` must be written `!Value 'None'`.
impl<'de> Deserialize<'de> for CommandParameterValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(CommandParameterValueVisitor)
    }
}

struct CommandParameterValueVisitor;

impl<'de> serde::de::Visitor<'de> for CommandParameterValueVisitor {
    type Value = CommandParameterValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str(
            "a default value: a scalar, an array, the string \"None\", or a tagged \
             `Value`/`Query`/`pipeline`",
        )
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(CommandParameterValue::Value(Value::Bool(v)))
    }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(CommandParameterValue::Value(Value::from(v)))
    }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(CommandParameterValue::Value(Value::from(v)))
    }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(CommandParameterValue::Value(Value::from(v)))
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        if v == "None" {
            Ok(CommandParameterValue::None)
        } else {
            Ok(CommandParameterValue::Value(Value::from(v)))
        }
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(CommandParameterValue::Value(Value::Null))
    }
    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(CommandParameterValue::Value(Value::Null))
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(CommandParameterValueVisitor)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<Value>()? {
            items.push(item);
        }
        Ok(CommandParameterValue::Value(Value::Array(items)))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let key: Option<String> = map.next_key()?;
        let key = match key {
            Some(key) => key,
            // An empty map is not a legal default; today's JavaScript parser refuses objects too.
            None => {
                return Err(serde::de::Error::custom(
                    "an empty object is not a default value",
                ))
            }
        };
        let parsed = match key.as_str() {
            "Value" => CommandParameterValue::Value(map.next_value::<Value>()?),
            "Query" => CommandParameterValue::Query(map.next_value::<Query>()?),
            "pipeline" | "Pipeline" => {
                CommandParameterValue::Pipeline(map.next_value::<crate::pipeline::Pipeline>()?)
            }
            other => {
                return Err(serde::de::Error::custom(format!(
                    "a default value must be a scalar, an array, or a tagged \
                     `Value`/`Query`/`pipeline`, found an object keyed {other:?}"
                )))
            }
        };
        // The tagged form carries exactly one entry; drain the rest so a malformed document is
        // refused rather than silently truncated.
        if map.next_key::<String>()?.is_some() {
            return Err(serde::de::Error::custom(
                "a tagged default value must have exactly one key",
            ));
        }
        Ok(parsed)
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        use serde::de::VariantAccess;
        let (tag, variant): (String, _) = data.variant()?;
        match tag.as_str() {
            "Value" => Ok(CommandParameterValue::Value(variant.newtype_variant()?)),
            "Query" => Ok(CommandParameterValue::Query(variant.newtype_variant()?)),
            "pipeline" | "Pipeline" => {
                Ok(CommandParameterValue::Pipeline(variant.newtype_variant()?))
            }
            "None" => {
                variant.unit_variant()?;
                Ok(CommandParameterValue::None)
            }
            other => Err(serde::de::Error::custom(format!(
                "unknown default value tag {other:?}"
            ))),
        }
    }
}

impl CommandParameterValue {
    fn new() -> Self {
        CommandParameterValue::None
    }
    fn null() -> Self {
        CommandParameterValue::Value(Value::Null)
    }
    fn is_null(&self) -> bool {
        match self {
            CommandParameterValue::Value(value) => value.is_null(),
            _ => false,
        }
    }
    fn from_value(value: Value) -> Self {
        CommandParameterValue::Value(value)
    }
    fn from_query(query: Query) -> Self {
        CommandParameterValue::Query(query)
    }
    fn from_string(value: &str) -> Self {
        CommandParameterValue::Value(Value::String(value.to_string()))
    }
    fn from_integer(value: i64) -> Self {
        CommandParameterValue::Value(Value::Number(serde_json::Number::from(value)))
    }
}

/// ParameterPreset defines and describes a preset for a command parameter.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ParameterPreset {
    name: String,
    value: CommandParameterValue,
    description: String,
}

impl ParameterPreset {
    /// A preset named `name` that sets the argument to `value`.
    pub fn new(name: &str, value: CommandParameterValue, description: &str) -> Self {
        ParameterPreset {
            name: name.to_owned(),
            value,
            description: description.to_owned(),
        }
    }
    /// The preset's name, shown in a presets menu.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// The value the preset sets: a literal or a query (a link).
    pub fn value(&self) -> &CommandParameterValue {
        &self.value
    }
    /// What the preset is for, shown on hover.
    pub fn description(&self) -> &str {
        &self.description
    }
}

fn is_false(b: &bool) -> bool {
    *b == false
}

fn is_true(b: &bool) -> bool {
    *b == true
}
fn false_default() -> bool {
    false
}
fn version_zero() -> Version {
    Version::new(0)
}
fn version_is_zero(value: &Version) -> bool {
    value.is_unknown()
}
fn gui_info_is_none(gui_info: &ArgumentGUIInfo) -> bool {
    match gui_info {
        ArgumentGUIInfo::None => true,
        _ => false,
    }
}

/// How the dash-separated parameters of a `multiple` argument form its value.
///
/// The query and the plan stay flat: a shape only says how consecutive parameters are read.
/// `argument_type` keeps its meaning — the type of one element of a [`VariadicShape::List`], or
/// of one value of a [`VariadicShape::Map`].
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum VariadicShape {
    /// One element per parameter, each of the argument's type.
    #[default]
    List,
    /// Consecutive parameters form one element; the component types, 2 to 4 of them, each a
    /// scalar type.
    Tuples(Vec<ArgumentType>),
    /// Key and value pairs with unique string keys; a value is of the argument's type.
    Map,
    /// A JSON value whose form the parameters decide: none is `null`, one is a number or a
    /// string, a leading empty string starts a list, anything else is key and value pairs.
    Json,
}

impl VariadicShape {
    /// The smallest and largest number of components of a tuple element.
    pub const MIN_TUPLE_ARITY: usize = 2;
    pub const MAX_TUPLE_ARITY: usize = 4;

    pub fn is_list(&self) -> bool {
        match self {
            VariadicShape::List => true,
            VariadicShape::Tuples(_) | VariadicShape::Map | VariadicShape::Json => false,
        }
    }

    /// Number of parameters that form one element: the component count of a tuple, 2 for a
    /// dictionary (key and value), 1 otherwise.
    pub fn arity(&self) -> usize {
        match self {
            VariadicShape::Tuples(components) => components.len().max(1),
            VariadicShape::Map => 2,
            VariadicShape::List | VariadicShape::Json => 1,
        }
    }

    /// A short name for messages and displays: `list`, `tuples`, `map`, `json`.
    pub fn name(&self) -> &'static str {
        match self {
            VariadicShape::List => "list",
            VariadicShape::Tuples(_) => "tuples",
            VariadicShape::Map => "map",
            VariadicShape::Json => "json",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ArgumentInfo {
    /// Name of the argument, used to identify it in the command metadata.
    pub name: String,

    /// Human readable label of the argument, used e.g. in the UI to display the argument.
    /// Defaults to empty on deserialization; a declaration fills it from the name.
    #[serde(default)]
    pub label: String,

    /// Prose explaining the argument, e.g. for a tooltip or help text; the argument-level
    /// counterpart of [CommandMetadata::doc]. Empty when not given, and then not serialized.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,

    /// Default value of the argument - or None.
    #[serde(skip_serializing_if = "CommandParameterValue::is_null")]
    #[serde(default)]
    pub default: CommandParameterValue,

    /// Type of the argument.
    /// `type` is accepted as an alias so a hand-written declaration may use the shorter spelling.
    #[serde(skip_serializing_if = "ArgumentType::is_any")]
    #[serde(default, alias = "type")]
    pub argument_type: ArgumentType,

    /// Used for variadic commands. If true, then this argument parses remaining command parameters
    #[serde(skip_serializing_if = "is_false")]
    #[serde(default = "false_default")]
    pub multiple: bool,

    /// How the parameters of a `multiple` argument form its value: a list (the default), tuples,
    /// a dictionary or a JSON value. Only valid with `multiple`; omitted when it is a list.
    #[serde(skip_serializing_if = "VariadicShape::is_list")]
    #[serde(default)]
    pub shape: VariadicShape,

    /// Names of the components of a tuple element ([`VariadicShape::Tuples`]), e.g. for column
    /// headers in a UI. Empty when not given; otherwise one name per component.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(default)]
    pub columns: Vec<String>,

    /// If true, then this argument is injected by the plan interpreter.
    /// Injected parameters have to be accessible via action context. Typically these are global objects stored in the environment.
    #[serde(skip_serializing_if = "is_false")]
    #[serde(default = "false_default")]
    pub injected: bool,

    /// Preferred GUI entry widget, used to edit the argument in the UI.
    /// UI may ignore it and use a simple string input field.
    #[serde(skip_serializing_if = "gui_info_is_none")]
    #[serde(default = "default_gui")]
    pub gui_info: ArgumentGUIInfo,

    /// Free dictionary of hints for the argument.
    /// This may be used e.g. to provide additional hints for the UI.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    #[serde(default)]
    pub hints: serde_json::Map<String, serde_json::Value>,

    /// Parameters presets for the argument.
    /// These can be used for quick setting of most frequent parameter values in UI.
    /// They can also serve as a documentation for the argument.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(default)]
    pub presets: Vec<ParameterPreset>,
}

impl ArgumentInfo {
    /// Adds a preset (builder style).
    pub fn with_preset(mut self, preset: ParameterPreset) -> Self {
        self.presets.push(preset);
        self
    }
    pub fn any_argument(name: &str) -> Self {
        ArgumentInfo {
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            description: String::new(),
            default: CommandParameterValue::None,
            argument_type: ArgumentType::Any,
            multiple: false,
            shape: VariadicShape::List,
            columns: Vec::new(),
            injected: false,
            gui_info: DEFAULT_GUI.clone(),
            hints: serde_json::Map::new(),
            presets: Vec::new(),
        }
    }
    fn check(&self, realm: &str, namespace: &str, name: &str) -> IssueReport {
        let mut report = IssueReport::default();
        if self.name.is_empty() {
            report.extend([Issue::command_registry(
                IssueSeverity::Error,
                realm,
                namespace,
                name,
                "Argument name is empty",
            )]);
        }
        if self.multiple && self.injected {
            report.extend([Issue::command_registry(
                IssueSeverity::Error,
                realm,
                namespace,
                name,
                format!(
                    "Argument '{}' cannot be both multiple and injected",
                    self.name
                ),
            )]);
        }
        if self.gui_info.has_inverted_range() {
            report.extend([Issue::command_registry(
                IssueSeverity::Warning,
                realm,
                namespace,
                name,
                format!(
                    "Argument '{}' has a GUI range whose minimum exceeds its maximum",
                    self.name
                ),
            )]);
        }
        let mut shape_error = |message: String| {
            report.extend([Issue::command_registry(
                IssueSeverity::Error,
                realm,
                namespace,
                name,
                message,
            )]);
        };
        if !self.shape.is_list() && !self.multiple {
            shape_error(format!(
                "Argument '{}' has the shape '{}', which requires a multiple argument",
                self.name,
                self.shape.name()
            ));
        }
        match &self.shape {
            VariadicShape::Tuples(components) => {
                if components.len() < VariadicShape::MIN_TUPLE_ARITY
                    || components.len() > VariadicShape::MAX_TUPLE_ARITY
                {
                    shape_error(format!(
                        "Argument '{}': a tuple element has {} to {} components, {} declared",
                        self.name,
                        VariadicShape::MIN_TUPLE_ARITY,
                        VariadicShape::MAX_TUPLE_ARITY,
                        components.len()
                    ));
                }
                for component in components {
                    if !component.is_tuple_component() {
                        shape_error(format!(
                            "Argument '{}': {:?} cannot be a component of a tuple element",
                            self.name, component
                        ));
                    }
                }
                if !self.columns.is_empty() && self.columns.len() != components.len() {
                    shape_error(format!(
                        "Argument '{}' names {} columns for elements of {} components",
                        self.name,
                        self.columns.len(),
                        components.len()
                    ));
                }
            }
            VariadicShape::List | VariadicShape::Map | VariadicShape::Json => {
                if !self.columns.is_empty() {
                    shape_error(format!(
                        "Argument '{}' names columns, which only a tuple shape has",
                        self.name
                    ));
                }
            }
        }
        report
    }

    /// Sets the shape of a `multiple` argument (builder style).
    pub fn with_shape(mut self, shape: VariadicShape) -> Self {
        self.shape = shape;
        self
    }

    /// Names the components of a tuple element (builder style).
    pub fn with_columns(mut self, columns: &[&str]) -> Self {
        self.columns = columns.iter().map(|c| c.to_string()).collect();
        self
    }

    pub fn resolve_global_enums(&self, cmr: &CommandMetadataRegistry) -> Result<Self, Error> {
        let mut arginfo = self.clone();
        arginfo.argument_type = self.argument_type.resolve_global_enums(cmr)?;
        Ok(arginfo)
    }

    pub fn argument(name: &str) -> Self {
        ArgumentInfo {
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            description: String::new(),
            default: CommandParameterValue::None,
            argument_type: ArgumentType::Any,
            multiple: false,
            shape: VariadicShape::List,
            columns: Vec::new(),
            injected: false,
            gui_info: DEFAULT_GUI.clone(),
            hints: serde_json::Map::new(),
            presets: Vec::new(),
        }
    }
    pub fn string_argument(name: &str) -> Self {
        ArgumentInfo {
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            description: String::new(),
            default: CommandParameterValue::None,
            argument_type: ArgumentType::String,
            multiple: false,
            shape: VariadicShape::List,
            columns: Vec::new(),
            injected: false,
            gui_info: DEFAULT_GUI.clone(),
            hints: serde_json::Map::new(),
            presets: Vec::new(),
        }
    }
    pub fn integer_argument(name: &str, option: bool) -> Self {
        ArgumentInfo {
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            description: String::new(),
            default: if option {
                CommandParameterValue::null()
            } else {
                CommandParameterValue::None
            },
            argument_type: if option {
                ArgumentType::IntegerOption
            } else {
                ArgumentType::Integer
            },
            multiple: false,
            shape: VariadicShape::List,
            columns: Vec::new(),
            injected: false,
            gui_info: ArgumentGUIInfo::IntegerField,
            hints: serde_json::Map::new(),
            presets: Vec::new(),
        }
    }
    pub fn float_argument(name: &str, option: bool) -> Self {
        ArgumentInfo {
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            description: String::new(),
            default: if option {
                CommandParameterValue::null()
            } else {
                CommandParameterValue::None
            },
            argument_type: if option {
                ArgumentType::FloatOption
            } else {
                ArgumentType::Float
            },
            multiple: false,
            shape: VariadicShape::List,
            columns: Vec::new(),
            injected: false,
            gui_info: ArgumentGUIInfo::FloatField,
            hints: serde_json::Map::new(),
            presets: Vec::new(),
        }
    }
    pub fn boolean_argument(name: &str) -> Self {
        ArgumentInfo {
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            description: String::new(),
            default: CommandParameterValue::None,
            argument_type: ArgumentType::Boolean,
            multiple: false,
            shape: VariadicShape::List,
            columns: Vec::new(),
            injected: false,
            gui_info: ArgumentGUIInfo::Checkbox,
            hints: serde_json::Map::new(),
            presets: Vec::new(),
        }
    }
    pub fn with_default_none(mut self) -> Self {
        self.default = CommandParameterValue::null();
        self
    }
    pub fn with_type(mut self, argtype: ArgumentType) -> Self {
        self.argument_type = argtype;
        self
    }
    pub fn with_default<T: Into<Value>>(mut self, value: T) -> Self {
        self.default = CommandParameterValue::from_value(value.into());
        self
    }
    /// Sets a default link: when the argument is not written, `query` is evaluated and its value
    /// passed, and the result depends on it. A relative query (`-R-key/.`, the cwd) is resolved
    /// against the action's cwd; see `specs/guides/COMMAND_REGISTRATION_GUIDE.md`.
    pub fn with_default_link(mut self, query: Query) -> Self {
        self.default = CommandParameterValue::Query(query);
        self
    }
    /// Sets a pipeline default (`{pipeline: …}`). It is planned as a link when it has a query
    /// form, and as a nested plan otherwise. A default is not a definition, so a placeholder or
    /// the input state is refused.
    pub fn with_default_pipeline(mut self, pipeline: crate::pipeline::Pipeline) -> Result<Self, Error> {
        if let Some(name) = pipeline.placeholders().into_iter().next() {
            return Err(Error::invalid_pipeline(format!(
                "the default of argument '{}' cannot hold the placeholder '{name}'",
                self.name
            )));
        }
        if pipeline.uses_input_state() {
            return Err(Error::invalid_pipeline(format!(
                "the default of argument '{}' cannot read the input state",
                self.name
            )));
        }
        self.default = CommandParameterValue::Pipeline(pipeline);
        Ok(self)
    }
    pub fn true_by_default(mut self) -> Self {
        self = self.with_type(ArgumentType::Boolean);
        self.default = CommandParameterValue::from_value(Value::Bool(true));
        self
    }
    pub fn false_by_default(mut self) -> Self {
        self = self.with_type(ArgumentType::Boolean);
        self.default = CommandParameterValue::from_value(Value::Bool(false));
        self
    }

    pub fn with_label(mut self, label: &str) -> Self {
        self.label = label.to_string();
        self
    }
    pub fn with_description(mut self, description: &str) -> Self {
        self.description = description.to_string();
        self
    }
    pub fn set_injected(mut self) -> Self {
        self.injected = true;
        self.gui_info = ArgumentGUIInfo::None;
        self
    }
    pub fn set_multiple(mut self) -> Self {
        self.multiple = true;
        self
    }
}

const DEFAULT_REALM: &str = "main";
const DEFAULT_NAMESPACE: &str = "root";

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct CommandKey {
    pub realm: String,
    pub namespace: String,
    pub name: String,
    // TODO: specialization by type and type group
    // TODO: other possibilities? (e.g. version)
}

impl CommandKey {
    pub fn new(realm: &str, namespace: &str, name: &str) -> Self {
        let realm = if realm == DEFAULT_REALM { "" } else { realm };
        let namespace = if namespace == DEFAULT_NAMESPACE {
            ""
        } else {
            namespace
        };
        CommandKey {
            realm: realm.to_owned(),
            namespace: namespace.to_owned(),
            name: name.to_owned(),
        }
    }
    pub fn new_name(name: &str) -> Self {
        CommandKey {
            realm: "".to_owned(),
            namespace: "".to_owned(),
            name: name.to_owned(),
        }
    }
}
/*
impl From<&CommandKey> for CommandKey {
    fn from(key: &CommandKey) -> Self {
        key.clone()
    }
}
*/

impl Display for CommandKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}-{}", self.realm, self.namespace, self.name)
    }
}

impl From<&CommandMetadata> for CommandKey {
    fn from(command: &CommandMetadata) -> Self {
        CommandKey::new(&command.realm, &command.namespace, command.name.as_str())
    }
}

impl From<&CommandKey> for String {
    fn from(key: &CommandKey) -> Self {
        //TODO: not sure yet what this should be
        format!("{}-{}-{}", key.realm, key.namespace, key.name)
    }
}

impl From<&CommandKey> for CommandMetadata {
    fn from(key: &CommandKey) -> Self {
        let mut cm = CommandMetadata::new(key.name.as_str());
        cm.with_realm(key.realm.as_str())
            .with_namespace(key.namespace.as_str());
        cm
    }
}

impl From<&str> for CommandKey {
    fn from(name: &str) -> Self {
        CommandKey {
            realm: "".to_string(),
            namespace: "".to_string(),
            name: name.to_string(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub enum CommandDefinition {
    #[default]
    Registered,
    Alias {
        command: CommandKey,
        head_parameters: Vec<CommandParameterValue>,
    },
    /// A pipeline command: a call runs `pipeline` on its input, with the command's arguments
    /// bound to the pipeline's placeholders (`specs/reference/PIPELINES.md`).
    Pipeline {
        pipeline: crate::pipeline::Pipeline,
    },
}

/// CommandPreset is a structure that holds a preset for a command with parameters (action) for user convinience.
/// Preset is in form of aa string representation of an action request in a query.
/// It need to start with a command name, followed by parameters (separated by dash).
/// Realm and namespace are not specified in the preset, so it is assumed that the correct realm and namespace is implied
/// by the preceding query. Preset  Command name may be validated against the CommandMetadata name.
/// Preset is meant to be used e.g. in a UI to provide a quick way to execute a command with predefined parameters.
/// For that purpose it defines label and description.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CommandPreset {
    pub action: ActionRequest,
    /// Optional namespace hint for the preset action.
    /// Empty string means namespace is not specified.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub ns: String,
    pub label: String,
    pub description: String,
}

impl CommandPreset {
    pub fn new<Q: TryToQuery>(
        preset_action: Q,
        label: &str,
        description: &str,
    ) -> Result<Self, Error> {
        let action: ActionRequest =
            preset_action
                .clone()
                .try_to_query()?
                .action()
                .ok_or(Error::general_error(format!(
                    "Action expected as preset, got: {}",
                    preset_action
                )))?;
        Ok(CommandPreset {
            action,
            ns: String::new(),
            label: label.to_string(),
            description: description.to_string(),
        })
    }

    pub fn with_namespace(mut self, ns: &str) -> Self {
        self.ns = ns.to_string();
        self
    }
}
/// Whether a command or plan needs an evaluation payload to run.
///
/// A payload carries per-evaluation, non-serializable resources (UI handles, connections)
/// that cannot be expressed in a query. Because a payload is not part of the dependency key,
/// a plan that requires one is evaluated ad hoc: never cached, never shared, and never
/// registered as a dependency of anything else. Requiring a payload therefore implies
/// volatility.
///
/// An `Optional` state — runs without a payload but receives one when available — is
/// deliberately **not** implemented; see `specs/issues/` — the index is `specs/index.csv`. Adding it would re-open the
/// otherwise unreachable "not volatile, but uses payload" state and is intentionally a
/// breaking change for exhaustive matches, so that every match site must decide how to
/// treat it.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PayloadRequirement {
    /// The command does not use a payload. Cacheable and shareable as usual.
    #[default]
    None,
    /// The command refuses to run without a payload. Implies volatility.
    Required,
}

impl PayloadRequirement {
    /// Combines two requirements, as when aggregating the steps of a plan.
    /// [`Self::Required`] dominates.
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (PayloadRequirement::Required, _) => PayloadRequirement::Required,
            (_, PayloadRequirement::Required) => PayloadRequirement::Required,
            (PayloadRequirement::None, PayloadRequirement::None) => PayloadRequirement::None,
        }
    }

    /// Returns true when a payload must be present for evaluation to proceed.
    pub fn is_required(self) -> bool {
        match self {
            PayloadRequirement::Required => true,
            PayloadRequirement::None => false,
        }
    }

    /// Returns true when no payload is needed.
    ///
    /// Used as a `skip_serializing_if` predicate so that metadata of commands that do not
    /// use a payload serializes exactly as it did before this field existed.
    pub fn is_none(&self) -> bool {
        match self {
            PayloadRequirement::None => true,
            PayloadRequirement::Required => false,
        }
    }
}

impl std::fmt::Display for PayloadRequirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PayloadRequirement::None => write!(f, "none"),
            PayloadRequirement::Required => write!(f, "required"),
        }
    }
}

// TODO: support input type
// TODO: support output type
/// CommandMetadata describes a command.
/// It contains documentation and information about the command arguments,
/// which is used to fill default values and type-check/validate the arguments
/// during the [crate::plan::Plan] building phase.
/// It does not specify how to execute the command though, this is the role of a CommandExecutor.
///
/// # Example
/// ```
/// use liquers_core::command_metadata::*;
///
/// let mut command = CommandMetadata::new("test");
/// command.with_doc("This is a test command")
///    .with_argument(ArgumentInfo::string_argument("arg1"));
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CommandMetadata {
    /// Realm of the command, used to group commands in different domains.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub realm: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]

    /// Namespace of the command, used to group commands in different namespaces.
    pub namespace: String,

    /// Name of the command, used to identify it.
    /// It must be unique within its namespace.
    pub name: String,

    /// Label of the command, provides a simple description of what the command does.
    /// It may appear in command UI.
    /// Defaults to empty on deserialization; a declaration fills it from the name.
    #[serde(default)]
    pub label: String,

    /// Module where the command is implemented.
    /// It is platform dependent. This is for informational purposes only.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    //TODO: improve module - rust, python or jvm module ?
    pub module: String,

    /// Documentation string for the command.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub doc: String,

    /// Free dictionary of hints for the command, e.g. for a UI (`icon`, `toolbar`); the
    /// command-level counterpart of [ArgumentInfo::hints]. Not serialized when empty.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub hints: serde_json::Map<String, serde_json::Value>,

    /// Presets for the command, see [CommandPreset].
    /// This gives a quick way to fill in all the parameters of the command for common use cases.
    /// It can serve as an example or in a UI to quickly create a command with predefined parameters.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(default)]
    pub presets: Vec<CommandPreset>,

    /// Proposal for next commands to be executed after this one.
    /// This can be used in UIs to suggest next steps to the user.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(default)]
    pub next: Vec<CommandPreset>,

    /// Proposal for a filename to save the result of this command to.
    /// This can be used in UIs to suggest a filename.
    /// Empty string means no suggestion.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub filename: String,

    /// Describes the state argument of the command, if any.
    ///
    /// `None` marks a source command, which does not consume the state of its predecessor.
    /// An omitted field deserializes to the conventional `state` argument, the same value
    /// [CommandMetadata::new] and [CommandMetadata::from_key] create; a source command is
    /// written as explicit `null`, which is always serialized so that a round-trip cannot
    /// turn it into a transforming command.
    #[serde(default = "default_state_argument")]
    pub state_argument: Option<ArgumentInfo>,

    /// List of arguments of the command. See [ArgumentInfo].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[serde(default)]
    pub arguments: Vec<ArgumentInfo>,

    /// If true, then the command is volatile.
    /// Volatile commands need to be re-executed every time, they cannot be cached.
    /// If a volatile command appears in a plan or query, all the steps after the volatile command
    /// effectively become volatile as well, as they depend on the result of the volatile command.
    /// Default is false.
    #[serde(default)]
    pub volatile: bool,

    /// Whether the command needs an evaluation payload to run.
    ///
    /// Declared via the `payload:` statement of `register_command!`. A command registered as
    /// [`PayloadRequirement::Required`] also has [`Self::volatile`] set at registration time,
    /// so that all existing volatility propagation applies to it unchanged.
    /// Default is [`PayloadRequirement::None`].
    #[serde(skip_serializing_if = "PayloadRequirement::is_none")]
    #[serde(default)]
    pub payload_required: PayloadRequirement,

    /// Whether this command's output is worth keeping for reuse. `None` (the default) means
    /// `true`; read it through [`Self::cached`].
    ///
    /// Declared with `cached: false` in `register_command!` for a command that is cheap to
    /// recompute and produces a large value. Its output is then never a predecessor boundary, so
    /// the plan runs it inline after the nearest kept prefix (`a/b/c/d` with `c` uncached plans as
    /// `Evaluate(a/b) c d`), and a non-keyed query ending with it is not registered for reuse. It
    /// does not make anything volatile, and a keyed recipe's own result follows the recipe's
    /// caching strategy instead. See [`crate::cache_strategy`].
    ///
    /// An `Option` rather than a `bool` because this type derives `Default`: a plain `bool` would
    /// default to "not cached". Unrelated to the legacy `cache` key, which is still ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<bool>,

    /// Expiration specification for the command result.
    /// If set to anything other than Never, assets produced by this command
    /// will have their expiration time derived from this specification.
    /// Default is Never (no expiration).
    #[serde(default)]
    pub expires: Expires,

    /// If true, then the command is asynchronous.
    /// Asynchronous commands are registered via `register_async_command()` and return futures.
    /// Default is false.
    #[serde(skip_serializing_if = "is_false")]
    #[serde(default)]
    pub is_async: bool,

    /// Definition of the command, see [CommandDefinition].
    /// Commands are normally registered and defined in the environment via a [crate::commands::CommandExecutor].
    /// They can however also be defined as aliases to other commands.
    #[serde(default)]
    pub definition: CommandDefinition,

    /// Version of the metadata structure content.
    /// This is computed from JSON serialization and managed by the metadata registry.
    #[serde(skip)]
    #[serde(default = "version_zero")]
    pub metadata_version: Version,

    /// Version of the command implementation provided during command registration.
    /// This is not changed by metadata updates in the registry.
    #[serde(skip_serializing_if = "version_is_zero")]
    #[serde(default = "version_zero")]
    pub impl_version: Version,
}

/// The state argument of a conventional (transforming) command: what the constructors create
/// and what an omitted `state_argument` field deserializes to.
fn default_state_argument() -> Option<ArgumentInfo> {
    Some(ArgumentInfo::any_argument("state"))
}

/// Every field takes its type's default except `state_argument`, which is the conventional state
/// argument, so `Default`, the constructors and an omitted serialized field agree.
impl Default for CommandMetadata {
    fn default() -> Self {
        CommandMetadata {
            realm: String::default(),
            namespace: String::default(),
            name: String::default(),
            label: String::default(),
            module: String::default(),
            doc: String::default(),
            hints: serde_json::Map::default(),
            presets: Vec::default(),
            state_argument: default_state_argument(),
            arguments: Vec::default(),
            volatile: bool::default(),
            payload_required: PayloadRequirement::default(),
            cached: None,
            expires: Expires::default(),
            is_async: bool::default(),
            definition: CommandDefinition::default(),
            next: Vec::default(),
            filename: String::default(),
            metadata_version: Version::default(),
            impl_version: Version::default(),
        }
    }
}

impl CommandMetadata {
    pub fn new(name: &str) -> Self {
        CommandMetadata {
            realm: "".to_string(),
            namespace: "root".to_string(),
            name: name.to_string(),
            label: name.replace("_", " ").to_string(),
            module: "".to_string(),
            doc: "".to_string(),
            hints: serde_json::Map::new(),
            presets: Vec::new(),
            state_argument: default_state_argument(),
            arguments: Vec::new(),
            volatile: false,
            payload_required: PayloadRequirement::None,
            cached: None,
            expires: Expires::Never,
            is_async: false,
            definition: CommandDefinition::Registered,
            next: Vec::new(),
            filename: "".to_string(),
            metadata_version: Version::new(0),
            impl_version: Version::new(0),
        }
    }

    pub fn resolve_global_enums(&self, cmr: &CommandMetadataRegistry) -> Result<Self, Error> {
        let mut new_self = self.clone();
        for arginfo in new_self.arguments.iter_mut() {
            arginfo.argument_type = arginfo.argument_type.resolve_global_enums(cmr)?;
        }
        Ok(new_self)
    }

    pub fn from_key(key: CommandKey) -> Self {
        CommandMetadata {
            realm: key.realm,
            namespace: key.namespace,
            name: key.name.clone(),
            label: key.name.clone().replace("_", " "),
            module: "".to_string(),
            doc: "".to_string(),
            hints: serde_json::Map::new(),
            presets: Vec::new(),
            state_argument: default_state_argument(),
            arguments: Vec::new(),
            volatile: false,
            payload_required: PayloadRequirement::None,
            cached: None,
            expires: Expires::Never,
            is_async: false,
            definition: CommandDefinition::Registered,
            next: Vec::new(),
            filename: "".to_string(),
            metadata_version: Version::new(0),
            impl_version: Version::new(0),
        }
    }
    pub fn key(&self) -> CommandKey {
        CommandKey::new(&self.realm, &self.namespace, &self.name)
    }
    /// Whether this command's output is worth keeping for reuse; see [`Self::cached`] (the field).
    pub fn cached(&self) -> bool {
        self.cached.unwrap_or(true)
    }
    pub fn check(&self) -> IssueReport {
        let mut issues = IssueReport::default();
        if self.name.is_empty() {
            issues.extend([Issue::command_registry(
                IssueSeverity::Error,
                &self.realm,
                &self.namespace,
                &self.name,
                "Command name is empty",
            )]);
        }
        if RESERVED_ACTION_NAMES.contains(&self.name.as_str()) {
            issues.extend([Issue::command_registry(
                IssueSeverity::Error,
                &self.realm,
                &self.namespace,
                &self.name,
                format!(
                    "Command name '{}' is reserved: it is a query instruction",
                    self.name
                ),
            )]);
        }
        for a in self.arguments.iter() {
            issues.append(a.check(&self.realm, &self.namespace, &self.name));
        }
        let mut multiple_argument = None;
        for argument in &self.arguments {
            if !argument.injected && argument.multiple && multiple_argument.is_none() {
                multiple_argument = Some(&argument.name);
            } else if !argument.injected {
                if let Some(blocker) = multiple_argument {
                    issues.extend([Issue::command_registry(
                        IssueSeverity::Error, &self.realm, &self.namespace, &self.name,
                        format!("Argument '{argument_name}' is starved by multiple argument '{blocker}'", argument_name = argument.name),
                    )]);
                }
            }
        }
        if let CommandDefinition::Pipeline { pipeline } = &self.definition {
            issues.append(self.check_pipeline_definition(pipeline));
        }
        issues
    }

    /// The checks of a pipeline command's definition that need no registry (AC-6): every
    /// placeholder is a declared argument, no argument is injected, the body has no filename,
    /// and a source command does not read the input state. An argument no placeholder uses is a
    /// warning.
    fn check_pipeline_definition(&self, pipeline: &crate::pipeline::Pipeline) -> IssueReport {
        let mut issues = IssueReport::default();
        let issue = |severity, message: String| {
            Issue::command_registry(severity, &self.realm, &self.namespace, &self.name, message)
        };
        let placeholders = pipeline.placeholders();
        for name in &placeholders {
            if !self.arguments.iter().any(|a| &a.name == name) {
                issues.extend([issue(
                    IssueSeverity::Error,
                    format!("Placeholder '{name}' is not a declared argument"),
                )]);
            }
        }
        for argument in &self.arguments {
            if argument.injected {
                issues.extend([issue(
                    IssueSeverity::Error,
                    format!(
                        "Argument '{}' is injected; a pipeline command's steps inject their own",
                        argument.name
                    ),
                )]);
            } else if !placeholders.contains(&argument.name) {
                issues.extend([issue(
                    IssueSeverity::Warning,
                    format!("Argument '{}' is used by no placeholder", argument.name),
                )]);
            }
        }
        if let Some(filename) = &pipeline.filename {
            issues.extend([issue(
                IssueSeverity::Error,
                format!("A pipeline command's body has no filename, but it names '{filename}'"),
            )]);
        }
        if self.state_argument.is_none() && pipeline.uses_input_state() {
            issues.extend([issue(
                IssueSeverity::Error,
                "A source command (no state argument) reads the input state".to_string(),
            )]);
        }
        issues
    }

    pub fn with_label(&mut self, label: &str) -> &mut Self {
        self.label = label.to_string();
        self
    }
    pub fn with_state_argument(&mut self, state_argument: ArgumentInfo) -> &mut Self {
        self.state_argument = Some(state_argument);
        self
    }
    pub fn no_state_argument(&mut self) -> &mut Self {
        self.state_argument = None;
        self
    }

    pub fn with_argument(&mut self, argument: ArgumentInfo) -> &mut Self {
        self.arguments.push(argument);
        self
    }

    pub fn with_doc(&mut self, doc: &str) -> &mut Self {
        self.doc = doc.to_string();
        self
    }
    /// Sets the command-level hint `key` to `value`, replacing an earlier value.
    pub fn with_hint(&mut self, key: &str, value: serde_json::Value) -> &mut Self {
        self.hints.insert(key.to_string(), value);
        self
    }
    pub fn with_realm(&mut self, realm: &str) -> &mut Self {
        self.realm = realm.to_string();
        self
    }
    pub fn with_namespace(&mut self, namespace: &str) -> &mut Self {
        self.namespace = namespace.to_string();
        self
    }
    pub fn with_name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_string();
        self
    }
    pub fn with_module(&mut self, module: &str) -> &mut Self {
        self.module = module.to_string();
        self
    }
    pub fn with_filename(&mut self, filename: &str) -> &mut Self {
        self.filename = filename.to_string();
        self
    }
    pub fn with_async(&mut self, is_async: bool) -> &mut Self {
        self.is_async = is_async;
        self
    }
}

/// Realms whose entries are declared in the registry, so queries can name, plan and validate them,
/// but are never executed: `store_config`, whose entries a store compiles at build
/// (`specs/design/store-adapters/`). Overviews of what can be run leave them out
/// ([`CommandMetadataRegistry::executable_commands`]).
pub const NON_EXECUTABLE_REALMS: [&str; 1] = ["store_config"];

// TODO: Refactor CommandMetadataRegistry to use realm/ns hierarchy and CommandKey
// TODO: support global enums
// TODO: support for dynamic global enums
/// Command registry is a structure holding description (metadata) of all commands available in the system
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CommandMetadataRegistry {
    pub commands: Vec<CommandMetadata>,
    pub default_namespaces: Vec<String>,
    pub global_enums: HashMap<String, EnumArgument>,
}

impl Default for CommandMetadataRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandMetadataRegistry {
    fn calculate_metadata_version(command: &CommandMetadata) -> Version {
        let mut cm = command.clone();
        cm.impl_version = Version::new(0);

        match serde_json::to_vec(&cm) {
            Ok(json) => Version::from_bytes(&json),
            Err(_) => Version::new(0),
        }
    }

    pub fn new() -> Self {
        CommandMetadataRegistry {
            commands: Vec::new(),
            default_namespaces: vec!["".to_string(), "root".to_string()],
            global_enums: HashMap::new(),
        }
    }

    /// The commands that can be executed: every command except those of
    /// [`NON_EXECUTABLE_REALMS`]. What an overview of "what can I run" should list; the planner,
    /// the exporter and validation keep using [`Self::commands`].
    pub fn executable_commands(&self) -> impl Iterator<Item = &CommandMetadata> {
        self.commands
            .iter()
            .filter(|command| !NON_EXECUTABLE_REALMS.contains(&command.realm.as_str()))
    }

    pub fn check(&self) -> IssueReport {
        let mut report = IssueReport::default();
        for command in &self.commands {
            report.append(command.check());
            report.append(self.check_pipeline_command(command));
        }
        report.append(self.check_default_namespaces());
        report
    }

    /// The checks of a pipeline command that need the registry (AC-6, AC-7): every step's
    /// command resolves (through the element's `ns`, else the default namespaces, in the realm
    /// of the pipeline that holds it), every named argument is an argument of that command, and
    /// no pipeline command reaches itself. Empty for any other command.
    pub fn check_pipeline_command(&self, command: &CommandMetadata) -> IssueReport {
        let mut issues = IssueReport::default();
        let CommandDefinition::Pipeline { pipeline } = &command.definition else {
            return issues;
        };
        let issue = |message: String| {
            Issue::command_registry(
                IssueSeverity::Error,
                &command.realm,
                &command.namespace,
                &command.name,
                message,
            )
        };
        for (realm, action) in pipeline.actions(&command.realm) {
            let explicit = action.ns.as_ref().map(|n| n.0.clone()).unwrap_or_default();
            let namespaces = self.lookup_namespaces(&explicit);
            let found = if action.action == command.name
                && namespaces.contains(&command.namespace)
                && realm == command.realm
            {
                Some(command.clone())
            } else {
                self.find_command_in_namespaces(&realm, &namespaces, &action.action)
            };
            match found {
                None => issues.extend([issue(format!(
                    "Step command '{}' is not registered (realm '{realm}', namespaces {:?})",
                    action.action, namespaces
                ))]),
                Some(step) => {
                    for name in action.arguments.keys() {
                        if !step.arguments.iter().any(|a| &a.name == name && !a.injected) {
                            issues.extend([issue(format!(
                                "'{name}' is not an argument of step command '{}'",
                                step.key()
                            ))]);
                        }
                    }
                }
            }
        }
        if let Some(chain) = self.pipeline_cycle(command) {
            let names: Vec<String> = chain.iter().map(|k| k.to_string()).collect();
            issues.extend([issue(format!(
                "Pipeline command cycle: {}",
                names.join(" -> ")
            ))]);
        }
        issues
    }

    /// Fills what a pipeline command's arguments leave out from the slots their placeholders
    /// fill (AC-3): an `any` type takes the slot's type, and the last argument becomes variadic
    /// when it fills a variadic slot whole. Also makes the command `payload: required` when a
    /// step's command is (AC-20). Steps that do not resolve are left to the checks.
    pub fn complete_pipeline_command(&self, command: &mut CommandMetadata) {
        let CommandDefinition::Pipeline { pipeline } = &command.definition else {
            return;
        };
        let mut slots: Vec<(String, ArgumentInfo, bool)> = Vec::new();
        for (realm, action) in pipeline.actions(&command.realm) {
            let explicit = action.ns.as_ref().map(|n| n.0.clone()).unwrap_or_default();
            let namespaces = self.lookup_namespaces(&explicit);
            let Some(step) = self.find_command_in_namespaces(&realm, &namespaces, &action.action)
            else {
                continue;
            };
            if step.payload_required.is_required() {
                command.payload_required = step.payload_required.clone();
            }
            let positional: Vec<&ArgumentInfo> =
                step.arguments.iter().filter(|a| !a.injected).collect();
            for (i, parameter) in action.parameters.iter().enumerate() {
                let (slot, whole) = match positional.get(i) {
                    Some(slot) => (*slot, true),
                    None => match positional.last() {
                        Some(last) if last.multiple => (*last, false),
                        Some(_) | None => continue,
                    },
                };
                collect_slot(&parameter.item, slot, whole, &mut slots);
            }
            for (name, argument) in &action.arguments {
                if let Some(slot) = positional.iter().find(|a| &a.name == name) {
                    collect_slot(&argument.item, slot, true, &mut slots);
                }
            }
        }
        let last_free = command.arguments.iter().rposition(|a| !a.injected);
        for (index, argument) in command.arguments.iter_mut().enumerate() {
            for (name, slot, whole) in &slots {
                if name != &argument.name {
                    continue;
                }
                if argument.argument_type == ArgumentType::Any {
                    argument.argument_type = slot.argument_type.clone();
                }
                if *whole && slot.multiple && !argument.multiple && Some(index) == last_free {
                    argument.multiple = true;
                }
            }
        }
        fn collect_slot(
            source: &crate::pipeline::Source,
            slot: &ArgumentInfo,
            whole: bool,
            out: &mut Vec<(String, ArgumentInfo, bool)>,
        ) {
            use crate::pipeline::Source;
            match source {
                Source::Placeholder(name) => out.push((name.clone(), slot.clone(), whole)),
                Source::Multiple(items) => {
                    for item in items {
                        collect_slot(item, slot, false, out);
                    }
                }
                Source::Value(_) | Source::Link(_) | Source::Pipeline(_) | Source::State(_) => {}
            }
        }
    }

    /// The chain from `command` back to itself through pipeline command bodies, if there is one.
    pub fn pipeline_cycle(&self, command: &CommandMetadata) -> Option<Vec<CommandKey>> {
        fn walk(
            cmr: &CommandMetadataRegistry,
            start: &CommandMetadata,
            current: &CommandMetadata,
            chain: &mut Vec<CommandKey>,
        ) -> bool {
            let CommandDefinition::Pipeline { pipeline } = &current.definition else {
                return false;
            };
            if chain.len() > crate::pipeline::MAX_PIPELINE_DEPTH {
                return false;
            }
            for (realm, action) in pipeline.actions(&current.realm) {
                let explicit = action.ns.as_ref().map(|n| n.0.clone()).unwrap_or_default();
                let namespaces = cmr.lookup_namespaces(&explicit);
                let next = if action.action == start.name
                    && namespaces.contains(&start.namespace)
                    && realm == start.realm
                {
                    chain.push(start.key());
                    return true;
                } else {
                    cmr.find_command_in_namespaces(&realm, &namespaces, &action.action)
                };
                if let Some(next) = next {
                    if chain.contains(&next.key()) {
                        continue;
                    }
                    chain.push(next.key());
                    if walk(cmr, start, &next, chain) {
                        return true;
                    }
                    chain.pop();
                }
            }
            false
        }
        let mut chain = vec![command.key()];
        walk(self, command, command, &mut chain).then_some(chain)
    }

    /// Checks [`Self::default_namespaces`]: a namespace no registered command lives in is a
    /// warning, most likely a misspelling. Root (`""` or `root`) is exempt.
    fn check_default_namespaces(&self) -> IssueReport {
        let mut report = IssueReport::default();
        for namespace in &self.default_namespaces {
            if namespace.is_empty() || namespace == DEFAULT_NAMESPACE {
                continue;
            }
            if !self
                .commands
                .iter()
                .any(|command| &command.namespace == namespace)
            {
                report.extend([Issue::generic(
                    IssueSeverity::Warning,
                    format!("Default namespace '{namespace}' contains no registered command"),
                )]);
            }
        }
        report
    }

    /// The namespaces that have commands in `realm`, sorted, without the root namespace (`""`),
    /// which every lookup includes anyway.
    pub fn namespaces(&self, realm: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .commands
            .iter()
            .filter(|c| c.realm == realm && !c.namespace.is_empty())
            .map(|c| c.namespace.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// The namespaces an action is looked up in, highest priority first: `explicit` — the
    /// parameters of the last `ns` before the action in its transform segment — then
    /// [`Self::default_namespaces`]. [`Self::find_command_in_namespaces`] takes the first match.
    ///
    /// The one statement of the lookup chain; the planner, template diagnostics and `next` presets
    /// all build their lists here (`specs/design/plan-default-namespaces/`).
    pub fn lookup_namespaces(&self, explicit: &[String]) -> Vec<String> {
        let mut namespaces = Vec::with_capacity(explicit.len() + self.default_namespaces.len());
        namespaces.extend(explicit.iter().cloned());
        namespaces.extend(self.default_namespaces.iter().cloned());
        namespaces
    }

    /// The default chain for a configured list of namespaces: the list, then root unless the list
    /// names it (`""` or `root`). `[pl]` gives `["pl", "", "root"]`; `[pl, root, img]` is kept as
    /// written. Used by `EnvironmentBuilder::with_default_namespaces` and `liquers-validate`.
    pub fn default_namespace_chain(configured: &[String]) -> Vec<String> {
        let mut chain = configured.to_vec();
        if !configured
            .iter()
            .any(|ns| ns.is_empty() || ns == DEFAULT_NAMESPACE)
        {
            chain.push(String::new());
            chain.push(DEFAULT_NAMESPACE.to_string());
        }
        chain
    }

    pub fn get_global_enum(&self, name: &str) -> Option<&EnumArgument> {
        self.global_enums.get(name)
    }

    pub fn add_command(&mut self, command: &CommandMetadata) -> &mut Self {
        let key = command.key();
        let mut command_to_store = command.to_owned();
        if let Some(existing) = self.get(key.clone()) {
            command_to_store.impl_version = existing.impl_version;
        }
        command_to_store.metadata_version = Self::calculate_metadata_version(&command_to_store);

        if let Some(existing) = self.get_mut(key) {
            *existing = command_to_store;
        } else {
            self.commands.push(command_to_store);
        }
        self
    }

    /// Removes a command's metadata.
    ///
    /// Returns the removed [`CommandMetadata`], or `None` if no command with this key was
    /// registered. Prefer [`crate::commands::CommandRegistry::unregister`] over calling this
    /// directly: metadata and executors must be removed together, since planning consults the
    /// metadata while execution consults the executors.
    pub fn remove_command<K>(&mut self, key: K) -> Option<CommandMetadata>
    where
        K: Into<CommandKey>,
    {
        let key: CommandKey = key.into();
        let position = self
            .commands
            .iter()
            .position(|command| command.key() == key)?;
        Some(self.commands.remove(position))
    }

    pub fn update_command_metadata_version<K>(&mut self, key: K) -> Option<Version>
    where
        K: Into<CommandKey>,
    {
        if let Some(command) = self.get_mut(key) {
            command.metadata_version = Self::calculate_metadata_version(command);
            Some(command.metadata_version)
        } else {
            None
        }
    }

    pub fn refresh_metadata_versions(&mut self) -> &mut Self {
        for command in &mut self.commands {
            command.metadata_version = Self::calculate_metadata_version(command);
        }
        self
    }

    #[deprecated(note = "use refresh_metadata_versions")]
    pub fn update_all_metadata_versions(&mut self) -> &mut Self {
        self.refresh_metadata_versions()
    }

    pub fn get_mut<K>(&mut self, key: K) -> Option<&mut CommandMetadata>
    where
        K: Into<CommandKey>,
    {
        let key: CommandKey = key.into();
        for command in &mut self.commands {
            if command.key() == key {
                return Some(command);
            }
        }
        None
    }

    pub fn get<K>(&self, key: K) -> Option<&CommandMetadata>
    where
        K: Into<CommandKey>,
    {
        let key = key.into();
        self.commands.iter().find(|&command| command.key() == key)
    }

    pub fn find_command(
        &self,
        realm: &str,
        namespace: &str,
        name: &str,
    ) -> Option<CommandMetadata> {
        let key = CommandKey::new(realm, namespace, name);
        for command in &self.commands {
            if command.key() == key {
                return Some(command.clone());
            }
        }
        None
    }
    //TODO: implement command specialization by type
    pub fn find_command_in_namespaces(
        &self,
        realm: &str,
        namespaces: &Vec<String>,
        name: &str,
    ) -> Option<CommandMetadata> {
        for namespace in namespaces {
            if let Some(command) = self.find_command(realm, namespace, name) {
                return Some(command);
            }
        }
        None
    }

    /// Returns the target of an alias after checking that the alias fits it.
    ///
    /// `Ok(None)` for a `Registered` command. For an alias, checks that the target is registered,
    /// is not itself an alias (and is not the alias), and declares enough leading arguments for
    /// the head parameters, none of them injected or variadic. Registration and planning both
    /// call this, so an alias built by hand or deserialized is held to the same rules as one
    /// built by `CommandRegistry::register_alias`. See `specs/reference/COMMAND_ALIASES.md`.
    pub fn alias_target(&self, alias: &CommandMetadata) -> Result<Option<CommandMetadata>, Error> {
        let (target_key, head_parameters) = match &alias.definition {
            CommandDefinition::Registered | CommandDefinition::Pipeline { .. } => return Ok(None),
            CommandDefinition::Alias {
                command,
                head_parameters,
            } => (command, head_parameters),
        };
        let alias_key = alias.key();
        if *target_key == alias_key {
            return Err(Error::alias_chain_not_supported(&alias_key, target_key));
        }
        let target = self
            .find_command(&target_key.realm, &target_key.namespace, &target_key.name)
            .ok_or_else(|| Error::alias_target_not_registered(&alias_key, target_key))?;
        match &target.definition {
            CommandDefinition::Registered => {}
            // An alias's target is a registered command: aliasing an alias or a pipeline
            // command is a chain the planner does not follow.
            CommandDefinition::Alias { .. } | CommandDefinition::Pipeline { .. } => {
                return Err(Error::alias_chain_not_supported(&alias_key, target_key));
            }
        }
        if head_parameters.len() > target.arguments.len() {
            return Err(Error::invalid_alias(
                &alias_key,
                target_key,
                &format!(
                    "{} head parameters, but the target declares {} arguments",
                    head_parameters.len(),
                    target.arguments.len()
                ),
            ));
        }
        for (i, argument) in target
            .arguments
            .iter()
            .take(head_parameters.len())
            .enumerate()
        {
            if argument.injected {
                return Err(Error::invalid_alias(
                    &alias_key,
                    target_key,
                    &format!(
                        "head parameter #{} would fill the injected argument '{}'",
                        i + 1,
                        argument.name
                    ),
                ));
            }
            if argument.multiple {
                return Err(Error::invalid_alias(
                    &alias_key,
                    target_key,
                    &format!(
                        "head parameter #{} would fill the variadic argument '{}'",
                        i + 1,
                        argument.name
                    ),
                ));
            }
        }
        Ok(Some(target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// query-pipeline-editor AC-24: argument presets are built and read through accessors.
    #[test]
    fn parameter_preset_accessors() {
        let preset = ParameterPreset::new(
            "red",
            CommandParameterValue::Value(Value::String("FF0000".into())),
            "Pure red",
        );
        let info = ArgumentInfo::string_argument("color").with_preset(preset.clone());
        assert_eq!(info.presets, vec![preset.clone()]);
        assert_eq!(preset.name(), "red");
        assert_eq!(preset.description(), "Pure red");
        assert_eq!(preset.value(), &CommandParameterValue::Value(Value::String("FF0000".into())));
        let yaml = serde_yaml::to_string(&info).unwrap();
        assert!(yaml.contains("name: red"), "{yaml}");
    }

    #[test]
    fn with_default_link_sets_query_default() {
        let query = crate::parse::parse_query("-R-key/.").expect("query");
        let arg = ArgumentInfo::any_argument("cwd").with_default_link(query.clone());
        assert!(
            matches!(&arg.default, CommandParameterValue::Query(q) if *q == query),
            "{:?}",
            arg.default
        );
    }

    /// AC-9: overviews of what can be run leave the `store_config` realm out.
    #[test]
    fn executable_commands_skip_the_store_config_realm() {
        let mut cmr = CommandMetadataRegistry::new();
        cmr.add_command(&CommandMetadata::new("ordinary"));
        let mut handler = CommandMetadata::new("defaults");
        handler.with_realm("store_config").with_namespace("");
        cmr.add_command(&handler);
        let names: Vec<&str> = cmr.executable_commands().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["ordinary"]);
        assert_eq!(cmr.commands.len(), 2);
    }

    #[test]
    fn argument_gui_info_omission_uses_the_shared_text_field_default() {
        let expected = DEFAULT_GUI.clone();
        assert_eq!(ArgumentGUIInfo::default(), expected);
        assert_eq!(ArgumentInfo::default().gui_info, expected);

        let from_json: ArgumentInfo = serde_json::from_str(r#"{"name":"count"}"#).unwrap();
        let from_yaml: ArgumentInfo = serde_yaml::from_str("name: count\n").unwrap();
        assert_eq!(from_json.gui_info, expected);
        assert_eq!(from_yaml.gui_info, expected);
    }

    #[test]
    fn argument_gui_info_default_round_trips() {
        let argument = ArgumentInfo::any_argument("count");
        let json = serde_json::to_string(&argument).unwrap();
        let restored: ArgumentInfo = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.gui_info, DEFAULT_GUI.clone());
    }

    #[test]
    fn test_with_async_setter() {
        let mut cm = CommandMetadata::new("test_async");
        assert_eq!(cm.is_async, false); // default

        cm.with_async(true);
        assert_eq!(cm.is_async, true);

        cm.with_async(false);
        assert_eq!(cm.is_async, false);
    }

    #[test]
    fn test_command_preset_namespace_default_and_setter() {
        let preset = CommandPreset::new("next-1", "Next", "desc").unwrap();
        assert_eq!(preset.ns, "");

        let preset = preset.with_namespace("lui");
        assert_eq!(preset.ns, "lui");
    }

    #[test]
    fn test_command_metadata_expires_default() {
        let cm = CommandMetadata::new("test");
        assert_eq!(cm.expires, crate::expiration::Expires::Never);
    }

    #[test]
    fn test_command_metadata_from_key_expires_default() {
        let key = CommandKey::new("", "ns", "cmd");
        let cm = CommandMetadata::from_key(key);
        assert_eq!(cm.expires, crate::expiration::Expires::Never);
    }

    #[test]
    fn test_command_metadata_expires_serialization() {
        let mut cm = CommandMetadata::new("test");
        cm.expires = "in 5 min".parse().unwrap();
        let json = serde_json::to_string(&cm).unwrap();
        let cm2: CommandMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(cm2.expires, cm.expires);
    }

    #[test]
    fn test_command_metadata_versions_default_zero_and_skipped_in_json() {
        let cm = CommandMetadata::new("test");
        assert_eq!(cm.metadata_version, Version::new(0));
        assert_eq!(cm.impl_version, Version::new(0));

        let json = serde_json::to_string(&cm).unwrap();
        assert!(!json.contains("metadata_version"));
        assert!(!json.contains("impl_version"));

        let cm2: CommandMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(cm2.metadata_version, Version::new(0));
        assert_eq!(cm2.impl_version, Version::new(0));
    }

    #[test]
    fn test_command_metadata_impl_version_serialized_as_hex_when_nonzero() {
        let mut cm = CommandMetadata::new("test");
        cm.impl_version = Version::new(0x2au128);
        let json = serde_json::to_string(&cm).unwrap();
        assert!(json.contains("\"impl_version\":\"0000000000000000000000000000002a\""));

        let cm2: CommandMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(cm2.impl_version, Version::new(0x2au128));
    }

    #[test]
    fn test_add_command_computes_metadata_version() {
        let mut registry = CommandMetadataRegistry::new();
        let mut cm = CommandMetadata::new("test");
        cm.with_doc("abc");
        registry.add_command(&cm);

        let stored = registry.find_command("", "root", "test").unwrap();
        assert_ne!(stored.metadata_version, Version::new(0));
        assert_eq!(stored.impl_version, Version::new(0));
    }

    #[test]
    fn test_add_command_preserves_existing_impl_version_on_update() {
        let mut registry = CommandMetadataRegistry::new();
        let mut cm = CommandMetadata::new("test");
        cm.impl_version = Version::new(7);
        registry.add_command(&cm);

        let first_metadata_version = registry
            .find_command("", "root", "test")
            .unwrap()
            .metadata_version;

        let mut updated = CommandMetadata::new("test");
        updated.with_doc("changed");
        updated.impl_version = Version::new(99);
        registry.add_command(&updated);

        let stored = registry.find_command("", "root", "test").unwrap();
        assert_eq!(stored.impl_version, Version::new(7));
        assert_ne!(stored.metadata_version, Version::new(0));
        assert_ne!(stored.metadata_version, first_metadata_version);
        assert_eq!(registry.commands.len(), 1);
    }

    #[test]
    fn test_update_metadata_versions_on_demand() {
        let mut registry = CommandMetadataRegistry::new();
        let mut a = CommandMetadata::new("a");
        a.metadata_version = Version::new(0);
        let mut b = CommandMetadata::new("b");
        b.metadata_version = Version::new(0);

        registry.add_command(&a).add_command(&b);
        registry
            .get_mut(CommandKey::new("", "root", "a"))
            .unwrap()
            .metadata_version = Version::new(0);
        registry
            .get_mut(CommandKey::new("", "root", "b"))
            .unwrap()
            .metadata_version = Version::new(0);

        let updated_a = registry.update_command_metadata_version(CommandKey::new("", "root", "a"));
        assert!(updated_a.is_some());
        assert_ne!(
            registry
                .find_command("", "root", "a")
                .unwrap()
                .metadata_version,
            Version::new(0)
        );
        assert_eq!(
            registry
                .find_command("", "root", "b")
                .unwrap()
                .metadata_version,
            Version::new(0)
        );

        registry.refresh_metadata_versions();
        assert_ne!(
            registry
                .find_command("", "root", "a")
                .unwrap()
                .metadata_version,
            Version::new(0)
        );
        assert_ne!(
            registry
                .find_command("", "root", "b")
                .unwrap()
                .metadata_version,
            Version::new(0)
        );
    }

    #[test]
    fn refresh_metadata_versions_recomputes_mutated_commands() {
        let mut registry = CommandMetadataRegistry::new();
        let command = CommandMetadata::new("a");
        registry.add_command(&command);

        let stale = registry
            .find_command("", "root", "a")
            .unwrap()
            .metadata_version;
        registry
            .get_mut(CommandKey::new("", "root", "a"))
            .unwrap()
            .with_doc("changed after insertion");

        registry.refresh_metadata_versions();

        let refreshed = registry
            .find_command("", "root", "a")
            .unwrap()
            .metadata_version;
        assert_ne!(refreshed, stale);
        assert_ne!(refreshed, Version::new(0));
    }

    #[test]
    fn refresh_metadata_versions_refreshes_every_command() {
        let mut registry = CommandMetadataRegistry::new();
        registry
            .add_command(&CommandMetadata::new("a"))
            .add_command(&CommandMetadata::new("b"));

        for command in &mut registry.commands {
            command.metadata_version = Version::new(0);
        }

        registry.refresh_metadata_versions();

        assert_ne!(
            registry
                .find_command("", "root", "a")
                .unwrap()
                .metadata_version,
            Version::new(0)
        );
        assert_ne!(
            registry
                .find_command("", "root", "b")
                .unwrap()
                .metadata_version,
            Version::new(0)
        );
    }

    #[test]
    fn refresh_metadata_versions_preserves_impl_version() {
        let mut registry = CommandMetadataRegistry::new();
        let mut command = CommandMetadata::new("a");
        command.impl_version = Version::new(123);
        registry.add_command(&command);

        registry
            .get_mut(CommandKey::new("", "root", "a"))
            .unwrap()
            .with_doc("changed after insertion");
        registry.refresh_metadata_versions();

        assert_eq!(
            registry.find_command("", "root", "a").unwrap().impl_version,
            Version::new(123)
        );
    }

    #[test]
    #[allow(deprecated)]
    fn update_all_metadata_versions_delegates_to_refresh_metadata_versions() {
        let mut via_old_name = CommandMetadataRegistry::new();
        via_old_name.add_command(&CommandMetadata::new("a"));
        via_old_name
            .get_mut(CommandKey::new("", "root", "a"))
            .unwrap()
            .with_doc("changed after insertion");

        let mut via_new_name = via_old_name.clone();
        via_old_name.update_all_metadata_versions();
        via_new_name.refresh_metadata_versions();

        assert_eq!(
            via_old_name
                .find_command("", "root", "a")
                .unwrap()
                .metadata_version,
            via_new_name
                .find_command("", "root", "a")
                .unwrap()
                .metadata_version
        );
    }

    // ---- PayloadRequirement (U1) ----

    #[test]
    fn test_payload_requirement_join() {
        use PayloadRequirement::{None, Required};
        assert_eq!(None.join(None), None);
        assert_eq!(None.join(Required), Required);
        assert_eq!(Required.join(None), Required);
        assert_eq!(Required.join(Required), Required);
    }

    #[test]
    fn test_payload_requirement_default_is_none() {
        assert_eq!(PayloadRequirement::default(), PayloadRequirement::None);
        assert!(PayloadRequirement::default().is_none());
        assert!(!PayloadRequirement::default().is_required());
    }

    #[test]
    fn test_payload_requirement_predicates() {
        assert!(PayloadRequirement::None.is_none());
        assert!(!PayloadRequirement::None.is_required());
        assert!(!PayloadRequirement::Required.is_none());
        assert!(PayloadRequirement::Required.is_required());
    }

    // ---- Serialization compatibility (U2, CommandMetadata half) ----

    #[test]
    fn test_command_metadata_defaults_to_no_payload() {
        let cm = CommandMetadata::new("test");
        assert_eq!(cm.payload_required, PayloadRequirement::None);
        assert_eq!(
            CommandMetadata::from_key(CommandKey::new("", "root", "test")).payload_required,
            PayloadRequirement::None
        );
    }

    #[test]
    fn test_none_requirement_is_not_serialized() -> Result<(), Box<dyn std::error::Error>> {
        // Metadata for a command that does not use a payload must serialize exactly as it
        // did before this field existed.
        let cm = CommandMetadata::new("test");
        let json = serde_json::to_string(&cm)?;
        assert!(
            !json.contains("payload_required"),
            "PayloadRequirement::None must be skipped, got: {}",
            json
        );
        Ok(())
    }

    #[test]
    fn test_command_metadata_without_payload_field_deserializes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Shape captured before this change: no `payload_required` key at all.
        let json = r#"{"realm":"","namespace":"root","name":"test","label":"test",
            "module":"","doc":"","state_argument":null,"cache":true,"volatile":false,
            "definition":"Registered","filename":""}"#;
        let cm: CommandMetadata = serde_json::from_str(json)?;
        assert_eq!(cm.payload_required, PayloadRequirement::None);
        Ok(())
    }

    /// `cache` was removed (`COMMAND-CACHE-FLAG-IS-DECLARED-BUT-NEVER-READ`): it is no longer
    /// serialized, and metadata written before the removal still loads.
    #[test]
    fn command_metadata_ignores_legacy_cache_field() -> Result<(), Box<dyn std::error::Error>> {
        let json = serde_json::to_string(&CommandMetadata::new("test"))?;
        assert!(
            !json.contains("\"cache\""),
            "cache must not be serialized: {json}"
        );
        let legacy = r#"{"realm":"","namespace":"root","name":"test","label":"test",
            "module":"","doc":"","state_argument":null,"cache":false,"volatile":false,
            "definition":"Registered","filename":""}"#;
        let cm: CommandMetadata = serde_json::from_str(legacy)?;
        assert_eq!(cm.name, "test");
        // The legacy key is not read as the new `cached` field.
        assert_eq!(cm.cached, None);
        assert!(cm.cached());
        assert!(
            !json.contains("\"cached\""),
            "an undeclared flag is not serialized: {json}"
        );
        Ok(())
    }

    /// `STATE-ARGUMENT-CONSTRUCTOR-SERDE-DEFAULT-DISAGREE`: an omitted `state_argument` means the
    /// conventional state argument, exactly as the constructors create it.
    #[test]
    fn omitted_state_argument_matches_constructors() -> Result<(), Box<dyn std::error::Error>> {
        let json = r#"{"realm":"","namespace":"root","name":"test","label":"test",
            "module":"","doc":"","definition":"Registered","filename":""}"#;
        let from_json: CommandMetadata = serde_json::from_str(json)?;
        let yaml = "realm: ''\nnamespace: root\nname: test\nlabel: test\n";
        let from_yaml: CommandMetadata = serde_yaml::from_str(yaml)?;
        let constructed = CommandMetadata::new("test");
        assert_eq!(from_json.state_argument, constructed.state_argument);
        assert_eq!(from_yaml.state_argument, constructed.state_argument);
        assert_eq!(
            CommandMetadata::from_key(CommandKey::new("", "root", "test")).state_argument,
            constructed.state_argument
        );
        assert_eq!(
            CommandMetadata::default().state_argument,
            constructed.state_argument
        );
        assert_eq!(
            constructed.state_argument,
            Some(ArgumentInfo::any_argument("state"))
        );
        Ok(())
    }

    /// `ARGUMENT-INFO-HAS-NO-DESCRIPTION` / `COMMAND-METADATA-HAS-NO-COMMAND-LEVEL-HINTS`, AC-1.
    #[test]
    fn command_hints_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let mut cm = CommandMetadata::new("export");
        cm.with_hint("toolbar", serde_json::Value::Bool(true))
            .with_hint("icon", serde_json::Value::String("download".to_string()));
        let back: CommandMetadata = serde_json::from_str(&serde_json::to_string(&cm)?)?;
        assert_eq!(back.hints["toolbar"], serde_json::Value::Bool(true));
        assert_eq!(back, cm);
        let back_yaml: CommandMetadata = serde_yaml::from_str(&serde_yaml::to_string(&cm)?)?;
        assert_eq!(back_yaml, cm);
        Ok(())
    }

    /// AC-4: a description round-trips, and an entry without one reads as empty.
    #[test]
    fn argument_description_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let arg = ArgumentInfo::integer_argument("width", false)
            .with_description("Maximum line width in characters");
        let back: ArgumentInfo = serde_json::from_str(&serde_json::to_string(&arg)?)?;
        assert_eq!(back.description, "Maximum line width in characters");
        assert_eq!(back, arg);
        let back_yaml: ArgumentInfo = serde_yaml::from_str(&serde_yaml::to_string(&arg)?)?;
        assert_eq!(back_yaml, arg);
        let bare: ArgumentInfo = serde_json::from_str(r#"{"name":"width"}"#)?;
        assert_eq!(bare.description, "");
        Ok(())
    }

    /// AC-6: unused, neither field is serialized, so existing metadata is byte-for-byte unchanged.
    #[test]
    fn empty_hints_and_description_are_omitted() -> Result<(), Box<dyn std::error::Error>> {
        let mut cm = CommandMetadata::new("wrap");
        cm.arguments = vec![ArgumentInfo::integer_argument("width", false)];
        let json = serde_json::to_value(&cm)?;
        assert!(
            json.get("hints").is_none(),
            "empty hints serialized: {json}"
        );
        assert!(
            json["arguments"][0].get("description").is_none(),
            "empty description serialized: {json}"
        );
        let yaml = serde_yaml::to_string(&cm)?;
        assert!(!yaml.contains("hints"), "{yaml}");
        assert!(!yaml.contains("description"), "{yaml}");
        Ok(())
    }

    /// Explicit `null` marks a source command, and is written back so a round-trip cannot turn
    /// the source command into a transforming one.
    #[test]
    fn null_state_argument_is_a_source_command_and_round_trips(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let json = r#"{"realm":"","namespace":"root","name":"test","label":"test",
            "module":"","doc":"","state_argument":null,"definition":"Registered","filename":""}"#;
        let from_json: CommandMetadata = serde_json::from_str(json)?;
        assert_eq!(from_json.state_argument, None);
        let from_yaml: CommandMetadata =
            serde_yaml::from_str("namespace: root\nname: test\nstate_argument: null\n")?;
        assert_eq!(from_yaml.state_argument, None);

        let mut source = CommandMetadata::new("test");
        source.no_state_argument();
        let written = serde_json::to_string(&source)?;
        assert!(
            written.contains("\"state_argument\":null"),
            "a source command must serialize explicit null, got: {written}"
        );
        let back: CommandMetadata = serde_json::from_str(&written)?;
        assert_eq!(back, source);
        let back_yaml: CommandMetadata = serde_yaml::from_str(&serde_yaml::to_string(&source)?)?;
        assert_eq!(back_yaml, source);

        let transforming = CommandMetadata::new("test");
        let back: CommandMetadata = serde_json::from_str(&serde_json::to_string(&transforming)?)?;
        assert_eq!(back, transforming);
        Ok(())
    }

    #[test]
    fn test_required_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let mut cm = CommandMetadata::new("test");
        cm.payload_required = PayloadRequirement::Required;
        let json = serde_json::to_string(&cm)?;
        assert!(json.contains("payload_required"));
        let back: CommandMetadata = serde_json::from_str(&json)?;
        assert_eq!(back.payload_required, PayloadRequirement::Required);
        Ok(())
    }

    /// A registry with `pl/slice(offset, length)` and an injected-first `ctx/use(context, word)`.
    fn alias_test_registry() -> CommandMetadataRegistry {
        let mut registry = CommandMetadataRegistry::new();
        let mut slice = CommandMetadata::new("slice");
        slice
            .with_namespace("pl")
            .with_argument(ArgumentInfo::integer_argument("offset", false))
            .with_argument(ArgumentInfo::integer_argument("length", false));
        registry.add_command(&slice);
        let mut uses = CommandMetadata::new("use");
        uses.with_namespace("ctx")
            .with_argument(ArgumentInfo::argument("context").set_injected())
            .with_argument(ArgumentInfo::string_argument("word"));
        registry.add_command(&uses);
        registry
    }

    fn alias_of(
        name: &str,
        target: CommandKey,
        head: Vec<CommandParameterValue>,
    ) -> CommandMetadata {
        let mut alias = CommandMetadata::new(name);
        alias.with_namespace("pl");
        alias.definition = CommandDefinition::Alias {
            command: target,
            head_parameters: head,
        };
        alias
    }

    fn zero() -> CommandParameterValue {
        CommandParameterValue::Value(Value::from(0))
    }

    #[test]
    fn alias_target_is_none_for_registered() -> Result<(), Error> {
        let registry = alias_test_registry();
        let slice = registry
            .find_command("", "pl", "slice")
            .expect("slice is registered");
        assert!(registry.alias_target(&slice)?.is_none());
        let head = alias_of("head", CommandKey::new("", "pl", "slice"), vec![zero()]);
        let target = registry
            .alias_target(&head)?
            .expect("an alias has a target");
        assert_eq!(target.name, "slice");
        Ok(())
    }

    /// Phase 3 test 13 (AC-5).
    #[test]
    fn alias_target_rejects_missing_target() {
        let registry = alias_test_registry();
        let alias = alias_of("head", CommandKey::new("", "pl", "nope"), vec![zero()]);
        let err = registry
            .alias_target(&alias)
            .expect_err("target is missing");
        assert_eq!(err.error_type, crate::error::ErrorType::ActionNotRegistered);
        assert!(err.message.contains("pl/nope"), "{}", err.message);
    }

    /// Phase 3 test 13 (AC-6): an alias of an alias, and an alias of itself.
    #[test]
    fn alias_target_rejects_chained_alias() {
        let mut registry = alias_test_registry();
        let head = alias_of("head", CommandKey::new("", "pl", "slice"), vec![zero()]);
        registry.add_command(&head);
        let top = alias_of("top", CommandKey::new("", "pl", "head"), vec![]);
        let err = registry
            .alias_target(&top)
            .expect_err("chains are rejected");
        assert_eq!(err.error_type, crate::error::ErrorType::NotSupported);

        let selfish = alias_of("me", CommandKey::new("", "pl", "me"), vec![]);
        let err = registry
            .alias_target(&selfish)
            .expect_err("self-alias is rejected");
        assert_eq!(err.error_type, crate::error::ErrorType::NotSupported);
    }

    /// Phase 3 test 13 (AC-3): three heads for a two-argument target; nothing is dropped.
    #[test]
    fn alias_target_rejects_overlong_head() {
        let registry = alias_test_registry();
        let alias = alias_of(
            "head",
            CommandKey::new("", "pl", "slice"),
            vec![zero(), zero(), zero()],
        );
        let err = registry.alias_target(&alias).expect_err("head is too long");
        assert_eq!(err.error_type, crate::error::ErrorType::ParameterError);
        assert!(err.message.contains("3 head parameters"), "{}", err.message);
    }

    /// Phase 3 test 13 (AC-4).
    #[test]
    fn alias_target_rejects_head_on_injected_argument() {
        let registry = alias_test_registry();
        let alias = alias_of("say", CommandKey::new("", "ctx", "use"), vec![zero()]);
        let err = registry
            .alias_target(&alias)
            .expect_err("context cannot be a head");
        assert_eq!(err.error_type, crate::error::ErrorType::ParameterError);
        assert!(err.message.contains("'context'"), "{}", err.message);
    }

    #[test]
    fn bool_opt_serializes() {
        let json = serde_json::to_string(&ArgumentType::BooleanOption).expect("serialize");
        assert_eq!(json, "\"bool_opt\"");
        let back: ArgumentType = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, ArgumentType::BooleanOption);
        assert!(back.is_option());
        let json = serde_json::to_string(&EnumArgumentType::BooleanOption).expect("serialize");
        assert_eq!(json, "\"bool_opt\"");
    }

    /// AC-7 (warning half): a default namespace no command lives in is reported, root is exempt.
    #[test]
    fn namespace_chain_checks() {
        let mut registry = CommandMetadataRegistry::new();
        let mut head = CommandMetadata::new("head");
        head.namespace = "pl".to_string();
        registry.add_command(&head);
        assert!(registry.check().is_empty(), "{}", registry.check());

        registry.default_namespaces = CommandMetadataRegistry::default_namespace_chain(&[
            "pl".to_string(),
            "plx".to_string(),
        ]);
        let report = registry.check();
        assert_eq!(report.warning_count(), 1, "{report}");
        assert!(!report.has_errors(), "{report}");
        assert!(report.to_string().contains("plx"), "{report}");
    }

    /// AC-11: the registry's serialized form is unchanged — no new field — and carries a
    /// configured chain in `default_namespaces`.
    #[test]
    fn registry_export_carries_configured_chain() {
        let registry = CommandMetadataRegistry::new();
        let yaml = serde_yaml::to_string(&registry).expect("serialize");
        assert!(
            yaml.contains("default_namespaces:\n- ''\n- root\n"),
            "{yaml}"
        );

        let mut configured = CommandMetadataRegistry::new();
        configured.default_namespaces =
            CommandMetadataRegistry::default_namespace_chain(&["pl".to_string()]);
        let yaml = serde_yaml::to_string(&configured).expect("serialize");
        assert!(
            yaml.contains("default_namespaces:\n- pl\n- ''\n- root\n"),
            "{yaml}"
        );
    }

    /// recipe-tree AC-17: a Node argument round-trips through serde.
    #[test]
    fn node_argument_serde_round_trip() {
        let t = ArgumentType::Node(NodeArgument::new("glb").with_form(NodeLinkForm::Key));
        let json = serde_json::to_value(&t).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"node": {"kind": "local", "extension": "glb", "form": "key"}})
        );
        let back: ArgumentType = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, t);
        let yaml = serde_yaml::to_string(&t).expect("serialize yaml");
        let back: ArgumentType = serde_yaml::from_str(&yaml).expect("deserialize yaml");
        assert_eq!(back, t);
        let short: ArgumentType =
            serde_json::from_value(serde_json::json!({"node": {"extension": "mat"}}))
                .expect("short form");
        assert_eq!(short, ArgumentType::Node(NodeArgument::new("mat")));
    }

    /// recipe-tree AC-17: both link forms, and `name_of` inverts them.
    #[test]
    fn node_link_builds_both_forms() {
        let r = NodeArgument::new("glb");
        let k = NodeArgument::new("glb").with_form(NodeLinkForm::Key);
        assert_eq!(r.link("w").expect("link").encode(), "-R/./w.glb");
        assert_eq!(k.link("w").expect("link").encode(), "-R-key/./w.glb");
        assert_eq!(r.name_of(&r.link("w").expect("link")).as_deref(), Some("w"));
        assert_eq!(k.name_of(&k.link("w").expect("link")).as_deref(), Some("w"));
        assert_eq!(r.name_of(&k.link("w").expect("link")), None);
        let other = crate::parse::parse_query("-R/data/w.glb").expect("parse");
        assert_eq!(r.name_of(&other), None);
    }

    /// node-argument-recipe-form AC-2: the recipe form round-trips through serde.
    #[test]
    fn node_argument_serde_round_trip_recipe() {
        let t = ArgumentType::Node(NodeArgument::new("glb").with_form(NodeLinkForm::Recipe));
        let json = serde_json::to_value(&t).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"node": {"kind": "local", "extension": "glb", "form": "recipe"}})
        );
        let back: ArgumentType = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, t);
        let yaml = serde_yaml::to_string(&t).expect("serialize yaml");
        let back: ArgumentType = serde_yaml::from_str(&yaml).expect("deserialize yaml");
        assert_eq!(back, t);
    }

    /// node-argument-recipe-form AC-1, AC-4: the recipe link, and `name_of` inverts only it.
    #[test]
    fn node_link_builds_recipe_form() {
        let c = NodeArgument::new("glb").with_form(NodeLinkForm::Recipe);
        let r = NodeArgument::new("glb");
        let k = NodeArgument::new("glb").with_form(NodeLinkForm::Key);
        assert_eq!(c.link("w").expect("link").encode(), "-R-recipe/./w.glb");
        assert_eq!(c.name_of(&c.link("w").expect("link")).as_deref(), Some("w"));
        assert_eq!(c.name_of(&r.link("w").expect("link")), None);
        assert_eq!(c.name_of(&k.link("w").expect("link")), None);
        assert_eq!(r.name_of(&c.link("w").expect("link")), None);
        assert!(c.link("a/b").is_err());
    }

    /// recipe-tree AC-17: a node name is one resource name.
    #[test]
    fn node_link_refuses_name_with_slash() {
        let r = NodeArgument::new("glb");
        assert!(r.link("a/b").is_err());
        assert!(r.link("").is_err());
    }

    #[test]
    fn strict_is_omitted_when_false_and_defaults_to_false() {
        let loose = ArgumentGUIInfo::FloatSlider { min: 0.0, max: 1.0, step: 0.1, strict: false };
        let json = serde_json::to_value(&loose).expect("serialize");
        assert!(json["FloatSlider"].get("strict").is_none());
        let back: ArgumentGUIInfo =
            serde_json::from_value(serde_json::json!({"IntegerSlider": {"min": 1, "max": 9, "step": 1}}))
                .expect("deserialize");
        assert_eq!(back, ArgumentGUIInfo::IntegerSlider { min: 1, max: 9, step: 1, strict: false });
        let yaml: ArgumentGUIInfo =
            serde_yaml::from_str("!IntegerRange { min: 0, max: 5 }").expect("yaml");
        assert_eq!(yaml, ArgumentGUIInfo::IntegerRange { min: 0, max: 5, strict: false });
        assert!(!yaml.is_strict());
    }

    #[test]
    fn strict_round_trips_when_true() {
        let strict = ArgumentGUIInfo::FloatSlider { min: 0.0, max: 1.0, step: 0.1, strict: true };
        let json = serde_json::to_value(&strict).expect("serialize");
        assert_eq!(json["FloatSlider"]["strict"], serde_json::json!(true));
        let back: ArgumentGUIInfo = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, strict);
        let yaml = serde_yaml::to_string(&strict).expect("yaml");
        let back: ArgumentGUIInfo = serde_yaml::from_str(&yaml).expect("from yaml");
        assert_eq!(back, strict);
        assert!(back.is_strict());
    }

    #[test]
    fn check_warns_when_min_exceeds_max() {
        let mut metadata = CommandMetadata::new("test");
        let mut arg = ArgumentInfo::argument("n");
        arg.gui_info = ArgumentGUIInfo::IntegerSlider { min: 10, max: 0, step: 1, strict: false };
        metadata.arguments = vec![arg];
        let report = metadata.check();
        assert!(!report.has_errors());
        assert!(report
            .issues()
            .iter()
            .any(|issue| issue.message().contains("minimum exceeds its maximum")));
    }
}
