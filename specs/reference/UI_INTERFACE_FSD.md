---
title: UI Interface Specification
kind: reference
audience: internal
area: [lib/ui]
reviewed: 2026-12-22
---
# UI Interface Specification

## Overview

Query-driven UI state management enabling platform-specific rendering without hard dependencies in command code. UI structure, content, and events are defined as queries stored in a JSON-serializable application state.

## Core Philosophy

**Query-Driven State**: UI configuration is data, not code.
- UI content: query that produces the content
- Events: query to execute on trigger
- Layout: tree of elements, each with its own query

**Platform Independence**: Application state is platform-agnostic JSON. Platform-specific commands (in `liquers-egui`, `liquers-web`) read AppState and render natively using their frameworks.

## Key Concepts

**Application State**: JSON-serializable tree of UI elements. Global singleton accessible via `Context`. Stores window layout, active queries, widget state, and user preferences.

**UI Widget**: Value type representing renderable content with optional internal state. In general, widget state is not required to be serializable. Commands return widgets; platforms render them.
Widgets may be platform independent (renderable with multiple platforms) or platform-specific.

**UI Element**: Container in the AppState tree (window, pane, form) with:
- Unique ID (handle)
- Primary query producing widget content
- Layout type (border, grid, tabs, stack)
- Child elements
- Widget-specific state (JSON)

**Handle**: String ID referencing an element in AppState. Commands receive the current element's handle via `Context` and can navigate to parent/children/siblings.

## Application State Schema

**Location**: `liquers-lib/src/ui/app_state.rs`

```rust
#[derive(Serialize, Deserialize, Clone)]
pub struct AppState {
    pub elements: HashMap<String, UiElement>,
    pub root_windows: Vec<String>,  // Root element handles
    pub preferences: serde_json::Value,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct UiElement {
    pub id: String,
    pub element_type: ElementType,
    pub query: Query,               // Query producing content
    pub layout: LayoutKind,
    pub children: Vec<String>,      // Child element handles
    pub parent: Option<String>,     // Parent element handle
    pub state: serde_json::Value,   // Widget-specific state
    pub events: HashMap<String, Query>,  // "click" -> query
}

#[derive(Serialize, Deserialize, Clone)]
pub enum ElementType {
    Window { title: String },
    Pane,
    Form,
}

#[derive(Serialize, Deserialize, Clone)]
pub enum LayoutKind {
    Single,
    Border { center: String, top: Option<String>, /* ... */ },
    Grid { rows: usize, cols: usize },
    Tabs { active: usize },
}
```

## Handle Navigation

Commands access AppState and navigate via handles:

```rust
use std::borrow::Cow;

impl AppState {
    pub fn get(&self, handle: &str) -> Option<&UiElement>;
    pub fn get_mut(&mut self, handle: &str) -> Option<&mut UiElement>;
    pub fn parent(&self, handle: &str) -> Option<Cow<'_, str>>;
    pub fn children(&self, handle: &str) -> Vec<Cow<'_, str>>;
    pub fn sibling(&self, handle: &str, offset: isize) -> Option<Cow<'_, str>>;
    pub fn create_element(&mut self, parent: Option<&str>, element_type: ElementType, query: Query) -> Cow<'_, str>;
}
```

**Example**: Left pane query wants to update right pane.
```rust
fn update_sibling(context: &Context) -> Result<Value, Error> {
    let handle = context.current_element_handle()?;
    let app_state = context.get_app_state()?;

    // Navigation returns handles, no borrow conflicts
    let sibling_handle = app_state.sibling(&handle, 1)
        .ok_or_else(|| Error::general_error("No sibling found".to_string()))?;

    drop(app_state); // Release read lock
    let mut app_state = context.get_app_state_mut()?;
    let sibling_elem = app_state.get_mut(sibling_handle).unwrap();
    sibling_elem.query = parse_query("/data/updated/-/render_chart");

    Ok(Value::none())
}
```

## AppState Access Design

### Core Abstractions

Two-trait design with pluggable backends:

**Location**: `liquers-lib/src/ui/traits.rs`

```rust
use std::borrow::Cow;

/// Execution scope for UI element queries. Injected as payload.
pub trait UiScope: Send + Sync {
    fn current_element(&self) -> Option<Cow<'_, str>>;
    fn app_state_provider(&self) -> &dyn AppStateProvider;
}

/// Abstract provider for UI state access. Multiple implementations possible.
pub trait AppStateProvider: Send + Sync {
    fn get_element(&self, handle: &str) -> Result<Arc<RwLock<UiElement>>, Error>;
    fn get_preferences(&self) -> Result<Arc<RwLock<serde_json::Value>>, Error>;
    fn create_element(&self, parent: Option<&str>, element_type: ElementType, query: Query) -> Result<Cow<'_, str>, Error>;
    fn list_children(&self, handle: &str) -> Result<Vec<String>, Error>;
}
```

### Hierarchical Asset Implementation

**Location**: `liquers-lib/src/ui/asset_provider.rs`

Each UIElement is a separate asset in a hierarchical structure:

```rust
pub struct AssetAppStateProvider {
    asset_manager: Arc<AssetManager>,
    root_path: String,  // e.g., "/ui/elements"
}

impl AppStateProvider for AssetAppStateProvider {
    fn get_element(&self, handle: &str) -> Result<Arc<RwLock<UiElement>>, Error> {
        // Handle IS the key path: e.g., "/ui/elements/window1/left_pane"
        let asset = self.asset_manager.get(handle)?;

        // UIElement stored as Source/Override status asset (mutable)
        let value = asset.get_value()?;
        // Extract Arc<RwLock<UiElement>> from value
    }

    fn create_element(&self, parent: Option<&str>, element_type: ElementType, query: Query) -> Result<Cow<'_, str>, Error> {
        let handle = if let Some(parent) = parent {
            format!("{}/child_{}", parent, uuid::Uuid::new_v4())
        } else {
            format!("{}/window_{}", self.root_path, uuid::Uuid::new_v4())
        };

        let element = UiElement {
            id: handle.clone(),
            element_type,
            query,
            layout: LayoutKind::Single,
            children: vec![],
            parent: parent.map(String::from),
            state: serde_json::Value::Null,
            events: HashMap::new(),
        };

        // Create as Source status asset (mutable, persisted via cache)
        self.asset_manager.register_asset(
            &handle,
            Asset::new_source(Arc::new(RwLock::new(element)))
        )?;

        Ok(Cow::Owned(handle))
    }

    fn list_children(&self, handle: &str) -> Result<Vec<String>, Error> {
        // List all assets under handle path
        self.asset_manager.list_matching(&format!("{}/*", handle))
    }
}
```

**Key benefits:**
- **Keys as handles**: Handle is just the asset key path (e.g., `/ui/elements/window1/pane_left`)
- **Concurrency**: AssetManager's concurrent map allows multi-threaded access to different elements
- **Transparency**: UI structure visible as folder tree in asset inspection tools
- **Persistence**: Asset cache naturally persists desktop settings
- **No serialization**: Assets store `Arc<RwLock<UiElement>>` directly

