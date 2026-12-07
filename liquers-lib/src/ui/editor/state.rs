//! The backend-free core of the editors: a working copy of a query, pipeline or key in a
//! [`QueryEditor`] / [`PipelineEditor`], every [`EditorCommand`] applied to it as a validated
//! edit, and the [`EditorTree`] both renderers draw.

use std::sync::Arc;

use liquers_core::accessor::Fingerprint;
use liquers_core::command_metadata::{
    ArgumentGUIInfo, ArgumentInfo, ArgumentType, CommandMetadata, CommandMetadataRegistry,
    VariadicShape,
};
use liquers_core::error::Error;
use liquers_core::parse::{parse_key, parse_query};
use liquers_core::pipeline::{
    ActionEditor, ActionElement, ElementKind, Located, NamespaceImpact, Namespaces, Operand,
    Pipeline, PipelineEditor, QueryEditor, QueryOrPipeline, Read, Source,
};
use liquers_core::query::Query;
use liquers_core::value::ValueInterface;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::catalog::command_catalog;
use super::command::{EditorCommand, EditorEffect, NewElement};
use super::form::StoredForm;
use super::tree::{
    default_text, effective_gui, enum_alternatives, is_numeric, item_type, json_text,
    scale_numeric, shape_components, Browser, Confirmation, DirectoryListing, EditorField,
    EditorNode, EditorTree, FieldValue, NodeContext, NodePath, PathStep, Picker, PresetEntry,
};
use crate::value::Value;
use liquers_core::recipe_tree::TreeEditor;

/// What an editor element edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EditorKind {
    /// A query or pipeline, as a tree beside its text.
    #[default]
    Query,
    /// One action: the one-element pipeline an action accessor gives (AC-8).
    Action,
    /// The first resource of a query or pipeline (AC-7).
    Resource,
    /// A key, as text (AC-15).
    Key,
}

/// What a committed edit does (design `query-update-modes`).
///
/// - `OnDemand`: the edit is kept, pending, until Update (✓ or Enter).
/// - `LivePreview`: the edit is shown as a preview ([`EditorEffect::Preview`]) and kept pending;
///   nothing is written until Update.
/// - `ApplyImmediately`: the edit is written at once ([`EditorEffect::Write`]).
///
/// Its names (`on_demand`, `preview`, `immediate`) are those of the `mode` argument of the `lui`
/// editor and console commands, and of its serialized form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum UpdateMode {
    #[serde(rename = "on_demand")]
    OnDemand,
    #[default]
    #[serde(rename = "preview")]
    LivePreview,
    #[serde(rename = "immediate")]
    ApplyImmediately,
}

impl UpdateMode {
    /// Every mode, in the order the mode control shows them.
    pub const ALL: [UpdateMode; 3] = [
        UpdateMode::OnDemand,
        UpdateMode::LivePreview,
        UpdateMode::ApplyImmediately,
    ];

    /// The mode named `name`: `on_demand`, `preview` or `immediate`.
    pub fn from_name(name: &str) -> Result<UpdateMode, Error> {
        match name {
            "on_demand" => Ok(UpdateMode::OnDemand),
            "preview" => Ok(UpdateMode::LivePreview),
            "immediate" => Ok(UpdateMode::ApplyImmediately),
            other => Err(Error::general_error(format!(
                "unknown update mode '{other}'; use on_demand, preview or immediate"
            ))),
        }
    }

    /// The mode's name, as [`UpdateMode::from_name`] reads it.
    pub fn name(self) -> &'static str {
        match self {
            UpdateMode::OnDemand => "on_demand",
            UpdateMode::LivePreview => "preview",
            UpdateMode::ApplyImmediately => "immediate",
        }
    }

    /// A short label for the mode control.
    pub fn label(self) -> &'static str {
        match self {
            UpdateMode::OnDemand => "On demand",
            UpdateMode::LivePreview => "Live preview",
            UpdateMode::ApplyImmediately => "Apply immediately",
        }
    }

    /// The Phosphor icon of the mode control (AC-22).
    pub fn icon(self) -> &'static str {
        match self {
            UpdateMode::OnDemand => "hand-tap",
            UpdateMode::LivePreview => "eye",
            UpdateMode::ApplyImmediately => "lightning",
        }
    }
}

/// The most edits [`EditorCommand::Undo`] can take back.
const UNDO_LIMIT: usize = 100;

/// The working copy.
#[derive(Debug, Clone)]
enum Edited {
    Query(QueryEditor),
    Pipeline(PipelineEditor),
    Key(String),
}

impl Edited {
    fn editor(&self) -> Result<&PipelineEditor, Error> {
        match self {
            Edited::Query(q) => Ok(q.editor()),
            Edited::Pipeline(p) => Ok(p),
            Edited::Key(_) => Err(Error::general_error("a key has no elements".to_string())),
        }
    }
    fn edit_action(&mut self, at: usize) -> Result<ActionEditor<'_>, Error> {
        match self {
            Edited::Query(q) => q.edit_action(at),
            Edited::Pipeline(p) => p.edit_action(at),
            Edited::Key(_) => Err(Error::general_error("a key has no actions".to_string())),
        }
    }
    fn insert(&mut self, at: usize, element: ElementKind) -> Result<(), Error> {
        let element = Located::new(element);
        match self {
            Edited::Query(q) => q.insert(at, element).map(|_| ()),
            Edited::Pipeline(p) => p.insert(at, element).map(|_| ()),
            Edited::Key(_) => Err(Error::general_error("a key has no elements".to_string())),
        }
    }
    fn replace(&mut self, at: usize, element: ElementKind) -> Result<(), Error> {
        let element = Located::new(element);
        match self {
            Edited::Query(q) => q.replace(at, element).map(|_| ()),
            Edited::Pipeline(p) => p.replace(at, element).map(|_| ()),
            Edited::Key(_) => Err(Error::general_error("a key has no elements".to_string())),
        }
    }
    fn remove(&mut self, at: usize) -> Result<(), Error> {
        match self {
            Edited::Query(q) => q.remove(at).map(|_| ()),
            Edited::Pipeline(p) => p.remove(at).map(|_| ()),
            Edited::Key(_) => Err(Error::general_error("a key has no elements".to_string())),
        }
    }
    fn move_to(&mut self, from: usize, to: usize) -> Result<(), Error> {
        match self {
            Edited::Query(q) => q.move_to(from, to).map(|_| ()),
            Edited::Pipeline(p) => p.move_to(from, to).map(|_| ()),
            Edited::Key(_) => Err(Error::general_error("a key has no elements".to_string())),
        }
    }
    fn set_filename(&mut self, name: Option<&str>) -> Result<(), Error> {
        match self {
            Edited::Query(q) => q.set_filename(name).map(|_| ()),
            Edited::Pipeline(p) => p.set_filename(name).map(|_| ()),
            Edited::Key(_) => Err(Error::general_error("a key has no filename".to_string())),
        }
    }
    fn set_namespaces(
        &mut self,
        at: usize,
        ns: Vec<String>,
        accept: bool,
    ) -> Result<NamespaceImpact, Error> {
        match self {
            Edited::Query(q) => q.set_namespaces(at, ns, accept),
            Edited::Pipeline(p) => p.set_namespaces(at, ns, accept),
            Edited::Key(_) => Err(Error::general_error("a key has no namespaces".to_string())),
        }
    }
    fn len(&self) -> usize {
        self.editor()
            .map(|e| e.pipeline().elements.len())
            .unwrap_or(0)
    }
    /// The text of this level: a query's encoding, a key, or a representable pipeline's query.
    fn text(&self) -> Result<String, Error> {
        match self {
            Edited::Query(q) => Ok(q.query().encode()),
            Edited::Pipeline(p) => Query::try_from(p).map(|q| q.encode()),
            Edited::Key(k) => Ok(k.clone()),
        }
    }
    fn value(&self) -> Value {
        match self {
            Edited::Query(q) => Value::from_query(&q.query()),
            Edited::Pipeline(p) => Value::from_pipeline(p.pipeline().clone()),
            Edited::Key(k) => Value::from(k.clone()),
        }
    }
}

/// Opens the level of a link argument.
fn open_link(text: &str, registry: &Arc<CommandMetadataRegistry>) -> Result<Edited, Error> {
    Ok(Edited::Query(QueryEditor::from_query(
        &parse_query(text)?,
        registry.clone(),
    )?))
}

fn no_node(path: &[PathStep]) -> Error {
    Error::invalid_pipeline(format!("no node at {}", NodePath(path.to_vec()).id()))
}

/// Applies `f` to the level `path` ends in, then writes each nested level back into its link
/// argument. `f` receives the level and the last element index.
fn with_level<R>(
    level: &mut Edited,
    path: &[PathStep],
    registry: &Arc<CommandMetadataRegistry>,
    f: impl FnOnce(&mut Edited, usize) -> Result<R, Error>,
) -> Result<R, Error> {
    match path {
        [PathStep::Element(i)] => f(level, *i),
        [PathStep::Element(i), PathStep::Argument(arg), rest @ ..] => {
            let (item, rest) = match rest {
                [PathStep::Item(k), rest @ ..] => (Some(*k), rest),
                rest => (None, rest),
            };
            if rest.is_empty() {
                return Err(no_node(path));
            }
            let source = level
                .editor()?
                .argument_source(*i, arg.as_str())?
                .ok_or_else(|| no_node(path))?;
            let text = match (item, source) {
                (None, Source::Link(text)) => text,
                (Some(k), Source::Multiple(items)) => match items.get(k) {
                    Some(Source::Link(text)) => text.clone(),
                    Some(_) | None => return Err(no_node(path)),
                },
                (Some(_), _) | (None, _) => return Err(no_node(path)),
            };
            let mut nested = open_link(&text, registry)?;
            let result = with_level(&mut nested, rest, registry, f)?;
            let new_text = nested.text()?;
            let mut action = level.edit_action(*i)?;
            match item {
                None => {
                    action.set_source(arg.as_str(), Source::Link(new_text))?;
                }
                Some(k) => {
                    action.remove_item(arg.as_str(), k)?;
                    action.insert_item(arg.as_str(), k, Source::Link(new_text))?;
                }
            }
            Ok(result)
        }
        _ => Err(no_node(path)),
    }
}

/// A literal typed into a field, as the argument's type reads it.
fn literal(info: &ArgumentInfo, text: &str) -> Json {
    match &info.argument_type {
        ArgumentType::Integer | ArgumentType::IntegerOption => match text.trim().parse::<i64>() {
            Ok(n) => Json::from(n),
            Err(_) => Json::String(text.to_string()),
        },
        ArgumentType::Float | ArgumentType::FloatOption => match text.trim().parse::<f64>() {
            Ok(x) => serde_json::Number::from_f64(x)
                .map(Json::Number)
                .unwrap_or_else(|| Json::String(text.to_string())),
            Err(_) => Json::String(text.to_string()),
        },
        ArgumentType::Boolean | ArgumentType::BooleanOption => match text.trim() {
            "true" | "t" | "yes" | "y" | "1" => Json::Bool(true),
            "false" | "f" | "no" | "n" | "0" => Json::Bool(false),
            _ => Json::String(text.to_string()),
        },
        ArgumentType::String
        | ArgumentType::Enum(_)
        | ArgumentType::GlobalEnum(_)
        | ArgumentType::Any
        | ArgumentType::None
        | ArgumentType::Node(_) => Json::String(text.to_string()),
    }
}

/// The literal of item `at` of a variadic argument: typed by its component for a shaped one.
fn item_literal(info: &ArgumentInfo, at: usize, text: &str) -> Json {
    if info.shape.is_list() {
        return literal(info, text);
    }
    let mut item = info.clone();
    item.argument_type = item_type(info, at);
    literal(&item, text)
}

/// The number of items in one row of a shaped argument. Tuples and dictionaries have rows; a
/// JSON value has them in its dictionary form, which is what a row command on it means.
fn row_arity(info: &ArgumentInfo) -> Result<usize, Error> {
    match &info.shape {
        VariadicShape::Tuples(_) | VariadicShape::Map => Ok(info.shape.arity()),
        VariadicShape::Json => Ok(2),
        VariadicShape::List => Err(Error::general_error(format!(
            "Argument '{}' has no rows: it is a plain list",
            info.name
        ))),
    }
}

/// The header word of a resource element, as the dropdown shows it.
fn header_of(kind: &ElementKind) -> Option<&'static str> {
    match kind {
        ElementKind::Resource { read, .. } => Some(match read {
            Read::Asset => "",
            Read::Directory => "dir",
            Read::StoredDirectory => "sdir",
            Read::Binary | Read::Metadata | Read::Recipe | Read::Stored | Read::StoredMetadata => {
                read.instruction().unwrap_or("")
            }
        }),
        ElementKind::KeyValue(_) => Some("key"),
        ElementKind::Cwd(_) => Some("cwd"),
        ElementKind::Text(_)
        | ElementKind::Action(_)
        | ElementKind::Value(_)
        | ElementKind::Evaluate(_)
        | ElementKind::QueryValue(_)
        | ElementKind::Quote
        | ElementKind::Volatile
        | ElementKind::Pipeline(_) => None,
    }
}

fn operand_text(op: &Operand<String>) -> String {
    match op {
        Operand::Literal(text) => text.clone(),
        Operand::Placeholder(name) => format!("${{{name}}}"),
    }
}

/// The element a header word and a key make (AC-7).
fn resource_element(header: &str, key: &str) -> Result<ElementKind, Error> {
    let key = Operand::Literal(key.to_string());
    match header {
        "" => Ok(ElementKind::Resource {
            resource: key,
            read: Read::Asset,
        }),
        "key" => Ok(ElementKind::KeyValue(key)),
        "cwd" => Ok(ElementKind::Cwd(key)),
        other => match Read::from_instruction(other) {
            Some(read) => Ok(ElementKind::Resource {
                resource: key,
                read,
            }),
            None => Err(Error::invalid_token(other, "a resource header")),
        },
    }
}

fn action_text(a: &ActionElement) -> String {
    let mut out = a.action.clone();
    for p in a.parameters.iter() {
        out.push('-');
        out.push_str(&match &p.item {
            Source::Value(v) => json_text(v),
            Source::Link(q) => format!("~X~{q}~E"),
            Source::Placeholder(_)
            | Source::Pipeline(_)
            | Source::State(_)
            | Source::Multiple(_) => "…".to_string(),
        });
    }
    out
}

fn preset_entries(
    presets: &[liquers_core::command_metadata::CommandPreset],
    current: Option<&str>,
) -> Vec<PresetEntry> {
    presets
        .iter()
        .map(|p| PresetEntry {
            label: if p.label.is_empty() {
                p.action.encode()
            } else {
                p.label.clone()
            },
            description: p.description.clone(),
            active: current.is_some_and(|c| c == p.action.encode()),
        })
        .collect()
}

/// The backend-free core of an editor element. Not serialized: it is rebuilt from the binding.
#[derive(Debug, Clone)]
pub struct EditorState {
    kind: EditorKind,
    registry: Arc<CommandMetadataRegistry>,
    root: Option<Edited>,
    /// The fingerprint of the accessor value the copy was loaded from or last written as.
    fingerprint: Option<Fingerprint>,
    update_mode: UpdateMode,
    pending: bool,
    /// Working copies before each edit, newest last (AC-10).
    undo: Vec<Edited>,
    /// Working copies an Undo took back, newest last.
    redo: Vec<Edited>,
    /// Set by `commit`, so `apply` knows the command edited the copy.
    committed: bool,
    /// The host draws the mode, ✓ and undo controls (the query console).
    host_controls: bool,
    /// The modes the mode control offers.
    update_modes: Vec<UpdateMode>,
    write_in_flight: bool,
    /// The value changed elsewhere while edits were pending: the next write is a conflict.
    remote_changed: bool,
    read_only: bool,
    typed_text: Option<(String, String)>,
    picker: Option<(Option<NodePath>, String)>,
    browser: Option<Browser>,
    confirmation: Option<Confirmation>,
    message: Option<(NodePath, String)>,
    /// The folder of the edited recipe, for Node arguments (design `recipe-tree`).
    node_context: Option<NodeContext>,
    /// The form a query editor writes (design `editor-query-form`).
    stored_form: StoredForm,
    /// The value last loaded was a query, so *keep* writes a query.
    loaded_query: bool,
    tree: EditorTree,
}