### Direct Memory Implementation

For simpler cases without persistence/transparency needs:

```rust
pub struct DirectAppStateProvider {
    elements: Arc<RwLock<HashMap<String, Arc<RwLock<UiElement>>>>>,
    preferences: Arc<RwLock<serde_json::Value>>,
}

impl AppStateProvider for DirectAppStateProvider {
    fn get_element(&self, handle: &str) -> Result<Arc<RwLock<UiElement>>, Error> {
        self.elements.read().unwrap()
            .get(handle)
            .cloned()
            .ok_or_else(|| Error::general_error(format!("Element not found: {}", handle)))
    }

    // ... similar implementation without asset layer
}
```

**Use when**: Prototyping, testing, or when persistence/transparency not needed

### Usage Pattern

Commands access individual elements via handles:
```rust
fn update_sibling(context: &Context) -> Result<Value, Error> {
    let ui_scope = context.payload::<dyn UiScope>()?;
    let provider = ui_scope.app_state_provider();

    let handle = ui_scope.current_element()
        .ok_or_else(|| Error::general_error("No current element".to_string()))?;

    // Get parent path from handle (key navigation)
    let parent_handle = handle.rsplit_once('/')
        .map(|(parent, _)| parent)
        .ok_or(...)?;

    // List siblings
    let siblings = provider.list_children(parent_handle)?;
    let sibling_handle = siblings.get(1).ok_or(...)?;

    // Update sibling element
    let sibling = provider.get_element(sibling_handle)?;
    let mut elem = sibling.write().unwrap();
    elem.query = parse_query("/data/updated/-/render_chart");

    Ok(Value::none())
}
```

### Handle Navigation Helpers

**Location**: `liquers-lib/src/ui/navigation.rs`

```rust
/// Helper functions for navigating key-based handles
pub fn parent_handle(handle: &str) -> Option<&str> {
    handle.rsplit_once('/').map(|(parent, _)| parent)
}

pub fn sibling_handle(provider: &dyn AppStateProvider, handle: &str, offset: isize) -> Result<Option<String>, Error> {
    let parent = parent_handle(handle).ok_or(...)?;
    let siblings = provider.list_children(parent)?;
    let current_idx = siblings.iter().position(|s| s == handle).ok_or(...)?;
    let target_idx = (current_idx as isize + offset) as usize;
    Ok(siblings.get(target_idx).cloned())
}
```

### Backend Comparison

| Backend | Speed | Persistent | Transparent | Concurrency | Use Case |
|---------|-------|------------|-------------|-------------|----------|
| Direct | Fast | No | No | Coarse (single lock) | Prototype/testing |
| Asset | Fast | Yes (cache) | Yes (folder tree) | Fine-grained | Production desktop/web |

## Value Integration

**Location**: `liquers-lib/src/value/extended.rs`

Add widget value type:
```rust
pub enum ExtValue {
    // ...existing variants
    UiWidget(UiWidgetData),
}

#[derive(Clone)]
pub struct UiWidgetData {
    pub widget_type: String,        // "egui::Window", "html::div"
    pub content: serde_json::Value, // Platform-specific data
}
```

Commands return widgets; platform decides how to render:
```rust
fn render_table(state: &State<Value>) -> Result<Value, Error> {
    let df = state.try_into_dataframe()?;
    Ok(Value::from(UiWidgetData {
        widget_type: "dataframe".to_string(),
        content: serde_json::to_value(df)?,
    }))
}
```

### Element-owned values