impl EditorState {
    /// An empty editor of `kind`; its value arrives with [`Self::on_snapshot`].
    pub fn new(kind: EditorKind, registry: Arc<CommandMetadataRegistry>) -> Self {
        let mut state = EditorState {
            kind,
            registry,
            root: None,
            fingerprint: None,
            update_mode: UpdateMode::ApplyImmediately,
            pending: false,
            undo: Vec::new(),
            redo: Vec::new(),
            committed: false,
            host_controls: false,
            update_modes: UpdateMode::ALL.to_vec(),
            write_in_flight: false,
            remote_changed: false,
            read_only: false,
            typed_text: None,
            picker: None,
            browser: None,
            confirmation: None,
            message: None,
            node_context: None,
            stored_form: StoredForm::Keep,
            loaded_query: false,
            tree: EditorTree::default(),
        };
        state.rebuild();
        state
    }

    /// Sets the folder the edited query belongs to, so Node arguments list its nodes and can be
    /// renamed (design `recipe-tree`, AC-18, AC-25); `None` makes them text boxes again.
    pub fn set_node_context(&mut self, context: Option<NodeContext>) {
        self.node_context = context;
        self.rebuild();
    }

    /// The folder set by [`Self::set_node_context`].
    pub fn node_context(&self) -> Option<&NodeContext> {
        self.node_context.as_ref()
    }

    /// Writes a query editor's value in `form` (builder style; design `editor-query-form`).
    pub fn with_stored_form(mut self, form: StoredForm) -> Self {
        self.set_stored_form(form);
        self
    }

    /// Sets the form a query editor writes, without writing: the next edit is written in it
    /// (AC-6). Under *pipeline* and *auto* the working copy is held as a pipeline, so an edit
    /// that leaves no query form is allowed (AC-5); back under *keep*, a copy loaded as a query
    /// is a query again when it still has a query form.
    pub fn set_stored_form(&mut self, form: StoredForm) {
        self.stored_form = form;
        if self.kind == EditorKind::Query {
            let converted = match &self.root {
                Some(Edited::Query(q)) if form.edits_a_pipeline() => {
                    PipelineEditor::from_query(&q.query(), self.registry.clone())
                        .ok()
                        .map(Edited::Pipeline)
                }
                Some(Edited::Pipeline(p)) if !form.edits_a_pipeline() && self.loaded_query => {
                    Query::try_from(p)
                        .and_then(|q| QueryEditor::from_query(&q, self.registry.clone()))
                        .ok()
                        .map(Edited::Query)
                }
                Some(Edited::Query(_))
                | Some(Edited::Pipeline(_))
                | Some(Edited::Key(_))
                | None => None,
            };
            if let Some(root) = converted {
                self.root = Some(root);
            }
        }
        self.rebuild();
    }

    /// The form a query editor writes.
    pub fn stored_form(&self) -> StoredForm {
        self.stored_form
    }

    /// The value leaving the editor (a write or a preview), in the stored form (AC-1 to AC-4,
    /// AC-11). Editors other than query editors, and *keep*, give the working copy as it is.
    fn output(&self, root: &Edited) -> Value {
        let max_length = match (self.kind, self.stored_form) {
            (EditorKind::Query, StoredForm::Pipeline) => None,
            (EditorKind::Query, StoredForm::Auto { max_length }) => Some(max_length),
            (EditorKind::Query, StoredForm::Keep)
            | (EditorKind::Action | EditorKind::Resource | EditorKind::Key, _) => {
                return root.value()
            }
        };
        let pipeline = match root {
            Edited::Query(q) => {
                let query = q.query();
                if max_length.is_some_and(|max| query.encode().chars().count() <= max) {
                    return root.value();
                }
                match Pipeline::try_from(&query) {
                    Ok(p) => p,
                    Err(_) => return root.value(),
                }
            }
            Edited::Pipeline(p) => p.pipeline().clone(),
            Edited::Key(_) => return root.value(),
        };
        if let Some(max) = max_length {
            if let Ok(query) = pipeline.to_query_with(&self.registry) {
                if query.encode().chars().count() <= max {
                    return Value::from_query(&query);
                }
            }
        }
        Value::from_pipeline(pipeline.typed_with(&self.registry).without_positions())
    }

    /// Sets the update mode without writing. A new state is in `ApplyImmediately`.
    pub fn with_update_mode(mut self, mode: UpdateMode) -> Self {
        self.update_mode = mode;
        self.rebuild();
        self
    }

    /// Limits the modes the mode control offers; the current mode stays as it is.
    pub fn with_update_modes(mut self, modes: &[UpdateMode]) -> Self {
        self.update_modes = modes.to_vec();
        self.rebuild();
        self
    }

    /// Marks the state as hosted: the host draws the mode, ✓ and undo controls (AC-13).
    pub fn with_host_controls(mut self, on: bool) -> Self {
        self.host_controls = on;
        self.rebuild();
        self
    }

    pub fn kind(&self) -> EditorKind {
        self.kind
    }
    pub fn update_mode(&self) -> UpdateMode {
        self.update_mode
    }
    /// An edit can be taken back.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    /// An edit taken back can be re-applied.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn is_pending(&self) -> bool {
        self.pending
    }
    /// The tree to draw.
    pub fn tree(&self) -> &EditorTree {
        &self.tree
    }
    /// The working copy as a value (`None` before the first snapshot).
    pub fn value(&self) -> Option<Value> {
        self.root.as_ref().map(|root| self.output(root))
    }

    /// Makes the editor read-only with a reason (a binding that failed, or cannot be written).
    pub fn set_read_only(&mut self, reason: Option<String>) {
        self.read_only = true;
        if let Some(reason) = reason {
            self.message = Some((NodePath::default(), reason));
        }
        self.rebuild();
    }

    fn load(&self, value: &Value) -> Result<Edited, Error> {
        match self.kind {
            EditorKind::Key => match value.try_into_key() {
                Ok(key) => Ok(Edited::Key(key.encode())),
                Err(_) => Ok(Edited::Key(value.try_into_string()?)),
            },
            EditorKind::Action => Ok(Edited::Pipeline(PipelineEditor::from_pipeline(
                value.try_into_pipeline()?,
                self.registry.clone(),
            )?)),
            EditorKind::Query | EditorKind::Resource => match value.try_into_query() {
                // Under *pipeline* and *auto* a query is edited as a pipeline (AC-5); one the
                // pipeline editor cannot open stays a query.
                Ok(query)
                    if self.kind == EditorKind::Query && self.stored_form.edits_a_pipeline() =>
                {
                    match PipelineEditor::from_query(&query, self.registry.clone()) {
                        Ok(editor) => Ok(Edited::Pipeline(editor)),
                        Err(_) => Ok(Edited::Query(QueryEditor::from_query(
                            &query,
                            self.registry.clone(),
                        )?)),
                    }
                }
                Ok(query) => Ok(Edited::Query(QueryEditor::from_query(
                    &query,
                    self.registry.clone(),
                )?)),
                Err(_) => Ok(Edited::Pipeline(PipelineEditor::from_pipeline(
                    value.try_into_pipeline()?,
                    self.registry.clone(),
                )?)),
            },
        }
    }

    /// The accessor's value, read on start, after a change elsewhere, or on Revert. While edits
    /// are pending, a change elsewhere is not loaded: the next write reports the conflict (AC-9).
    pub fn on_snapshot(
        &mut self,
        value: &Value,
        fingerprint: Option<Fingerprint>,
    ) -> Result<(), Error> {
        if self.root.is_some() && fingerprint.is_some() && fingerprint == self.fingerprint {
            return Ok(());
        }
        if self.pending || self.write_in_flight {
            self.remote_changed = true;
            self.message = Some((
                NodePath::default(),
                "The value was changed elsewhere; Update reports a conflict, Revert loads it."
                    .to_string(),
            ));
            self.rebuild();
            return Ok(());
        }
        let loaded = self.load(value);
        match loaded {
            Ok(root) => {
                self.loaded_query = value.try_into_query().is_ok();
                self.root = Some(root);
                self.fingerprint = fingerprint;
                self.typed_text = None;
                self.remote_changed = false;
                self.rebuild();
                Ok(())
            }
            Err(e) => {
                self.root = None;
                self.read_only = true;
                self.message = Some((NodePath::default(), e.to_string()));
                self.rebuild();
                Err(e)
            }
        }
    }

    /// The result of a write: the new fingerprint. Edits made meanwhile are written next.
    pub fn on_written(&mut self, fingerprint: Fingerprint) -> EditorEffect {
        self.write_in_flight = false;
        self.fingerprint = Some(fingerprint);
        let effect = match self.update_mode {
            UpdateMode::ApplyImmediately if self.pending => self.write(),
            // The applied value is shown again; edits made meanwhile are previewed.
            UpdateMode::LivePreview => match (&self.root, self.pending) {
                (Some(root), true) => EditorEffect::Preview(self.output(root)),
                (Some(_), false) | (None, _) => EditorEffect::ClearPreview,
            },
            UpdateMode::ApplyImmediately | UpdateMode::OnDemand => EditorEffect::None,
        };
        self.rebuild();
        effect
    }

    /// A write was refused because the value changed meanwhile (AC-9): the live value is loaded
    /// and the user is told; nothing is lost silently, since the refused copy is reported.
    pub fn on_conflict(&mut self, live: &Value, fingerprint: Option<Fingerprint>) {
        self.write_in_flight = false;
        self.pending = false;
        self.remote_changed = false;
        let lost = self
            .root
            .as_ref()
            .and_then(|r| r.text().ok())
            .unwrap_or_default();
        let _ = self.on_snapshot(live, fingerprint);
        self.message = Some((
            NodePath::default(),
            format!("Conflict: the value was changed elsewhere and has been reloaded. Your version was: {lost}"),
        ));
        self.rebuild();
    }

    /// A write failed for another reason: the edits stay pending.
    pub fn on_write_failed(&mut self, error: &Error) {
        self.write_in_flight = false;
        self.pending = true;
        self.message = Some((NodePath::default(), error.to_string()));
        self.rebuild();
    }

    /// A directory listing for the open file selector (AC-14).
    pub fn on_directory(&mut self, listing: DirectoryListing) {
        if let Some(browser) = &mut self.browser {
            browser.listing = Some(listing);
        }
        self.rebuild();
    }

    fn write(&mut self) -> EditorEffect {
        match &self.root {
            Some(root) if !self.read_only && !self.write_in_flight => {
                self.write_in_flight = true;
                self.pending = false;
                EditorEffect::Write {
                    value: self.output(root),
                    expected: self.fingerprint,
                }
            }
            Some(_) | None => EditorEffect::None,
        }
    }

    /// An edit of the copy was made: write it (Apply immediately), preview it (Live preview) or
    /// keep it pending (On demand).
    fn commit(&mut self) -> EditorEffect {
        self.pending = true;
        self.committed = true;
        match self.update_mode {
            UpdateMode::ApplyImmediately => self.write(),
            UpdateMode::LivePreview => match &self.root {
                Some(root) => EditorEffect::Preview(self.output(root)),
                None => EditorEffect::None,
            },
            UpdateMode::OnDemand => EditorEffect::None,
        }
    }

    /// Applies one command. A refused edit returns the error, shown at its node, and changes
    /// nothing (AC-5).
    pub fn apply(&mut self, command: EditorCommand) -> Result<EditorEffect, Error> {
        let backup = self.root.clone();
        let path = command_path(&command);
        let history = !matches!(command, EditorCommand::Undo | EditorCommand::Redo);
        self.committed = false;
        let result = self.apply_inner(command);
        match &result {
            Ok(_) => {
                if self.committed && history {
                    if let Some(before) = backup {
                        self.undo.push(before);
                        if self.undo.len() > UNDO_LIMIT {
                            self.undo.remove(0);
                        }
                        self.redo.clear();
                    }
                }
                if !matches!(self.message, Some((_, ref m)) if m.starts_with("Conflict") || m.contains("changed elsewhere"))
                {
                    self.message = None;
                }
            }
            Err(e) => {
                self.root = backup;
                self.message = Some((path, e.to_string()));
            }
        }
        self.rebuild();
        result
    }

    fn root_mut(&mut self) -> Result<&mut Edited, Error> {
        if self.read_only {
            return Err(Error::general_error("the editor is read-only".to_string()));
        }
        self.root
            .as_mut()
            .ok_or_else(|| Error::general_error("nothing to edit yet".to_string()))
    }

    fn at_level<R>(
        &mut self,
        path: &NodePath,
        f: impl FnOnce(&mut Edited, usize) -> Result<R, Error>,
    ) -> Result<R, Error> {
        let registry = self.registry.clone();
        let root = self.root_mut()?;
        with_level(root, &path.0, &registry, f)
    }

    fn edit_argument(
        &mut self,
        path: &NodePath,
        f: impl FnOnce(&mut ActionEditor<'_>, &ArgumentInfo) -> Result<(), Error>,
        arg: &str,
    ) -> Result<EditorEffect, Error> {
        let arg = arg.to_string();
        self.at_level(path, |level, at| {
            let info = level.editor()?.argument_info(at, arg.as_str())?.clone();
            let mut action = level.edit_action(at)?;
            f(&mut action, &info)
        })?;
        Ok(self.commit())
    }

    /// The literal keys of a dictionary argument, as written now.
    fn item_keys(&self, path: &NodePath, arg: &str) -> Result<Vec<String>, Error> {
        let root = self.root.as_ref().ok_or_else(|| no_node(&path.0))?;
        let mut level = root.clone();
        let registry = self.registry.clone();
        let source = with_level(&mut level, &path.0, &registry, |l, at| {
            l.editor()?.argument_source(at, arg)
        })?;
        let items = match source {
            Some(Source::Multiple(items)) => items,
            Some(Source::Value(Json::Array(values))) => {
                values.into_iter().map(Source::Value).collect()
            }
            Some(other) => vec![other],
            None => Vec::new(),
        };
        Ok(items
            .iter()
            .step_by(2)
            .filter_map(|item| match item {
                Source::Value(value) => Some(json_text(value)),
                Source::Link(_)
                | Source::Pipeline(_)
                | Source::Placeholder(_)
                | Source::State(_)
                | Source::Multiple(_) => None,
            })
            .collect())
    }

    fn metadata_at(&self, path: &NodePath) -> Result<CommandMetadata, Error> {
        let root = self.root.as_ref().ok_or_else(|| no_node(&path.0))?;
        let mut level = root.clone();
        let registry = self.registry.clone();
        with_level(&mut level, &path.0, &registry, |l, at| {
            l.editor()?.command_metadata(at).cloned()
        })
    }

    fn apply_inner(&mut self, command: EditorCommand) -> Result<EditorEffect, Error> {
        match command {
            EditorCommand::SetText(text) => self.set_text(text),
            EditorCommand::SetField { path, arg, text } => self.edit_argument(
                &path,
                |a, info| {
                    a.set_source(info.name.as_str(), Source::Value(literal(info, &text)))?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::SetItem {
                path,
                arg,
                at,
                text,
            } => self.edit_argument(
                &path,
                |a, info| {
                    a.remove_item(info.name.as_str(), at)?;
                    a.insert_item(
                        info.name.as_str(),
                        at,
                        Source::Value(item_literal(info, at, &text)),
                    )?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::SetLink { path, arg, query } => {
                parse_query(&query)?;
                self.edit_argument(
                    &path,
                    |a, info| {
                        a.set_source(info.name.as_str(), Source::Link(query))?;
                        Ok(())
                    },
                    &arg,
                )
            }
            EditorCommand::ToLink { path, arg } => self.edit_argument(
                &path,
                |a, info| {
                    a.set_source(info.name.as_str(), Source::Link("-R/new".to_string()))?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::ToValue { path, arg } => self.edit_argument(
                &path,
                |a, info| {
                    a.reset(info.name.as_str())?;
                    if let Some(default) = Source::from_parameter_value(&info.default) {
                        match default {
                            Source::Link(_) | Source::Pipeline(_) => {}
                            Source::Value(_)
                            | Source::Placeholder(_)
                            | Source::State(_)
                            | Source::Multiple(_) => {
                                a.set_source(info.name.as_str(), default)?;
                            }
                        }
                    }
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::Reset { path, arg } => self.edit_argument(
                &path,
                |a, info| {
                    a.reset(info.name.as_str())?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::InsertItem {
                path,
                arg,
                at,
                text,
            } => self.edit_argument(
                &path,
                |a, info| {
                    a.insert_item(
                        info.name.as_str(),
                        at,
                        Source::Value(item_literal(info, at, &text)),
                    )?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::InsertRow {
                path,
                arg,
                at,
                texts,
            } => {
                let keys = self.item_keys(&path, &arg)?;
                self.edit_argument(
                    &path,
                    |a, info| {
                        let arity = row_arity(info)?;
                        if texts.len() != arity {
                            return Err(Error::general_error(format!(
                                "An element of '{}' has {arity} values, {} given",
                                info.name,
                                texts.len()
                            )));
                        }
                        if info.shape == VariadicShape::Map || info.shape == VariadicShape::Json {
                            let key = texts.first().map(String::as_str).unwrap_or_default();
                            if key.is_empty() {
                                return Err(Error::general_error(format!(
                                    "A key of '{}' cannot be empty",
                                    info.name
                                )));
                            }
                            if keys.iter().any(|k| k == key) {
                                return Err(Error::general_error(format!(
                                    "'{}' already has the key '{key}'",
                                    info.name
                                )));
                            }
                        }
                        for (c, text) in texts.iter().enumerate() {
                            let item = at * arity + c;
                            a.insert_item(
                                info.name.as_str(),
                                item,
                                Source::Value(item_literal(info, item, text)),
                            )?;
                        }
                        Ok(())
                    },
                    &arg,
                )
            }
            EditorCommand::RemoveRow { path, arg, at } => self.edit_argument(
                &path,
                |a, info| {
                    let arity = row_arity(info)?;
                    for _ in 0..arity {
                        a.remove_item(info.name.as_str(), at * arity)?;
                    }
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::MoveRow {
                path,
                arg,
                from,
                to,
            } => self.edit_argument(
                &path,
                |a, info| {
                    let arity = row_arity(info)?;
                    for c in 0..arity {
                        // Forwards, the row's first item goes behind the target row each time;
                        // backwards, each item goes to its own place in front of it.
                        if from < to {
                            a.move_item(info.name.as_str(), from * arity, to * arity + arity - 1)?;
                        } else {
                            a.move_item(info.name.as_str(), from * arity + c, to * arity + c)?;
                        }
                    }
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::SetItems { path, arg, texts } => self.edit_argument(
                &path,
                |a, info| {
                    let arity = match &info.shape {
                        VariadicShape::Tuples(_) | VariadicShape::Map => info.shape.arity(),
                        VariadicShape::List | VariadicShape::Json => 1,
                    };
                    if texts.len() % arity != 0 {
                        return Err(Error::general_error(format!(
                            "'{}' takes elements of {arity} values, {} given",
                            info.name,
                            texts.len()
                        )));
                    }
                    a.reset(info.name.as_str())?;
                    for (item, text) in texts.iter().enumerate() {
                        a.insert_item(
                            info.name.as_str(),
                            item,
                            Source::Value(item_literal(info, item, text)),
                        )?;
                    }
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::RemoveItem { path, arg, at } => self.edit_argument(
                &path,
                |a, info| {
                    a.remove_item(info.name.as_str(), at)?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::MoveItem {
                path,
                arg,
                from,
                to,
            } => self.edit_argument(
                &path,
                |a, info| {
                    a.move_item(info.name.as_str(), from, to)?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::Insert { path, element } => {
                let element = self.new_element(element)?;
                self.at_level(&path, |level, at| level.insert(at, element))?;
                Ok(self.commit())
            }
            EditorCommand::Append(element) => {
                let element = self.new_element(element)?;
                let root = self.root_mut()?;
                let at = root.len();
                root.insert(at, element)?;
                Ok(self.commit())
            }
            EditorCommand::Remove { path } => {
                self.at_level(&path, |level, at| level.remove(at))?;
                Ok(self.commit())
            }
            EditorCommand::Move { path, to } => {
                self.at_level(&path, |level, at| level.move_to(at, to))?;
                Ok(self.commit())
            }
            EditorCommand::SetNamespaces { path, namespaces } => {
                let ns = namespaces.clone();
                let impact =
                    self.at_level(&path, |level, at| level.set_namespaces(at, ns, false))?;
                match impact {
                    NamespaceImpact::Same => Ok(self.commit()),
                    NamespaceImpact::Changed(changes) => {
                        self.confirmation = Some(Confirmation {
                            path,
                            namespaces,
                            changes: changes
                                .iter()
                                .map(|c| {
                                    format!(
                                        "{} resolves to {} instead of {}",
                                        c.before.name, c.after, c.before
                                    )
                                })
                                .collect(),
                        });
                        Ok(EditorEffect::None)
                    }
                    NamespaceImpact::Invalid(e) => Err(e),
                }
            }
            EditorCommand::ConfirmNamespaces => match self.confirmation.take() {
                Some(c) => {
                    self.at_level(&c.path, |level, at| {
                        level.set_namespaces(at, c.namespaces, true)
                    })?;
                    Ok(self.commit())
                }
                None => Ok(EditorEffect::None),
            },
            EditorCommand::CancelNamespaces => {
                self.confirmation = None;
                Ok(EditorEffect::None)
            }
            EditorCommand::ApplyPreset { path, index } => {
                let md = self.metadata_at(&path)?;
                let preset = md
                    .presets
                    .get(index)
                    .cloned()
                    .ok_or_else(|| no_node(&path.0))?;
                self.at_level(&path, |level, at| {
                    let ns = preset_ns(&preset.ns, level, at);
                    let element = ActionElement::from_action_request(&preset.action, ns);
                    level.replace(at, ElementKind::Action(element))
                })?;
                Ok(self.commit())
            }
            EditorCommand::ApplyNext { path, index } => {
                let md = self.metadata_at(&path)?;
                let preset = md
                    .next
                    .get(index)
                    .cloned()
                    .ok_or_else(|| no_node(&path.0))?;
                self.at_level(&path, |level, at| {
                    let ns = preset_ns(&preset.ns, level, at);
                    let element = ActionElement::from_action_request(&preset.action, ns);
                    level.insert(at + 1, ElementKind::Action(element))
                })?;
                Ok(self.commit())
            }
            EditorCommand::ApplyArgumentPreset { path, arg, index } => self.edit_argument(
                &path,
                |a, info| {
                    let preset = info.presets.get(index).ok_or_else(|| {
                        Error::invalid_argument(
                            "preset",
                            &info.name,
                            &format!("has no preset {index}"),
                        )
                    })?;
                    let source = Source::from_parameter_value(preset.value()).ok_or_else(|| {
                        Error::invalid_argument("preset", &info.name, "the preset has no value")
                    })?;
                    a.set_source(info.name.as_str(), source)?;
                    Ok(())
                },
                &arg,
            ),
            EditorCommand::SetHeader { path, header } => {
                if self.kind == EditorKind::Key {
                    return Err(Error::general_error(
                        "a key editor has no header".to_string(),
                    ));
                }
                self.at_level(&path, |level, at| {
                    let current = &level
                        .editor()?
                        .pipeline()
                        .elements
                        .get(at)
                        .ok_or_else(|| no_node(&[]))?
                        .item;
                    let key = match current {
                        ElementKind::Resource { resource, .. } => operand_text(resource),
                        ElementKind::KeyValue(op) | ElementKind::Cwd(op) => operand_text(op),
                        ElementKind::Text(_)
                        | ElementKind::Action(_)
                        | ElementKind::Value(_)
                        | ElementKind::Evaluate(_)
                        | ElementKind::QueryValue(_)
                        | ElementKind::Quote
                        | ElementKind::Volatile
                        | ElementKind::Pipeline(_) => {
                            return Err(Error::invalid_pipeline("the element is not a resource"))
                        }
                    };
                    level.replace(at, resource_element(&header, &key)?)
                })?;
                Ok(self.commit())
            }
            EditorCommand::SetKey { path, key } => {
                let key = key.trim().trim_start_matches('/').to_string();
                parse_key(&key)?;
                self.browser = None;
                if self.kind == EditorKind::Key {
                    *self.root_mut()? = Edited::Key(key);
                    return Ok(self.commit());
                }
                self.at_level(&path, |level, at| {
                    let current = level
                        .editor()?
                        .pipeline()
                        .elements
                        .get(at)
                        .ok_or_else(|| no_node(&[]))?
                        .item
                        .clone();
                    let header = header_of(&current)
                        .ok_or_else(|| Error::invalid_pipeline("the element is not a resource"))?;
                    level.replace(at, resource_element(header, &key)?)
                })?;
                Ok(self.commit())
            }
            EditorCommand::Browse { path, folder } => {
                let folder = folder.trim().trim_matches('/').to_string();
                parse_key(&folder)?;
                self.browser = Some(Browser {
                    path,
                    listing: None,
                });
                Ok(EditorEffect::ListDirectory(folder))
            }
            EditorCommand::CloseBrowser => {
                self.browser = None;
                Ok(EditorEffect::None)
            }
            EditorCommand::SearchCommands { insert_at, filter } => {
                self.picker = Some((insert_at, filter));
                Ok(EditorEffect::None)
            }
            EditorCommand::PickCommand(key) => {
                let (insert_at, _) = self.picker.take().unwrap_or((None, String::new()));
                let command = EditorCommand::Insert {
                    path: insert_at.clone().unwrap_or_default(),
                    element: NewElement::Action(key.clone()),
                };
                match insert_at {
                    Some(_) => self.apply_inner(command),
                    None => self.apply_inner(EditorCommand::Append(NewElement::Action(key))),
                }
            }
            EditorCommand::ClosePicker => {
                self.picker = None;
                Ok(EditorEffect::None)
            }
            EditorCommand::SetFilename(name) => {
                let name = name.trim().to_string();
                self.root_mut()?.set_filename(if name.is_empty() {
                    None
                } else {
                    Some(name.as_str())
                })?;
                Ok(self.commit())
            }
            EditorCommand::FilenameFrom { path } => {
                let md = self.metadata_at(&path)?;
                if md.filename.is_empty() {
                    return Err(Error::general_error(format!(
                        "{} declares no filename",
                        md.name
                    )));
                }
                self.root_mut()?.set_filename(Some(md.filename.as_str()))?;
                Ok(self.commit())
            }
            EditorCommand::DefaultFilename => {
                let name = self
                    .last_action_metadata()
                    .map(|md| md.filename)
                    .filter(|f| !f.is_empty())
                    .ok_or_else(|| {
                        Error::general_error("the last command declares no filename".to_string())
                    })?;
                self.root_mut()?.set_filename(Some(name.as_str()))?;
                Ok(self.commit())
            }
            EditorCommand::SetNumeric { index, value, max } => {
                let at = self
                    .numeric_target()
                    .ok_or_else(|| Error::general_error("no action to control".to_string()))?;
                let md = self.metadata_at(&NodePath::element(at))?;
                let info = md
                    .arguments
                    .iter()
                    .filter(|a| visible(a) && is_numeric(a))
                    .nth(index)
                    .cloned()
                    .ok_or_else(|| {
                        Error::general_error(format!("the action has no numeric argument {index}"))
                    })?;
                let json = scale_numeric(&info, value, max)?;
                self.edit_argument(
                    &NodePath::element(at),
                    |a, info| {
                        a.set_source(info.name.as_str(), Source::Value(json))?;
                        Ok(())
                    },
                    &info.name,
                )
            }
            EditorCommand::Update => {
                if self.pending {
                    Ok(self.write())
                } else {
                    Ok(EditorEffect::None)
                }
            }
            EditorCommand::Revert => {
                if self.update_mode == UpdateMode::LivePreview && self.pending {
                    // The runner reloads the accessor; the host drops the preview first.
                    self.pending = false;
                    self.remote_changed = false;
                    self.typed_text = None;
                    self.fingerprint = None;
                    self.message = None;
                    return Ok(EditorEffect::ClearPreview);
                }
                self.pending = false;
                self.remote_changed = false;
                self.typed_text = None;
                self.fingerprint = None;
                self.message = None;
                Ok(EditorEffect::Reload)
            }
            EditorCommand::SetUpdateMode(mode) => {
                let was = self.update_mode;
                self.update_mode = mode;
                match (mode, self.pending) {
                    (UpdateMode::ApplyImmediately, true) => Ok(self.write()),
                    (UpdateMode::LivePreview, true) => Ok(self
                        .root
                        .as_ref()
                        .map(|r| EditorEffect::Preview(self.output(r)))
                        .unwrap_or(EditorEffect::None)),
                    (UpdateMode::OnDemand, _)
                    | (UpdateMode::LivePreview, false)
                    | (UpdateMode::ApplyImmediately, false) => {
                        Ok(if was == UpdateMode::LivePreview {
                            EditorEffect::ClearPreview
                        } else {
                            EditorEffect::None
                        })
                    }
                }
            }
            // With nothing to take back these are not errors: a key may still arrive.
            EditorCommand::Undo => {
                self.root_mut()?;
                match self.undo.pop() {
                    Some(previous) => {
                        if let Some(current) = self.root.replace(previous) {
                            self.redo.push(current);
                        }
                        self.typed_text = None;
                        Ok(self.commit())
                    }
                    None => Ok(EditorEffect::None),
                }
            }
            EditorCommand::Redo => {
                self.root_mut()?;
                match self.redo.pop() {
                    Some(next) => {
                        if let Some(current) = self.root.replace(next) {
                            self.undo.push(current);
                        }
                        self.typed_text = None;
                        Ok(self.commit())
                    }
                    None => Ok(EditorEffect::None),
                }
            }
            EditorCommand::RenameNode { from, to } => {
                let context = self.node_context.as_mut().ok_or_else(|| {
                    Error::general_error(
                        "renaming a node needs the recipes of its folder".to_string(),
                    )
                })?;
                let mut editor = TreeEditor::new(
                    context.recipes.clone(),
                    context.listing.clone(),
                    self.registry.clone(),
                )?;
                editor.rename(&from, &to)?;
                // Shown at once; the runner writes the document and the edited query follows.
                context.recipes = editor.recipes().clone();
                if let Some(listing) = context.listing.as_mut() {
                    for rename in editor.pending_data_renames() {
                        for name in listing.iter_mut() {
                            if *name == rename.from {
                                *name = rename.to.clone();
                            }
                        }
                    }
                }
                Ok(EditorEffect::RenameData {
                    folder: context.folder.clone(),
                    editor: Box::new(editor),
                })
            }
        }
    }

    fn set_text(&mut self, text: String) -> Result<EditorEffect, Error> {
        match self.kind {
            EditorKind::Query => {}
            EditorKind::Action | EditorKind::Resource | EditorKind::Key => {
                return Err(Error::general_error(
                    "the text is read-only here".to_string(),
                ))
            }
        }
        let parsed = parse_query(&text).and_then(|q| match self.root {
            Some(Edited::Pipeline(_)) => {
                PipelineEditor::from_pipeline(Pipeline::try_from(&q)?, self.registry.clone())
                    .map(Edited::Pipeline)
            }
            Some(Edited::Query(_)) | Some(Edited::Key(_)) | None => {
                QueryEditor::from_query(&q, self.registry.clone()).map(Edited::Query)
            }
        });
        match parsed {
            Ok(root) => {
                self.root_mut()?;
                self.root = Some(root);
                self.typed_text = None;
                Ok(self.commit())
            }
            Err(e) => {
                self.typed_text = Some((text, e.to_string()));
                Ok(EditorEffect::None)
            }
        }
    }

    fn new_element(&self, element: NewElement) -> Result<ElementKind, Error> {
        Ok(match element {
            NewElement::Action(key) => {
                let ns = match key.namespace.as_str() {
                    "" | "root" => None,
                    n => Some(Namespaces::from(n)),
                };
                ElementKind::Action(ActionElement {
                    action: key.name.clone(),
                    ns,
                    parameters: vec![],
                    arguments: Default::default(),
                })
            }
            NewElement::Resource(key) => {
                parse_key(&key)?;
                resource_element("", &key)?
            }
            NewElement::Quote => ElementKind::Quote,
            NewElement::Volatile => ElementKind::Volatile,
        })
    }

    fn last_action_index(&self) -> Option<usize> {
        let editor = self.root.as_ref()?.editor().ok()?;
        editor
            .pipeline()
            .elements
            .iter()
            .rposition(|e| matches!(e.item, ElementKind::Action(_)))
    }

    fn last_action_metadata(&self) -> Option<CommandMetadata> {
        let at = self.last_action_index()?;
        self.root
            .as_ref()?
            .editor()
            .ok()?
            .command_metadata(at)
            .ok()
            .cloned()
    }

    /// The action a controller drives (AC-13): the one edited by an action editor, the last one
    /// otherwise.
    fn numeric_target(&self) -> Option<usize> {
        self.last_action_index()
    }

    // -----------------------------------------------------------------------------------------
    // The tree
    // -----------------------------------------------------------------------------------------

    fn rebuild(&mut self) {
        let mut tree = EditorTree {
            update_mode: self.update_mode,
            update_modes: self.update_modes.clone(),
            can_undo: !self.undo.is_empty(),
            can_redo: !self.redo.is_empty(),
            host_controls: self.host_controls,
            pending: self.pending,
            read_only: self.read_only,
            message: self.message.clone(),
            browser: self.browser.clone(),
            confirmation: self.confirmation.clone(),
            has_filename: self.kind == EditorKind::Query,
            ..EditorTree::default()
        };
        if let Some(root) = &self.root {
            match root.text() {
                Ok(text) => {
                    tree.text = text;
                    tree.text_editable = self.kind == EditorKind::Query && !self.read_only;
                }
                Err(e) => {
                    tree.text = String::new();
                    tree.text_note = Some(format!("The pipeline has no query form: {}", e.message));
                }
            }
            match root {
                Edited::Key(key) => {
                    tree.nodes = vec![EditorNode::Resource {
                        path: NodePath::default(),
                        header: None,
                        key: key.clone(),
                        note: None,
                    }]
                }
                Edited::Query(_) | Edited::Pipeline(_) => {
                    if let Ok(editor) = root.editor() {
                        let nodes = build_nodes(editor, &NodePath::default(), &self.registry);
                        tree.nodes = match self.kind {
                            EditorKind::Resource => nodes
                                .into_iter()
                                .filter(|n| matches!(n, EditorNode::Resource { .. }))
                                .take(1)
                                .collect(),
                            EditorKind::Query | EditorKind::Action | EditorKind::Key => nodes,
                        };
                        tree.filename = editor.pipeline().filename.clone().unwrap_or_default();
                        if self.kind == EditorKind::Query {
                            tree.spans = super::spans::spans_of(
                                &tree.text,
                                editor,
                                &NodePath::default(),
                                0,
                                &self.registry,
                            );
                        }
                    }
                    tree.filename_default = self
                        .last_action_metadata()
                        .map(|md| md.filename)
                        .filter(|f| !f.is_empty());
                }
            }
        } else if self.registry.commands.is_empty() {
            tree.text_note = Some("no command registry".to_string());
        }
        if let Some((text, error)) = &self.typed_text {
            tree.text = text.clone();
            tree.text_note = Some(error.clone());
            tree.stale = true;
            tree.spans.clear();
        }
        tree.show_realm = {
            let mut realms = self.registry.commands.iter().map(|c| c.realm.as_str());
            match realms.next() {
                Some(first) => realms.any(|r| r != first),
                None => false,
            }
        };
        if let Some((insert_at, filter)) = &self.picker {
            let realm = self
                .root
                .as_ref()
                .and_then(|r| r.editor().ok())
                .map(|e| e.pipeline().realm.clone())
                .unwrap_or_default();
            tree.picker = Some(Picker {
                insert_at: insert_at.clone(),
                filter: filter.clone(),
                catalog: command_catalog(&self.registry, &realm, filter),
            });
        }
        if let Some(context) = &self.node_context {
            fill_node_choices(&mut tree.nodes, context, &self.registry);
        }
        self.tree = tree;
    }
}

fn preset_ns(preset_ns: &str, level: &Edited, at: usize) -> Option<Namespaces> {
    if !preset_ns.is_empty() {
        return Some(Namespaces::from(preset_ns));
    }
    match level
        .editor()
        .ok()?
        .pipeline()
        .elements
        .get(at)
        .map(|e| &e.item)
    {
        Some(ElementKind::Action(a)) => a.ns.clone(),
        Some(_) | None => None,
    }
}

fn visible(info: &ArgumentInfo) -> bool {
    !info.injected && effective_gui(info) != ArgumentGUIInfo::Hide
}

fn command_path(command: &EditorCommand) -> NodePath {
    match command {
        EditorCommand::SetField { path, .. }
        | EditorCommand::SetItem { path, .. }
        | EditorCommand::SetLink { path, .. }
        | EditorCommand::ToLink { path, .. }
        | EditorCommand::ToValue { path, .. }
        | EditorCommand::Reset { path, .. }
        | EditorCommand::InsertItem { path, .. }
        | EditorCommand::RemoveItem { path, .. }
        | EditorCommand::MoveItem { path, .. }
        | EditorCommand::InsertRow { path, .. }
        | EditorCommand::RemoveRow { path, .. }
        | EditorCommand::MoveRow { path, .. }
        | EditorCommand::SetItems { path, .. }
        | EditorCommand::Insert { path, .. }
        | EditorCommand::Remove { path }
        | EditorCommand::Move { path, .. }
        | EditorCommand::SetNamespaces { path, .. }
        | EditorCommand::ApplyPreset { path, .. }
        | EditorCommand::ApplyNext { path, .. }
        | EditorCommand::ApplyArgumentPreset { path, .. }
        | EditorCommand::SetHeader { path, .. }
        | EditorCommand::SetKey { path, .. }
        | EditorCommand::Browse { path, .. }
        | EditorCommand::FilenameFrom { path } => path.clone(),
        EditorCommand::SetText(_)
        | EditorCommand::Append(_)
        | EditorCommand::ConfirmNamespaces
        | EditorCommand::CancelNamespaces
        | EditorCommand::CloseBrowser
        | EditorCommand::SearchCommands { .. }
        | EditorCommand::PickCommand(_)
        | EditorCommand::ClosePicker
        | EditorCommand::SetFilename(_)
        | EditorCommand::DefaultFilename
        | EditorCommand::SetNumeric { .. }
        | EditorCommand::Update
        | EditorCommand::Revert
        | EditorCommand::SetUpdateMode(_)
        | EditorCommand::Undo
        | EditorCommand::Redo
        | EditorCommand::RenameNode { .. } => NodePath::default(),
    }
}

/// Lists the nodes of `context` in every Node field of `nodes`, links included.
fn fill_node_choices(
    nodes: &mut [EditorNode],
    context: &NodeContext,
    registry: &Arc<CommandMetadataRegistry>,
) {
    let editor = match TreeEditor::new(
        context.recipes.clone(),
        context.listing.clone(),
        registry.clone(),
    ) {
        Ok(editor) => editor,
        Err(_) => return,
    };
    fn walk(nodes: &mut [EditorNode], editor: &TreeEditor) {
        for node in nodes.iter_mut() {
            match node {
                EditorNode::Action { fields, .. } => {
                    for field in fields.iter_mut() {
                        if let Some(ext) = &field.node_extension {
                            field.node_choices = editor.node_choices(ext);
                        }
                        if let FieldValue::Link { nodes, .. } = &mut field.value {
                            walk(nodes, editor);
                        }
                    }
                }
                EditorNode::Nested { nodes, .. } => walk(nodes, editor),
                EditorNode::Resource { .. }
                | EditorNode::Namespaces { .. }
                | EditorNode::Directive { .. }
                | EditorNode::Value { .. }
                | EditorNode::Opaque { .. } => {}
            }
        }
    }
    walk(nodes, &editor);
}

/// The nodes of one level.
fn build_nodes(
    editor: &PipelineEditor,
    prefix: &NodePath,
    registry: &Arc<CommandMetadataRegistry>,
) -> Vec<EditorNode> {
    let mut nodes = Vec::new();
    for (i, element) in editor.pipeline().elements.iter().enumerate() {
        let path = prefix.then(PathStep::Element(i));
        match &element.item {
            ElementKind::Resource { resource, .. } => nodes.push(EditorNode::Resource {
                path,
                header: header_of(&element.item).map(str::to_string),
                key: operand_text(resource),
                note: None,
            }),
            ElementKind::KeyValue(op) => nodes.push(EditorNode::Resource {
                path,
                header: Some("key".to_string()),
                key: operand_text(op),
                note: Some("passes the key itself; nothing is read".to_string()),
            }),
            ElementKind::Cwd(op) => nodes.push(EditorNode::Resource {
                path,
                header: Some("cwd".to_string()),
                key: operand_text(op),
                note: Some("sets the working directory; nothing is read".to_string()),
            }),
            ElementKind::Action(a) => {
                if let Some(ns) = &a.ns {
                    let first = editor
                        .namespace_run(i)
                        .map(|r| r.start == i)
                        .unwrap_or(true);
                    if first {
                        nodes.push(EditorNode::Namespaces {
                            path: path.clone(),
                            list: ns.0.clone(),
                            unused: editor.unused_namespaces(i).unwrap_or_default(),
                        });
                    }
                }
                match editor.command_metadata(i) {
                    Ok(md) => nodes.push(action_node(editor, i, a, md, path, registry)),
                    Err(e) => nodes.push(EditorNode::Opaque {
                        path,
                        text: action_text(a),
                        reason: e.message.clone(),
                    }),
                }
            }
            ElementKind::Quote => nodes.push(EditorNode::Directive {
                path,
                name: "q".to_string(),
            }),
            ElementKind::Volatile => nodes.push(EditorNode::Directive {
                path,
                name: "v".to_string(),
            }),
            ElementKind::Value(Operand::Literal(v)) => nodes.push(EditorNode::Value {
                path,
                json: v.to_string(),
            }),
            ElementKind::Value(Operand::Placeholder(name)) => nodes.push(EditorNode::Opaque {
                path,
                text: format!("${{{name}}}"),
                reason: "a placeholder of a command definition".to_string(),
            }),
            ElementKind::Text(text) => nodes.push(EditorNode::Opaque {
                path,
                text: text.clone(),
                reason: "query text inside a pipeline".to_string(),
            }),
            ElementKind::Evaluate(op) | ElementKind::QueryValue(op) => {
                nodes.push(EditorNode::Opaque {
                    path,
                    text: match op {
                        Operand::Literal(QueryOrPipeline::Query(q)) => q.clone(),
                        Operand::Literal(QueryOrPipeline::Pipeline(_)) => "a pipeline".to_string(),
                        Operand::Placeholder(name) => format!("${{{name}}}"),
                    },
                    reason: "evaluated at run time".to_string(),
                })
            }
            ElementKind::Pipeline(p) => {
                let nested = PipelineEditor::from_pipeline(p.clone(), registry.clone())
                    .map(|e| build_nodes(&e, &path, registry))
                    .unwrap_or_default();
                nodes.push(EditorNode::Nested {
                    path,
                    label: if p.realm.is_empty() {
                        "pipeline".to_string()
                    } else {
                        format!("realm {}", p.realm)
                    },
                    nodes: nested,
                })
            }
        }
    }
    nodes
}

fn action_node(
    editor: &PipelineEditor,
    at: usize,
    action: &ActionElement,
    md: &CommandMetadata,
    path: NodePath,
    registry: &Arc<CommandMetadataRegistry>,
) -> EditorNode {
    let mut fields = Vec::new();
    let mut numeric = 0usize;
    for info in md.arguments.iter() {
        if !visible(info) {
            continue;
        }
        let info = info
            .resolve_global_enums(registry)
            .unwrap_or_else(|_| info.clone());
        let arg_path = path.then(PathStep::Argument(info.name.clone()));
        let value = match editor.argument_source(at, info.name.as_str()) {
            Ok(Some(source)) => field_value(&source, &arg_path, info.multiple, registry),
            Ok(None) | Err(_) => FieldValue::Unset,
        };
        // A link to a node of the folder is shown as the node's name (AC-18).
        let value = match (info.argument_type.node(), value) {
            (
                Some(node),
                FieldValue::Link {
                    query,
                    nodes,
                    is_key,
                },
            ) => match parse_query(&query).ok().and_then(|q| node.name_of(&q)) {
                Some(name) => FieldValue::Text(name),
                None => FieldValue::Link {
                    query,
                    nodes,
                    is_key,
                },
            },
            (_, value) => value,
        };
        let (alternatives, others_allowed) = match &info.argument_type {
            ArgumentType::Enum(e) => (enum_alternatives(e), e.others_allowed),
            ArgumentType::String
            | ArgumentType::Integer
            | ArgumentType::IntegerOption
            | ArgumentType::Float
            | ArgumentType::FloatOption
            | ArgumentType::Boolean
            | ArgumentType::BooleanOption
            | ArgumentType::GlobalEnum(_)
            | ArgumentType::Any
            | ArgumentType::None
            | ArgumentType::Node(_) => (Vec::new(), true),
        };
        let numeric_index = if is_numeric(&info) {
            numeric += 1;
            Some(numeric - 1)
        } else {
            None
        };
        fields.push(EditorField {
            name: info.name.clone(),
            label: if info.label.is_empty() {
                info.name.clone()
            } else {
                info.label.clone()
            },
            description: info.description.clone(),
            type_name: crate::utils::argument_type_name(&info.argument_type),
            default_text: default_text(&info.default),
            widget: effective_gui(&info),
            alternatives,
            others_allowed,
            multiple: info.multiple,
            shape: info.shape.clone(),
            components: shape_components(&info),
            value,
            presets: info
                .presets
                .iter()
                .map(|p| PresetEntry {
                    label: p.name().to_string(),
                    description: p.description().to_string(),
                    active: false,
                })
                .collect(),
            numeric_index,
            node_extension: info.argument_type.node().map(|n| n.extension.clone()),
            node_choices: Vec::new(),
        });
    }
    let slots = md.arguments.iter().filter(|a| !a.injected).count();
    let variadic = md.arguments.iter().any(|a| !a.injected && a.multiple);
    let excess = if variadic {
        Vec::new()
    } else {
        action
            .parameters
            .iter()
            .skip(slots)
            .map(|p| match &p.item {
                Source::Value(v) => json_text(v),
                Source::Link(q) => format!("~X~{q}~E"),
                Source::Placeholder(_)
                | Source::Pipeline(_)
                | Source::State(_)
                | Source::Multiple(_) => "…".to_string(),
            })
            .collect()
    };
    EditorNode::Action {
        path,
        command: md.key(),
        label: if md.label.is_empty() {
            md.name.clone()
        } else {
            md.label.clone()
        },
        doc: md.doc.clone(),
        presets: preset_entries(&md.presets, Some(&action_text(action))),
        next: preset_entries(&md.next, None),
        filename: if md.filename.is_empty() {
            None
        } else {
            Some(md.filename.clone())
        },
        fields,
        excess,
        hint_icon: md
            .hints
            .get("icon")
            .and_then(|v| crate::ui::theme::Icon::from_hint(v).ok()),
    }
}

fn field_value(
    source: &Source,
    path: &NodePath,
    multiple: bool,
    registry: &Arc<CommandMetadataRegistry>,
) -> FieldValue {
    match source {
        Source::Multiple(items) => FieldValue::Items(
            items
                .iter()
                .enumerate()
                .map(|(k, s)| field_value(s, &path.then(PathStep::Item(k)), false, registry))
                .collect(),
        ),
        Source::Value(Json::Array(items)) if multiple => FieldValue::Items(
            items
                .iter()
                .map(|v| FieldValue::Text(json_text(v)))
                .collect(),
        ),
        _ if multiple => FieldValue::Items(vec![field_value(
            source,
            &path.then(PathStep::Item(0)),
            false,
            registry,
        )]),
        Source::Value(v) => FieldValue::Text(json_text(v)),
        Source::Link(query) => {
            let nodes = QueryEditor::from_query(
                &match parse_query(query) {
                    Ok(q) => q,
                    Err(_) => {
                        return FieldValue::Link {
                            query: query.clone(),
                            nodes: vec![],
                            is_key: false,
                        }
                    }
                },
                registry.clone(),
            )
            .map(|e| build_nodes(e.editor(), path, registry))
            .unwrap_or_default();
            FieldValue::Link {
                query: query.clone(),
                nodes,
                is_key: query.starts_with("-R-key/"),
            }
        }
        Source::Placeholder(name) => FieldValue::Other(format!("${{{name}}}")),
        Source::Pipeline(_) => FieldValue::Other("a pipeline".to_string()),
        Source::State(_) => FieldValue::Other("the input state".to_string()),
    }
}