A value an element owns, with no home in the store or in an asset (a form field's draft, a
selection), is a memory accessor (`liquers_core::accessor::memory_accessor`,
[`VALUE_ACCESSORS.md`](VALUE_ACCESSORS.md)): a variable every clone of the handle shares, with
conflicts, projections and change events like any other accessor. How an element binds to an
accessor (redrawing on `Changed`, writing on an edit) is specified for the editors in
[Editors](#editors).

## Event Handling

Events stored as queries in element state:
```rust
fn create_button(context: &Context) -> Result<Value, Error> {
    let handle = context.current_element_handle()?;
    let mut app_state = context.get_app_state_mut()?;

    let elem = app_state.get_mut(&handle).unwrap();
    elem.events.insert("click".to_string(), parse_query("/data/-/refresh"));

    Ok(Value::from(UiWidgetData {
        widget_type: "button".to_string(),
        content: json!({"label": "Refresh"}),
    }))
}
```

Platform-specific code executes the query when event fires.

> The sketch above is the original concept. What is implemented is two tiers: an action that is
> data (`UiAction` in `data-lq-action`, dispatched by the backend, e.g. a menu item's query), and
> a native tier where the element handles the interaction itself through `update()`, below.

### UI events (implemented)

User interaction reaches an element as `UpdateMessage::UI(UIEvent)` (`liquers-lib/src/ui/event.rs`),
sent as `AppMessage::UIEvent { handle, event }` (or `UIContext::send_ui_event`) and delivered by
`AppRunner` through the same take/update/put path as `AssetUpdate` snapshots; `NeedsRepaint` is
recorded as `UIChange::Replaced`. An event for a removed element is dropped. Delivery is to the
owning element only: there is no propagation.

```rust
pub enum UIEventKind { Submit, Named(String), Change(String) } // closed; a new kind is deliberate
pub struct UIEvent { pub kind: UIEventKind, pub fields: Vec<(String, Value)> }
```

A `UIEvent` is **backend-neutral**: it says what the user meant plus the owning element's field
values as Liquers `Value`s (text fields arrive as text), never which device produced it. Each
backend's driver translates its own input into it; no `web_sys` or egui type appears in it, and
because handles belong to the shared `AppState` the event reaches its element whichever backend drew
it. egui calls an element's handler inline from `show_in_egui` instead of going through the
channel (the query console's Enter does), so both backends share one handling path.

An element whose egui rendering scrolls its own content (draws a `ScrollArea` filling the space
it gets) returns `true` from `UIElement::scrolls_itself` (default `false`; the Markdown element
does); the query console then draws it without a scroll area of its own, so there is one scroll
bar.

An element whose window should take exactly its content's size, without a resize handle (a tool
palette, a small fixed dialog), returns `true` from `UIElement::fits_window_to_content` (default
`false`); the egui rendering of a `windows` layout then draws its window `auto_sized`. In the
browser the windows of a `windows` layout always take their content's size.

**Web declarations.** `render_web` declares interest in markup (helpers in `ui/web/html.rs`):

| Attribute | On | Meaning |
|---|---|---|
| `data-lq-field="name"` | `<input>`, `<textarea>` | its live value travels with the owner's events as field `name` |
| `data-lq-event="submit"` / `"name"` | any node | a click sends that event to the owning element; on a single-line input, so does Enter |
| `data-lq-event="change:<field>"` | `<input>`, `<select>` | the browser's `change` (a checkbox toggled, a choice made, a field left) sends `Change(<field>)` with the fields; a checkbox's value is `"true"` / `"false"` |
| `data-lq-shortcut="Alt+N"` | a node with `data-lq-action` | the key combination runs that node's action |
| `data-lq-action='…'` | any node | a click runs the serialized `UiAction` |

The owner is the nearest enclosing `ui-element-{n}`; fields of a nested element belong to it.
Clicking into an editable field is never an activation.

**Keyboard precedence (web).** One listener on the document routes every key press
(`ui/web/keys.rs` `route_keydown`), in order: IME composition is left alone; Enter without
modifiers on a single-line input that declares `data-lq-event` sends that event; Tab is left
alone; inside an editable field a key without Ctrl/Cmd or Alt is left alone (typing); otherwise
the combination is matched against the rendered `data-lq-shortcut`s and the first match runs.
The default is prevented only when something ran, so native button activation (Enter/Space on a
focused button is a click) is untouched. Shortcuts are matched by logical key first, then by the
physical code, so macOS Option combinations and non-Latin layouts still match.

**Limits.** Browsers never deliver some combinations to a page (Chrome: Ctrl+N, Ctrl+T, Ctrl+W),
so a web menu should not rely on them; the query console example uses Alt+N. In egui, menu
shortcuts are consumed by `UISpecElement` itself (`consume_shortcut`) and run their `UiAction`;
in neither backend is a shortcut a `UIEvent`. `Change(field)` commits one field without submitting
(`UIEventKind::from_name("change:<field>")`). Drop, focus and pointer kinds are not yet defined
(`UI-EVENTS-HAVE-NO-POINTER-DRAG-OR-CHANGE-KINDS`).

## Editors

Query, pipeline, action, resource and key editors are one `UIElement`,
`liquers-lib/src/ui/editor/` `EditorElement` (design `design/query-pipeline-editor/`). Reviewed
against the implementation on 2026-11-17.

| Kind (`EditorKind`) | Edits | Created by |
|---|---|---|
| `Query` | a query or pipeline: a tree of its steps (resource, `ns`, actions, `q` / `v`, values; a link argument is a subtree) beside the highlighted text | `lui/query_editor` |
| `Action` | the one-element pipeline of an action accessor | `lui/action_editor` |
| `Resource` | the first resource of a query: header dropdown, key, store file selector | `lui/resource_editor` |
| `Key` | a key, with the file selector | `lui/key_editor` |

**Binding.** `EditorBinding::Accessor(query)` names the accessor (for example
`-R-key/reports/recipes.yaml/-/ns-acc/accessor/recipe-0/query`); `Memory(text)` keeps the value in a
memory accessor for the session. The `lui` commands take an accessor value's `address()`; an
accessor made in code (empty address) is adopted as it is (`AccessorOp::Adopt`) and saved as
`Memory`. A binding that does not give an accessor makes the editor read-only with the error.

**Protocol.** The element never awaits. It sends `AppMessage::Accessor { handle, binding, op }`
(`Watch`, `Adopt`, `Get`, `SetIf { value, expected }`) and `AppMessage::ListDirectory { handle,
folder }`; `AppRunner` answers with `UpdateMessage::Accessor(AccessorUpdate)` (`Bound`, `Snapshot`,
`Written`, `Conflict` with the live value, `Failed`) and `UpdateMessage::Directory`. The runner
keeps one watched accessor per handle and turns each `Changed` event into a fresh snapshot, so a
second editor of the same recipe follows. A write is `set_if` against the fingerprint the copy was
loaded from: a conflict reloads the live value, reports the refused text and ends a Live preview
(`lq:preview-end` to a followed recipe view). At most one write is in flight; edits made meanwhile
are written when it completes. A change elsewhere while edits are pending is not loaded: the edits
are kept and the next write reports the conflict, unless the element was built
`with_reload_on_change(true)` (saved as `reload_on_change`), which reloads the value at once, drops
the pending edits, says so with the dropped text and ends their preview.

**Stored form.** A query editor writes its value as a query or as a pipeline by its
`StoredForm` (design `design/editor-query-form/`): `Keep` (the default) writes the form the value
was loaded in; `Pipeline` always writes a pipeline; `Auto { max_length }` writes a query when the
value has a query form of at most `max_length` characters of encoded text, else a pipeline, and
goes back to a query when it is short again. Under `Pipeline` and `Auto` the working copy is a
`PipelineEditor`, so no edit is refused for leaving the value without a query form. A pipeline is
written clean: `Pipeline::typed_with` (scalars typed by their arguments) and
`Pipeline::without_positions` (no `pos`). Opening a value writes nothing; the form changes with the
next write (also a Live preview). `lui/query_editor-<mode>-<query_form>-<max_query_length>`
(`keep` / `pipeline` / `auto`, default `keep` and `80`; an unknown form or a limit below 1 is
refused) and `EditorElement::with_stored_form` set it; it is serialized with the element (absent:
`Keep`). Other editor kinds ignore it.

**Node arguments.** A Node argument (`ArgumentType::Node`) is drawn as `NodeSelector`. An editor
bound to a recipe of a `recipes.yaml` sends `AppMessage::NodeContext { handle, folder }`; the runner
answers `UpdateMessage::NodeContext` with the folder's recipes and its asset-manager listing, and
`EditorField::node_choices` then lists the folder's nodes of the argument's extension (filename and
title). A link to such a node is shown as the node's name. **Rename** sends
`EditorCommand::RenameNode { from, to }`, which rewrites the whole document (`TreeEditor::rename`)
and returns `EditorEffect::RenameData`; the runner saves it (`AppMessage::RenameData`: stored files,
then `recipes.yaml`) and sends the context again. Without a folder the field is a text box. See
[`RECIPE_TREES.md`](RECIPE_TREES.md) §In the editors.

**Edits.** `EditorState` (backend-free) applies each `EditorCommand` as a validated edit of a
`liquers_core::pipeline::QueryEditor` / `PipelineEditor` working copy: a refused edit changes
nothing and is shown at its node. When a committed edit takes effect is the state's
`UpdateMode` (serde and `mode` names `on_demand`, `preview`, `immediate`): **Apply immediately**
writes it (`EditorEffect::Write`); **Live preview** keeps it pending and returns
`EditorEffect::Preview(value)`, Update writing it and Revert or Undo back to the applied value
returning `ClearPreview`; **On demand** keeps it pending until Update, and Revert reloads.
`EditorState::with_update_modes` limits the modes its control offers. Undo and Redo
(`EditorCommand::Undo` / `Redo`, at most 100 steps; a new edit clears Redo) restore earlier
working copies and commit them like any edit; `EditorTree::{update_mode, update_modes, can_undo,
can_redo}` carry the state to the renderers, and `host_controls` tells them that the host draws the
mode control, Undo, Redo and ✓ itself.

**Editor element modes** (`design/query-update-modes/` Part B). `EditorElement` serializes
`update_mode`; an element saved before it loads its `continuous` ("Update immediately") as Apply
immediately (`true`) or On demand (`false`), and one with neither loads in Live preview. Live
preview needs a whole query, so only a query editor offers it: an action, resource or key editor
offers On demand and Apply immediately (and loads in Apply immediately). The commands take a
`mode` argument (`lui/query_editor-preview|immediate|on_demand`, default `preview`;
`action_editor`, `resource_editor`, `key_editor` and `query_console` `immediate|on_demand`, default
`immediate`). A Live preview edit sends `AppMessage::Preview { handle, query, cwd }` to the view
the editor follows (`with_follow`), else to the editor itself, which then shows the value framed
under its form; `cwd` is the folder of the `recipes.yaml` the editor is bound to
(`recipe_folder`). The runner evaluates it as an ad-hoc asset (`Recipe` with that `cwd`, through
`AssetManager::apply_queued`), so relative keys (`-R/./data.txt`) read as in the recipe's own
evaluation and nothing is stored or expires; its snapshots carry `preview: true`. A write or a
Revert ends the preview: the followed view of a recipe gets the UI event `lq:preview-end`
(`PREVIEW_END_EVENT`) and evaluates its own query again, which the write has expired; any other
followed view is re-pointed at the applied query (`RequestAssetUpdates`). A namespace edit that
changes what a command resolves to waits for Confirm; one that leaves a command unresolved is
refused. Unknown commands and excess parameters are shown read-only and kept.

**Renderers.** `egui::editor::show_editor(ui, tree, view, mode, density, theme, ui_ctx)` and
`ui::web::editor::editor_html(tree, title, mode, density, theme)` both draw the same `EditorTree`
through the same backend-free layout (`ui::editor::layout`) and return `EditorCommand`s;
`EditorView::from_ui_event` decodes the browser's events (`ed:<verb>:<path>:<rest>`). Hover text
is each field's label, description, type and default; the description and the default are shown
only there (and the default in the Reset button's hover), never under the field. `UIContext::command_registry()` carries the
registry snapshot every host gives its contexts; with none, the editor shows the text only.
Design of the layout below: `design/query-editor-ergonomics/`.

**Modes.** `EditorMode::Simple` (the default) shows step chips for the pipeline, one card for the
last action (`simple_card`) and "Continue with" chips from the command's `next` presets.
`EditorMode::Advanced` shows every step as a card, with no outline and no part titles, link
arguments nested under their field, Collapse all / Expand all and the filename field. Entering
Advanced mode collapses every card but one (`EditorView::enter_mode`, `open_card`): the card
holding focus (a step chip, a `Ctrl+J` jump), else the last action; the browser renders the
others as closed `<details>` (`editor_html_open` names the open card). The mode
and an optional `Density` are serialized with the element (`with_mode`, `with_density`); the
browser switches with `ed:mode::simple|advanced`.

**Editor and preview panes.** Where an editor is shown with the value it previews, the two are
panes of one split (`ui::split`, design `design/editor-preview-split/`): `SplitLayout { side,
size }` puts the editor pane on a side (`left` by default, also `right`, `top`, `bottom`) at a
size in points (default 340, at least `MIN_EDITOR` 80, its content scrolling sideways when wider, leaving the preview `MIN_PREVIEW` 160 when
there is room); `SplitLayout::panes(editor_on, preview_on, preview_present)` decides what is
drawn, never neither and no preview pane without a preview. egui draws it with
`egui::split::show_split` (an `egui::Panel` the user drags, its size copied back into the layout)
and the toggles with `split_toggles` (pencil for the editor, `monitor` for the value; a toggle
that would leave nothing shown is disabled). The browser draws `ui::web::split::split_html`
(`.lq-split`, `--lq-split-size`, `.lq-split-handle`); the driver moves the boundary while the
pointer is down and sends `lq:split` with field `size` on release, which `SplitLayout::on_event`
takes. `EditorElement` uses it for its own preview (an editor that follows no view), saving
`split`, `editor_hidden` and `preview_hidden` (events `lq:split-editor`, `lq:split-preview`;
`with_split`, `set_editor_shown`, `set_preview_shown`); with no preview the editor is drawn
alone. `QueryConsoleElement` uses it for its Parameters panel and value: the pencil
(`show_parameters`) is the editor's toggle, `qc:value` the value's (`value_hidden`), hiding the
value opens the editor and closing the editor shows the value; `split` is saved. Elements saved
before carry none of these fields and load with both panes and the default layout.

**Cards.** A card's header is `header_parts`: chevron, icon, realm, label, the dimmed
`namespace/name`, modified and error marks, its position and a menu (collapsed: icon, label, id).
An expanded card shows `toolbar_items` (Reset, Presets, Next, Filename; Move up / down in
Advanced only) with presets as chips (at most three, the active one lit, the rest under "+N"),
then a form grid of `form_rows` (label, editor, per-field actions, and a refused edit's message
under the field it concerns). `ed:resetall:<path>:` resets every argument of a card.

**Keyboard (egui).** `editor_keymap()` is the table of `ui/editor/keys.rs`, each entry with a
scope (`Anywhere`, `Header`, `Field`) and matched most specific first: Ctrl+B mode, Ctrl+L query
text, Ctrl+J jump, F6 / Shift+F6 regions, PageUp / PageDown / Home / End between cards (Alt+ from
a field), Enter / Escape / Space / arrows on a header, Ctrl+Shift+[ and ] collapse and expand all,
Alt+R reset, Alt+P presets, Alt+Shift+N next (Alt+N is the browser console's New Console),
Alt+1…9 apply a preset, Ctrl+K add an action, Alt+Up / Down move, Ctrl+Delete delete, Alt+L
link, Ctrl+Space complete, Ctrl+Enter update, Ctrl+Z undo, Ctrl+Shift+Z or Ctrl+Y redo. The toolbar
holds the mode control (one icon per mode: `hand-tap`, `eye`, `lightning`, the Live preview icon in
the theme's preview colour), Undo and Redo; ✓ sits beside the query field (a filled
`check-circle` while edits are pending; in Apply immediately a lightning mark instead).
**Ctrl+J** jumps from the query text to the field
whose span holds the cursor (committing typed text first) and back to that field's span. In
Simple mode, a jump to a step other than the shown card asks for Advanced mode
(`EditorView::mode_request`, reported as `EditorOutput::mode`) with that step the open card. The
browser renderer has no keyboard model yet beyond the page's own focus order.

**Theme and icons** (full reference: [`THEME.md`](THEME.md)). `ui::theme` is one token model for both renderers: a `Theme` composed from
YAML `ThemeLayer`s (a nested dictionary; a later layer overrides existing keys and adds new ones),
with a dark and a light palette, the query-syntax colours, two densities, named hues and an
`IconTheme`. egui applies it with `egui::theme::apply_theme` once per theme generation; the
browser writes `Theme::to_css` into `<style id="lq-theme">`. A card's icon comes from
`Theme::icon_for`: a per-command override, the command's `hint icon`, the theme's namespace
`icons.defaults`, then a monogram; an `Icon` is a list of variants (Phosphor or another set, a
library icon, SVG or raster inline, embedded or by store key) with a Unicode text that is never
empty. Icon images by key are loaded by the runner (`AppMessage::LoadIcon`) into the
`IconCache` that `UIContext::icon_bytes` reads.

The query console's editor panel (the pencil button; `qc:params` in the browser) is the same core
over the console's text, showing the whole pipeline in a narrow column beside the value (egui: a
resizable right `Panel`; browser: `.lq-qc-editor` in `.lq-qc-body`); an edit rewrites the text and
does not submit. On a query with no key, such as an empty one, the editor offers "Add key…"
(`offers_key`; a resource with an empty key inserted first, `ed:addkey` in the browser) beside
"Add action…", so a query can be built in the panel. The panel does not repeat the query, nor
its filename field (`EditorTree::hide_text`): `Ctrl+J` in the
console's query field opens the panel on the step under the cursor, in Advanced mode when that is
not the last action, and `Ctrl+J` in a panel field selects that field's text in the console's
query field (`EditorOutput::select_text`).

**Console update modes** (`design/query-update-modes/` Part A). The console has two modes,
serialized as `update_mode`: Apply immediately (the default) and On demand (an editor's Live
preview reads as Apply immediately). The panel's `EditorState` always applies at once and has
`host_controls`, so it never holds an edit and shows no mode control or ✓; it persists, with its
undo history, and follows the query only when one is applied (Enter, ✓, history, a preset). Every
panel edit rewrites the query text at once; in Apply immediately the text is evaluated
`DEBOUNCE_MS` (300 ms) after the last such edit, On demand only on ✓ (`qc:update`) or Enter
(`Submit`). Text typed in the query field is applied only on Enter or ✓, and only when it parses and
plans (`PlanBuilder` with the context's registry); otherwise `typed_error` is shown and nothing is
evaluated. A panel edit made after unentered typing replaces the typed text with the edited applied
query. ✓ is enabled while the text differs from the query last evaluated or that asset changed
upstream (`check_mark_enabled`); the browser always draws it (class `lq-go lq-qc-check`), since it
cannot see typing between renders. The toolbar has the mode control (`qc:mode::<name>`) and Undo /
Redo (`qc:undo`, `qc:redo`, Ctrl+Z / Ctrl+Shift+Z in egui). "Browse…" in the panel sends
`AppMessage::ListDirectory` and the `UpdateMessage::Directory` answer reaches the panel. The value
is kept in a `ui::widgets::ValueDisplay`: a new value replaces the old one with no empty frame; a
late snapshot of one of the console's own earlier requests (by `AssetSnapshot::query` and
`preview`) is ignored, and a snapshot of any other query is the console re-pointed from outside
(the runner monitors the latest query asked for an element): the display adopts it, and an
adopted applied query becomes the console's text, while a preview leaves the text; an
evaluation still running after `QUIET_MS` (250 ms) dims the value and shows a status bar
(`.lq-status-bar`: status, progress, last log), after `SLOW_MS` (3 s) with "Switch to On demand";
an error keeps the old value, dimmed. An `Expired` snapshot without a value is recalculated in
Apply immediately and marked "changed upstream" (dimmed, ✓ recalculates) On demand. A preview
value is framed in the theme's `preview` colour (`.lq-value-preview`), a stale one dimmed
(`.lq-value-stale`). The console's timers are UI events it sends itself through
`ui::schedule_event` (`lq:timer`, fields `timer` and `generation`; tokio natively, `gloo_timers` in
the browser), so a test delivers them instead of sleeping; outside a tokio runtime the timer is
dropped.

### Recipe editors

`liquers-lib/src/ui/recipes/` (design `design/recipes-editor/`) edits recipes with two elements.
The recipe list is **not a value type**: the panel reads and writes `recipes.yaml` as document
text through an accessor, so the file stays the source of truth and a file that does not parse
can still be repaired.

| Element | Edits | Created by |
|---|---|---|
| `RecipesElement` | a folder's `recipes.yaml`: a narrow side panel with an outline (or the tree of dependencies), a window per open recipe and a YAML window | `lui/recipes_editor` |
| `RecipeElement` | one recipe as a form, with the query editor inside | `lui/recipe_editor` (over `acc/recipe_file-<filename>`, which finds the recipe by filename, not position) |

**Panel.** `RecipesState` (backend-free) holds the working copy as a `TreeEditor`, so a rename
rewrites every reference to the node and an edit that would add a check error (a cycle) is
refused and changes nothing. A used name is never refused but made unique (`net.obj`, `net1.obj`…),
also in a plain list, and the node's window follows the name it gets; a filename set in the form or
typed at the end of the query renames the node, and a query typed without a filename keeps the
node's. Rows show the type icon (the asset's `unicode_icon`, else the
extension's), the filename or, in a tree, the node name; `RecipeLabel` chooses name, title or both.
A coloured circle shows the asset's status, replaced by a small percentage while it reports
progress; hover gives the status, the error, the check's findings, and over the name the title and
description. Right-click (egui) or the row's `⋯` menu (browser) offers View, Metadata, Edit,
Evaluate, Rename, Duplicate, Add child and Set as result (trees), Save as, Export as `<format>` (the
type's `supported_data_formats`, known once evaluated) and Delete (refused while referenced). New
adds an empty node `<n>.node` (`TreeEditor::add_empty`, `<n>` the first free integer, an optional
title, no extension field), valid in any tree, and opens it; Add child adds `<title>.<ext>` or
`<n>.node`. A file with a `tree:` section that fails the check is used as plain recipes and stays
editable: `RecipesState::tree_notice` ("Not a valid recipe tree: plain recipes." and the first
findings) is drawn under the toolbar. A failed write keeps the edits pending and marks them
(`RecipesState::unsaved`, "Unsaved edits"); the next edit or Update writes them. The egui toolbar
uses Phosphor icons (`list`, `tree-structure`, `brackets-curly`, `gear`, `plus`). The `continuous` flag writes each edit at once; otherwise edits wait for
Update, and Revert reloads.

**Open command.** `lui/recipes_editor-<namespace>-<command>` (or
`RecipesElement::with_open_command`) names a command a row click runs instead of opening the recipe
window (design `design/recipes-editor-open-action/`): the click submits
`-R-key/<folder>/<file>/-/ns-<namespace>/<command>` with the panel as the current element
(`RecipesEffect::Submit`) and marks the row (`RecipesState::is_marked`; web class `lq-open`). The row
menu's Edit (`RecipesCommand::Edit`, browser `rc:edit:<file>`) always opens the window. Both
arguments empty is the default; one of them empty, or a command the registry lacks, is refused. An
open command takes the node as its input key; by convention it also accepts the folder's key with
a node name as an argument (`-R-key/<folder>/-/ns-<namespace>/<command>-<name>`, resolved with
`TreeEditor::resolve`): an empty name means the key is the node. The open command is serialized
with the element.

**View command.** The row menu's View (`RecipesCommand::View`, browser `rc:view:<file>`) submits
`-R/<folder>/<file>/-/ns-lui/add-child`, which shows the node's value as it is. A host whose values
need a command to be drawn names it with `RecipesElement::with_view_command(namespace, name)`
(design `design/recipes-editor-view-command/`): View then submits
`-R/<folder>/<file>/-/ns-<namespace>/<name>/q/ns-lui/add-child`, so the window shows the command's
result (DPL: `view`, a 3D view of a mesh). The view command is serialized with the element; an
element saved before it loads with none.

**Stored form.** `lui/recipes_editor-<namespace>-<command>-<query_form>-<max_query_length>` and
`lui/recipe_editor-<query_form>-<max_query_length>` (or `with_stored_form` on either element) set
the [stored form](#editors) of every recipe form they open (design `design/editor-query-form/`);
the panel's settings (egui: "Write queries as", with the limit of `auto`; browser: a
`query_form` select, keeping the limit) change it for the windows already open
(`RecipesCommand::SetStoredForm`). A recipe written as a pipeline has `pipeline:` (with the node's
filename) and no `query:`. A recipe with argument or link overrides is always written as a query,
which the overrides need, and its form says so (`RecipeForm::form_note`). A recipe with both a
pipeline and a query opens as its combined pipeline (`Recipe::combined_pipeline`) and is written as
one; with overrides as well it opens read-only, to be edited as YAML.

**Protocol.** Besides `AppMessage::Accessor` and `NodeContext` (whose `UpdateMessage::NodeContext`
now carries the folder's `AssetInfo` by filename, the formats and a `notice`), the panel sends:
`RenameData` when a rename moves stored data; `SubmitQuery` with `-R/<key>/-/ns-lui/add-child` (View)
or `-R-meta/<key>/-/ns-lui/add-child` (Metadata), whose results are the panel's children, drawn as
windows; `AppMessage::Evaluate { query }`, which starts the asset without waiting (the status
follows from the folder's context, refreshed every half second while an asset is busy); and
`AppMessage::SaveAs { handle, query, format, path }`, which evaluates, serializes (in `format`, or
the value's own data format) and writes a local file, then reports the outcome as the context's
`notice`. Save as is native only; a browser refuses it.

**Renderers.** `egui::recipes::show_recipes` and `show_form`; `ui::web::recipes::recipes_html` and
`form_html` (the browser shows one recipe form at a time, below the rows). The YAML window
highlights keys, punctuation, scalars and each `query:` value as a query (`yaml_spans`), and applies
only text that parses, naming the line of a parse error.

## Hosts

A *host* owns an `AppState`, its message channel and an `AppRunner`, and decides when the runner
runs, what quitting means and where status goes. Reviewed against the implementation on
2026-11-11; the rest of this document was not.

| Host | Where | Ticks the runner | Quit |
|---|---|---|---|
| Browser mount | `liquers-lib/src/ui/web/` (`mount_web`, `run_headless`; wasm) | the browser's timers | the page decides |
| Native driver | `liquers-lib/src/ui/native.rs` `NativeDriver`, `spawn_headless` | `NativeDriver::tick`, from a window or a background task | `Tick::quit` |
| egui window | `liquers-lib/src/egui/app.rs` `run_window` (feature `egui`) | every frame, and every `poll_interval` while hidden | *Quit* closes the window |
| Python | `liquers-py/src/ui.rs` `lq.UI` | a background `spawn_headless` task, or the window of `UI.run()` | *Quit* closes the window |

`NativeDriver::tick` runs the runner once and reports a `Tick`: the invalidation, the status
events (`RunnerEvent`), a quit request (`AppRunner::take_quit_request`), and whether the model
**settled** (no message waiting, no node pending, no evaluation in flight). A host that changes
the model from another thread increments the driver's change counter after the change; a settled
tick whose `changes` has reached that value has seen it. `HeadlessHandle::stop` returns the driver,
so a model can move from the background to a window and back (the Python host does so).

`run_window` must be called on the main thread and outside a Tokio runtime; it returns an `Error`
instead of panicking when it cannot open a window, and refuses a second window while one is open.
A `WindowCloser` closes it from any thread, and an `on_frame` hook sees each tick with no
`AppState` lock held and may close it. A submitted action is awaited inside a tick, so a slow one
delays the next tick and freezes the window meanwhile (`WEB-UI-FREEZES-WHILE-A-QUERY-AWAITS`).

**The `ui` section.** A configuration document's `ui:` section (`ui::theme::UiConfig`:
`theme` — `default` or a key or query of a theme YAML, reloaded when it changes; `mode` — `dark`,
`light` or `system`; `density` — `comfortable` or `compact`) reaches a host as
`WindowOptions::with_ui` for `run_window` (a `system` mode follows egui's system theme while the
window is open), `NativeDriver::with_ui_config` / `AppRunner::with_ui_config`, `MountOptions.ui`
in the browser (a `system` mode follows `prefers-color-scheme`), and the Python configuration's
`ui` section for the window of `UI.run()`. Every `UIContext` of the host reads the same
`ThemeCell`.

The Python host's contract (delivery of status callbacks, `context.element`, lifetime) is
`PYTHON_INTEGRATION.md` §18.

## Use Cases

Use cases drive interface design by identifying common operations and interaction patterns.

### Use Case 1: Orthodox Commander/Explorer

**Goal**: Two-pane file browser for navigating key-based hierarchical structures (store/assets).

#### Initial Setup (Query-Driven)

Launch query:
```
/data/folder1/-/orthodox_commander
```

This creates:
- Parent container element (handle: auto-generated u64)
- Two child pane elements:
  - Left pane: `query = /data/folder1/-/orthodox_commander_list`
  - Right pane: `query = /data/folder1/-/orthodox_commander_list`
- Both panes start with same key (different keys possible via saved presets)

#### Rendering Pipeline

1. Each pane evaluates its query: `/data/folder1/-/orthodox_commander_list`
2. Query returns either:
   - **Direct**: `UiWidget` (DirectoryListWidget) → display immediately
   - **Indirect**: Other value (DataFrame, text) → apply generic "show" transformation → UiWidget
3. Widget renders in platform-specific manner (egui, web)

#### Widget Structure with Event Queries

DirectoryListWidget contains queries as event callbacks:

```rust
#[derive(Serialize, Deserialize, Clone)]
pub struct DirectoryListWidget {
    pub items: Vec<DirectoryItem>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct DirectoryItem {
    pub name: String,
    pub key: String,           // e.g., "/data/folder1"
    pub is_directory: bool,
    pub on_click: Query,       // Query as event callback
}
```

Example items:
```rust
vec![
    DirectoryItem {
        name: "..".to_string(),
        key: "/data".to_string(),
        is_directory: true,
        on_click: parse_query("/data/-/orthodox_commander_list/-/set_current"),
    },
    DirectoryItem {
        name: "subfolder".to_string(),
        key: "/data/folder1/subfolder".to_string(),
        is_directory: true,
        on_click: parse_query("/data/folder1/subfolder/-/orthodox_commander_list/-/set_current"),
    },
    DirectoryItem {
        name: "file.csv".to_string(),
        key: "/data/folder1/file.csv".to_string(),
        is_directory: false,
        on_click: parse_query("/data/folder1/file.csv/-/view_file/-/set_sibling(1)"),
    },
]
```

#### Interaction Patterns

**1. Navigate folder (in same pane):**
- User clicks: "subfolder"
- Platform executes: `/data/folder1/subfolder/-/orthodox_commander_list/-/set_current`
- `set_current` command:
  - Accesses current element handle via payload
  - Updates current element's query to `/data/folder1/subfolder/-/orthodox_commander_list`
  - Triggers re-render of pane
- Result: Left pane displays subfolder contents

**2. Navigate up (parent directory):**
- User clicks: ".."
- Platform executes: `/data/-/orthodox_commander_list/-/set_current`
- Effect: Current pane's query updated to parent key
- Result: Pane displays parent directory

**3. View file (in sibling pane):**
- User clicks: "file.csv"
- Platform executes: `/data/folder1/file.csv/-/view_file/-/set_sibling(1)`
- `set_sibling(1)` command:
  - Accesses current element handle via payload
  - Navigates to sibling (offset +1)
  - Updates sibling element's query to `/data/folder1/file.csv/-/view_file`
  - Triggers re-render of sibling pane
- Result: Right pane displays file content (table/chart/text widget)

#### Operations Identified

- `set_current` - Update current element's query, trigger re-render
- `set_sibling(offset: isize)` - Update sibling element's query by offset

#### Design Notes

- **Queries as callbacks**: Event handlers are queries, not closures. Platform-independent, serializable.
- **Widget state persistence**: DirectoryListWidget is serializable. Can be saved as application preset (handles renumbered on import).
- **Fallback rendering**: If query returns non-widget value, apply generic "show" transformation.
- **Query chaining**: Event queries can chain multiple commands (e.g., `/key/-/process/-/update_target`)

#### Open Questions

- Query update semantics: Should updating element's query auto-trigger re-evaluation, or require explicit render command?
  - **Decision**: Probably auto-invalidate cached widget when query changes
- Navigation history: Back/undo functionality - per element, per window, or not at all?
  - **Deferred**: Different UI patterns need different semantics (explored in tab view use case)

#### Notes

- `-R-key` syntax: Key reference mechanism defined in `liquers-core/src/plan.rs`
- Show transformation: Implemented in `plan.rs` evaluation pipeline as Action/Evaluate steps

---

### Use Case 2: Tab View

**Goal**: Container with multiple independent views, only one visible at a time. Each tab can contain arbitrary UI structure (orthodox commander, single pane, dashboard, etc.).

#### Structure

```
TabContainer (handle: 100, active_child: 457)
  ├─ Tab 1 (handle: 456, query: /data/project1/-/orthodox_commander)
  ├─ Tab 2 (handle: 457, query: /data/project2/-/listdir)
  └─ Tab 3 (handle: 458, query: /reports/-/dashboard)
```

**Active tab state**: Stored in parent container (`active_child: 457`)

#### Initialization

Typically created via **preset** (saved UI configuration):

```json
{
  "element_type": "TabContainer",
  "layout": { "Tabs": { "active": 1 } },
  "children": [
    {
      "query": "/data/project1/-/orthodox_commander",
      "label": "Project 1"
    },
    {
      "query": "/data/project2/-/listdir",
      "label": "Project 2"
    },
    {
      "query": "/reports/-/dashboard",
      "label": "Reports"
    }
  ]
}
```

On load:
1. Create TabContainer element
2. Create child elements with specified queries
3. Set active tab index
4. Evaluate visible tab's query

#### Query vs Widget Duality

**Fundamental principle**: Each element stores both query (generative) and widget (cached result).

```rust
struct UiElement {
    handle: u64,
    query: Query,                    // How to produce content
    cached_widget: Option<Widget>,   // Last evaluation result
    // ...
}
```

**Evaluation flow:**
1. Element created with query
2. Query evaluated → produces widget
3. Widget cached in element
4. Subsequent renders use cached widget (unless invalidated)

**Preset Serialization (Hybrid Model)**:
- **Save**: Both query and widget
- **Load**: Restore widget if present, fallback to re-evaluating query
- **Widget serialization rules**:
  - ✅ Serialize: Identity (keys, config, layout preferences)
  - ❌ Don't serialize: Content (fetched data, computed results)
  - Widget responsible for self-refresh after deserialization

**Example - DirectoryListWidget serialization:**
```rust
#[derive(Serialize, Deserialize)]
struct DirectoryListWidget {
    pub key: String,                        // ✅ Serialize: which directory
    pub items: Vec<DirectoryItem>,          // ❌ Skip: fetched content
    pub sort_order: SortOrder,              // ✅ Serialize: user preference

    #[serde(skip)]
    pub items: Vec<DirectoryItem>,          // Refresh on load
}
```

**Query invalidation**: When element's query is updated, cached widget is auto-invalidated and re-evaluated.

#### Tab Operations

**Switch tab** (user clicks tab or uses keyboard shortcut):
```
/-/switch_tab-2
```
- Updates parent's `active_child` to index 2
- Triggers render of newly active tab
- Previously active tab remains in memory (cached widget preserved)

**Add new tab**:
```
/-/add_tab-query("/data/new_project/-/listdir")
```
- Creates new child element with specified query
- Evaluates query → generates widget
- Optionally switches to new tab

**Close tab**:
```
/-/close_tab-1
```
- Removes child element at index 1
- Adjusts active index if necessary
- Destroyed element and widget freed

**Rename tab**:
Tab labels can be specified via:
- Preset configuration (`"label": "Project 1"`)
- Command metadata (query's filename/label metadata)
- Explicit command: `/-/set_tab_label-1-"New Name"`

#### Active Element Pattern (General)

Tab view reveals a **universal active element pattern**:

**Global active**: Single element receiving keyboard input (application-wide)
- Only one element is globally active at any time
- Arrow keys, Enter, etc. routed to this element

**Local active**: Widgets track their own active child
- Orthodox commander: which pane is active (responds to arrow keys)
- Tab container: which tab is visible
- Form: which input field has focus

**Key navigation behaviors**:

1. **Window-scoped Tab cycling**:
   ```
   /-/next_sibling    # Tab key: cycle within current container
   /-/prev_sibling    # Shift+Tab: cycle backward
   ```
   - Orthodox commander: Tab switches between left/right panes within that window
   - Stays within current container boundaries

2. **Application-scoped cycling**:
   ```
   /-/next_active     # Cycle through all activable elements
   /-/prev_active     # Cycle backward globally
   ```
   - Cycles across all containers
   - Example: Tab through left pane A → right pane A → left pane B → right pane B

**Active element storage**: Implementation-dependent
- Could be in parent container: `TabContainer {active_child: 457}`
- Could be in children: `Tab {is_active: true}`
- Could be global payload: `AppState {active_element: 457}`

#### Navigation History (Deferred)

**Problem**: In orthodox commander, viewing a file in right pane changes its query. User may want to "go back" to directory list.

**Potential solutions**:
- **Undo stack per element**: Traditional undo/redo (but deep chains are unergonomic)
- **Primary/secondary query**: Persistent base + temporary overlay (supports quick "back to home")
- **Named views**: Explicit mode switching between predefined views
- **No history**: Just navigate forward (midnight commander model)

**Decision**: Different UI patterns need different semantics. Don't bake one model into `UiElement`. Instead:
- Provide command primitives: `push_query`, `pop_query`, `pop_to_root`, `set_overlay`, `clear_overlay`
- Let widgets/commands choose appropriate model for their use case
- Orthodox commander could use overlay model (view as temporary)
- Browser-like explorer could use history stack

#### Operations Identified

- `switch_tab-index` - Change active child in container
- `add_tab-query` - Add new child element
- `close_tab-index` - Remove child element
- `set_tab_label-index-label` - Update tab metadata
- `next_sibling` / `prev_sibling` - Cycle active within container (window-scoped)
- `next_active` / `prev_active` - Cycle active across all containers (application-scoped)
- `set_active-handle` - Explicitly set global active element

#### Design Notes

- **Arbitrary nesting**: Tabs can contain orthodox commanders, which can be inside other tabs
- **Lazy evaluation**: Inactive tabs' queries not re-evaluated unless explicitly invalidated
- **State preservation**: Switching away from tab preserves cached widget (instant return)
- **Preset flexibility**: Same preset can be loaded multiple times with different handles

---

## Operations Summary (Work in Progress)

Candidate universal operations identified across use cases:

**Element Query Management:**
1. `set_current-query` - Update current element's query (orthodox commander navigation)
2. `set_sibling-offset-query` - Update sibling's query (orthodox commander file view)

**Active Element Management:**
3. `set_active-handle` - Set global active element
4. `next_sibling` / `prev_sibling` - Cycle within container (Tab key)
5. `next_active` / `prev_active` - Cycle across all containers

**Container Management:**
6. `add_child-query` - Add new child element (add tab, split pane)
7. `remove_child-index` - Remove child element (close tab, merge pane)

**Navigation History (Deferred):**
- `push_query-query` / `pop_query` / `pop_to_root` - History stack
- `set_overlay-query` / `clear_overlay` - Primary/secondary query model

**Goal**: Finalize ~5 universal operations that cover majority of use cases. Continue with more use cases to validate.

## Implementation Plan

1. **liquers-core**: Add `app_state` and `current_element` to `Context`
2. **liquers-lib**: `AppState`, `UiElement`, `ExtValue::UiWidget`, navigation methods
3. **liquers-egui**: Platform commands read AppState, render with egui, execute event queries
4. **liquers-web**: Platform commands render AppState as HTML/WASM

## Open Questions

1. Should `Context.app_state` be `Option` (UI-only) or always present?
2. How to handle widget state updates (polling vs events)?
3. Do we need standard widget types or fully platform-specific?

## History

| Date | Change | Source |
|---|---|---|
| 2026-12-22 | §Editors: a conflict ends the Live preview; `EditorElement::with_reload_on_change` drops pending edits on a change elsewhere. | DPL issue `LIQUERS-EDITOR-CONFLICT-LEAVES-THE-PREVIEW` |
| 2026-11-23 | §Editors: Node arguments — `NodeSelector`, `AppMessage::NodeContext` / `RenameData`, `EditorCommand::RenameNode`. | `design/recipe-tree/` |
| 2026-03-02 | Present at repository import; content unchanged since. Not reviewed against the implementation. | migration |
| 2026-10-30 | Event Handling: implemented UI events (`UIEvent`, `data-lq-*` markup, keyboard precedence, limits). Only that section was reviewed against the implementation. | ui-events |
| 2026-11-11 | Hosts: the native driver, the egui window and the Python host; reviewed against the implementation (that section only). | `design/egui-native-app/`, `design/liquers-py-ui/`, `design/liquers-py-ui-window/` |
| 2026-11-16 | Value Integration: element-owned values are memory accessors; binding is left to the UI designs. Only that subsection was reviewed. | `design/settable-value-accessor/` |
| 2026-11-17 | Editors: the editor element, its binding and message protocol, edits and renderers; UI events gain `Change(field)`. Those sections reviewed against the implementation. | `design/query-pipeline-editor/` |
| 2026-11-21 | Editors: modes, cards, the egui keymap and Ctrl+J, theme and icons; Hosts: the `ui` section. Those parts reviewed against the implementation. | `design/query-editor-ergonomics/` |
| 2026-11-22 | Editors: links the new theme reference. | `design/query-editor-ergonomics/` |
| 2026-11-23 | Editors: no outline or part titles in Advanced mode, one card open on entering it, argument help and defaults in hovers only, Ctrl+J opens Advanced mode on another step; the query console's editor panel is a side column behind a pencil button and does not repeat the query. Those parts reviewed against the implementation. | — |
| 2026-11-24 | Editors: "Add key…" on a query with no key; the console's panel keeps "Add action…". `UIElement::scrolls_itself` lets the console draw a self-scrolling element (Markdown) without a second scroll area. Those parts reviewed against the implementation. | — |
| 2026-11-24 | Editors: recipe editors — `RecipesElement` / `RecipeElement`, `lui/recipes_editor` / `lui/recipe_editor`, `AppMessage::Evaluate` / `SaveAs`, the `NodeContext` asset information, formats and notice. That subsection reviewed against the implementation. | `design/recipes-editor/` |
| 2026-11-24 | Editors: update modes (On demand, Live preview, Apply immediately), Undo / Redo, ✓ beside the query field, `host_controls`; the query console's update modes, debounce, typed-text validation, `ValueDisplay` (no flicker, status bar, dimming, preview frame), expiry by mode, Browse in the panel, `schedule_event` (`design/query-update-modes/` Part A). Those parts reviewed against the implementation. | — |
| 2026-11-24 | Editor element modes and Live preview through `AppMessage::Preview` (recipe folder as `cwd`, `lq:preview-end`), the `mode` arguments, mode names `on_demand` / `preview` / `immediate`, the value display adopting a re-pointed query (`design/query-update-modes/` Part B). Those parts reviewed against the implementation. | — |
| 2026-11-26 | Recipe editors: New adds an empty `.node` node, used names are made unique, a query without a filename keeps the node's, the invalid-tree notice, the unsaved marker, Phosphor toolbar icons. That subsection reviewed against the implementation. | `design/strict-tree-editing/` |
| 2026-12-06 | Editors and Recipe editors: the stored form (`StoredForm`: keep, pipeline, auto with a limit), the `query_form` / `max_query_length` arguments, the panel's setting, recipes with both a pipeline and a query. Those paragraphs reviewed against the implementation. | `design/editor-query-form/` |
| 2026-12-06 | Editors: editor and preview panes (`SplitLayout`, `show_split`, `split_html`, `lq:split`, the editor's and the console's toggles and saved fields). That paragraph reviewed against the implementation. | `design/editor-preview-split/` |
| 2026-11-26 | Recipe editors: the open command (`lui/recipes_editor` `namespace` / `command`, `RecipesCommand::Edit`, `rc:edit`, marked rows). That paragraph reviewed against the implementation. | `design/recipes-editor-open-action/` |
| 2026-12-07 | `UIElement::fits_window_to_content`: a `windows` layout's egui window fits its content and is not resizable. | `issues/UI-WINDOWS-LAYOUT-CANNOT-FIT-A-WINDOW-TO-ITS-CONTENT.md` |
| 2026-12-22 | Recipe editors: the view command (`RecipesElement::with_view_command`, the row menu's View). That paragraph reviewed against the implementation. | `design/recipes-editor-view-command/` |
