//! Web backend entry points: SSR rendering (all targets) and, on wasm, the browser mount and its
//! driver loop.
//!
//! # Main components
//!
//! - [`render_app_ssr`]: every root of an `AppState` as one HTML fragment, on every target.
//! - On `wasm32` with `webui`: `mount_web` / `MountHandle` (the browser mount, its click, change
//!   and keydown listeners and the per-tick DOM patch) and `MountOptions`, whose `ui` field is the
//!   `ui:` configuration section. The theme is written as a `<style id="lq-theme">` of CSS
//!   custom properties ([`crate::ui::theme::Theme::to_css`]) and rewritten when the theme
//!   generation changes; a `system` mode follows `prefers-color-scheme`.
//!
//! # Where it is used
//!
//! - `liquers-web`'s `mountUI`, the `examples-web` demos and native SSR tests.
//!
//! # Related concepts
//!
//! - `crate::ui::runner::AppRunner`: the runner the driver loop runs; `crate::ui::web::editor`:
//!   the editor HTML whose events (`ed:…`) the listeners send back.
//!
//! # Examples
//!
//! ```
//! use std::sync::Arc;
//! use liquers_lib::ui::{AppState, DirectAppState};
//!
//! let state: Arc<tokio::sync::Mutex<dyn AppState>> = Arc::new(tokio::sync::Mutex::new(DirectAppState::new()));
//! let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
//! let html = runtime.block_on(liquers_lib::ui::web::app::render_app_ssr(&state)).unwrap();
//! assert!(html.is_empty());
//! ```

use std::sync::Arc;

use liquers_core::error::Error;

use crate::ui::app_state::AppState;

/// Server-side entry point. Locks `app_state`, renders every root via `render_element_web`,
/// and returns the concatenated HTML fragment (non-interactive; `data-lq-action` attributes
/// remain for a future hydration script). Available on all targets.
pub async fn render_app_ssr(
    app_state: &Arc<tokio::sync::Mutex<dyn AppState>>,
) -> Result<String, Error> {
    let state = app_state.lock().await;
    let mut html = String::new();
    for root in state.roots() {
        html.push_str(&super::render_element_web(root, &*state));
    }
    Ok(html)
}

// ─── Browser driver (wasm only) ─────────────────────────────────────────────

#[cfg(all(feature = "webui", target_arch = "wasm32"))]
mod browser {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use wasm_bindgen::prelude::*;
    use wasm_bindgen::JsCast;

    use liquers_core::context::{EnvRef, Environment};
    use liquers_core::error::Error;

    use crate::ui::action::{dispatch_action, UiAction};
    use crate::ui::app_state::{AppState, Invalidation, UIChange};
    use crate::ui::event::{UIEvent, UIEventKind};
    use crate::ui::handle::UIHandle;
    use crate::ui::message::{AppMessage, AppMessageReceiver, AppMessageSender};
    use crate::ui::payload::{SimpleUIPayload, UIPayload};
    use crate::ui::runner::{AppRunner, RunnerEvent};
    use crate::ui::shortcuts::KeyboardShortcut;
    use crate::ui::theme::{Density, IconCache, ThemeCell, ThemeMode, ThemeState, UiConfig};
    use crate::ui::ui_context::UIContext;
    use crate::ui::web::keys::{route_keydown, KeyPress, KeyRoute, KeyTarget};
    use crate::value::Value;

    /// Owns a mount: its root element, its delegated event listeners and its driver loop.
    ///
    /// [`MountHandle::stop`] (and dropping the handle) removes the `click` listener from the root
    /// and the `keydown` listener from the target it was added to (the document), empties the
    /// root, and makes the driver loop return at its next check, which drops the runner, its
    /// environment and its `AppState` clone. A headless mount ([`run_headless`]) has no DOM part;
    /// stopping it only ends the loop.
    pub struct MountHandle {
        dom: Option<DomParts>,
        stopped: Rc<Cell<bool>>,
    }

    /// The DOM a browser mount attached to.
    struct DomParts {
        root: web_sys::Element,
        key_target: web_sys::EventTarget,
        click: Closure<dyn FnMut(web_sys::Event)>,
        keydown: Closure<dyn FnMut(web_sys::Event)>,
        change: Closure<dyn FnMut(web_sys::Event)>,
        pointer: Closure<dyn FnMut(web_sys::Event)>,
    }

    impl MountHandle {
        /// Stops the mount. Idempotent.
        pub fn stop(&self) {
            if self.stopped.replace(true) {
                return;
            }
            if let Some(dom) = &self.dom {
                let _ = dom.root.remove_event_listener_with_callback(
                    "click",
                    dom.click.as_ref().unchecked_ref(),
                );
                let _ = dom.key_target.remove_event_listener_with_callback(
                    "keydown",
                    dom.keydown.as_ref().unchecked_ref(),
                );
                let _ = dom.root.remove_event_listener_with_callback(
                    "change",
                    dom.change.as_ref().unchecked_ref(),
                );
                for kind in SPLIT_POINTER_EVENTS {
                    let _ = dom.root.remove_event_listener_with_callback(
                        kind,
                        dom.pointer.as_ref().unchecked_ref(),
                    );
                }
                dom.root.set_inner_html("");
            }
        }

        /// Whether the mount is still running (not stopped).
        pub fn is_running(&self) -> bool {
            !self.stopped.get()
        }
    }

    impl Drop for MountHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// Options of [`mount_web_with`].
    pub struct MountOptions<E: Environment> {
        /// The environment the runner starts with.
        pub envref: EnvRef<E>,
        /// Called before each tick. An environment that differs from the runner's (by `Arc`
        /// identity) replaces it for later evaluations, so a mount follows a rebuilt environment.
        pub current_env: Option<Box<dyn FnMut() -> Option<EnvRef<E>>>>,
        /// Called after each tick with the tick's runner events, the DOM updated and no lock held.
        pub on_tick: Option<Box<dyn FnMut(Vec<RunnerEvent>)>>,
        /// The `ui` section: theme, mode and density (`query-editor-ergonomics`, AC-16). The
        /// mount writes the theme as `<style id="lq-theme">` and rewrites it when a theme given
        /// by key changes. `None` is the built-in theme following the system's mode.
        pub ui: Option<UiConfig>,
    }

    impl<E: Environment> MountOptions<E> {
        /// Options with only an environment.
        pub fn new(envref: EnvRef<E>) -> Self {
            MountOptions {
                envref,
                current_env: None,
                on_tick: None,
                ui: None,
            }
        }
    }

    fn read_input_value(input_id: &str) -> Option<String> {
        let doc = web_sys::window()?.document()?;
        let el = doc.get_element_by_id(input_id)?;
        el.dyn_into::<web_sys::HtmlInputElement>()
            .ok()
            .map(|i| i.value())
    }

    /// Walk up from `node` to the nearest `ui-element-{n}` and parse its handle.
    fn nearest_element_handle(node: &web_sys::Element) -> Option<UIHandle> {
        let el = node.closest("[id^=\"ui-element-\"]").ok().flatten()?;
        el.id()
            .strip_prefix("ui-element-")
            .and_then(|n| n.parse::<u64>().ok())
            .map(UIHandle)
    }

    /// Delegated click handler. An editable node (an input clicked to place the caret) is never
    /// an activation. Otherwise the nearest `data-lq-event` sends a UI event to its owning
    /// element, and the nearest `data-lq-action` runs its `UiAction`.
    fn dispatch_click(ev: &web_sys::Event, ctx: &UIContext) {
        let target = match ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            Some(t) => t,
            None => return,
        };
        if is_editable(&target) {
            return;
        }
        let node = match target
            .closest("[data-lq-event],[data-lq-action]")
            .ok()
            .flatten()
        {
            Some(n) => n,
            None => return,
        };
        let dispatched = match node
            .get_attribute("data-lq-event")
            .and_then(|name| UIEventKind::from_name(&name))
        {
            Some(kind) => send_field_event(&node, kind, ctx),
            None => run_action(&node, ctx),
        };
        if dispatched {
            ev.prevent_default();
        }
    }

    /// The pointer events a boundary drag listens to on the root (a captured pointer's events
    /// reach the handle, and bubble to the root).
    const SPLIT_POINTER_EVENTS: [&str; 4] =
        ["pointerdown", "pointermove", "pointerup", "pointercancel"];

    /// A drag of the boundary between an editor and its preview, in progress.
    struct SplitDrag {
        split: web_sys::HtmlElement,
        side: crate::ui::split::SplitSide,
        start_pos: f64,
        start_size: f64,
        size: f64,
    }

    /// Moves the boundary of a `.lq-split` while the pointer is down on its handle, without a
    /// re-render, and sends `SPLIT_EVENT` with the size when it is released, so the element keeps
    /// it (design `editor-preview-split`).
    fn dispatch_split_pointer(
        ev: &web_sys::Event,
        drag: &Rc<std::cell::RefCell<Option<SplitDrag>>>,
        ctx: &UIContext,
    ) {
        use crate::ui::split::{SplitSide, MIN_EDITOR, MIN_PREVIEW, SPLIT_EVENT};
        let Some(pointer) = ev.dyn_ref::<web_sys::PointerEvent>() else {
            return;
        };
        let along = |side: SplitSide| {
            if side.is_horizontal() {
                f64::from(pointer.client_x())
            } else {
                f64::from(pointer.client_y())
            }
        };
        match ev.type_().as_str() {
            "pointerdown" => {
                let Some(handle) = ev
                    .target()
                    .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                    .filter(|t| t.class_list().contains("lq-split-handle"))
                else {
                    return;
                };
                let Some(split) = handle
                    .parent_element()
                    .and_then(|p| p.dyn_into::<web_sys::HtmlElement>().ok())
                else {
                    return;
                };
                let side = match split.get_attribute("data-lq-split").as_deref() {
                    Some("right") => SplitSide::Right,
                    Some("top") => SplitSide::Top,
                    Some("bottom") => SplitSide::Bottom,
                    Some(_) | None => SplitSide::Left,
                };
                let Some(editor) = split
                    .query_selector(":scope > .lq-split-editor")
                    .ok()
                    .flatten()
                else {
                    return;
                };
                let rect = editor.get_bounding_client_rect();
                let start_size = if side.is_horizontal() {
                    rect.width()
                } else {
                    rect.height()
                };
                let _ = handle.set_pointer_capture(pointer.pointer_id());
                let _ = split.class_list().add_1("lq-split-dragging");
                *drag.borrow_mut() = Some(SplitDrag {
                    split,
                    side,
                    start_pos: along(side),
                    start_size,
                    size: start_size,
                });
                ev.prevent_default();
            }
            "pointermove" => {
                let mut state = drag.borrow_mut();
                let Some(d) = state.as_mut() else {
                    return;
                };
                let delta = along(d.side) - d.start_pos;
                let delta = match d.side {
                    SplitSide::Left | SplitSide::Top => delta,
                    SplitSide::Right | SplitSide::Bottom => -delta,
                };
                let whole = d.split.get_bounding_client_rect();
                let whole = if d.side.is_horizontal() {
                    whole.width()
                } else {
                    whole.height()
                };
                let max = (whole - f64::from(MIN_PREVIEW)).max(f64::from(MIN_EDITOR));
                d.size = (d.start_size + delta).clamp(f64::from(MIN_EDITOR), max);
                let _ = d
                    .split
                    .style()
                    .set_property("--lq-split-size", &format!("{}px", d.size.round()));
                ev.prevent_default();
            }
            "pointerup" | "pointercancel" => {
                let Some(d) = drag.borrow_mut().take() else {
                    return;
                };
                let _ = d.split.class_list().remove_1("lq-split-dragging");
                if let Some(owner) = nearest_element_handle(&d.split) {
                    let event = UIEvent::new(UIEventKind::Named(SPLIT_EVENT.to_string()))
                        .with_field("size", Value::from(format!("{}", d.size.round())));
                    ctx.send_ui_event(owner, event);
                }
            }
            _ => {}
        }
    }

    /// Delegated change handler: a field declaring `data-lq-event="change:<field>"` (a checkbox,
    /// a selector) sends `UIEventKind::Change` with the owning element's field values.
    fn dispatch_change(ev: &web_sys::Event, ctx: &UIContext) {
        let target = match ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            Some(t) => t,
            None => return,
        };
        match target
            .get_attribute("data-lq-event")
            .and_then(|name| UIEventKind::from_name(&name))
        {
            Some(kind @ UIEventKind::Change(_)) => {
                send_field_event(&target, kind, ctx);
            }
            Some(UIEventKind::Submit) | Some(UIEventKind::Named(_)) | None => {}
        }
    }

    /// Delegated keydown handler: `route_keydown` decides between a field's declared event, a
    /// menu shortcut and the browser. The default is prevented only when something ran.
    fn dispatch_keydown(ev: &web_sys::Event, ctx: &UIContext, root: &web_sys::Element) {
        let ke = match ev.dyn_ref::<web_sys::KeyboardEvent>() {
            Some(ke) => ke,
            None => return,
        };
        let target = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok());
        // A field outside this mount is still a field (typing there stays native), but only a
        // node inside the mount can declare an event for one of our elements.
        let event_name = target
            .as_ref()
            .filter(|t| root.contains(Some(t.as_ref())))
            .and_then(|t| t.get_attribute("data-lq-event"));
        let key = ke.key();
        let code = ke.code();
        let press = KeyPress {
            key: &key,
            code: &code,
            command: ke.ctrl_key() || ke.meta_key(),
            alt: ke.alt_key(),
            shift: ke.shift_key(),
            composing: ke.is_composing(),
        };
        let key_target = KeyTarget {
            editable: target.as_ref().map(is_editable).unwrap_or(false),
            single_line: target.as_ref().map(is_single_line).unwrap_or(false),
            event: event_name.as_deref(),
        };
        let dispatched = match route_keydown(&press, &key_target) {
            KeyRoute::FieldEvent(kind) => match &target {
                Some(t) => send_field_event(t, kind, ctx),
                None => false,
            },
            KeyRoute::Shortcut(shortcut) => run_shortcut(root, &shortcut, ctx),
            KeyRoute::Native => false,
        };
        if dispatched {
            ev.prevent_default();
        }
    }

    fn is_editable(el: &web_sys::Element) -> bool {
        match el.tag_name().as_str() {
            "INPUT" | "TEXTAREA" | "SELECT" => true,
            _ => el
                .dyn_ref::<web_sys::HtmlElement>()
                .map(|h| h.is_content_editable())
                .unwrap_or(false),
        }
    }

    /// A single-line text `<input>` (not a checkbox, button, …), where Enter can be claimed.
    fn is_single_line(el: &web_sys::Element) -> bool {
        match el.dyn_ref::<web_sys::HtmlInputElement>() {
            Some(input) => matches!(
                input.type_().as_str(),
                "" | "text" | "search" | "url" | "email" | "tel" | "password" | "number"
            ),
            None => false,
        }
    }

    /// Send `kind` to the element owning `node`, with the live values of the `data-lq-field`s
    /// that element owns directly (fields of nested elements belong to those elements).
    fn send_field_event(node: &web_sys::Element, kind: UIEventKind, ctx: &UIContext) -> bool {
        let owner = match nearest_element_handle(node) {
            Some(h) => h,
            None => return false,
        };
        let mut event = UIEvent::new(kind);
        let owner_node = node
            .closest(&format!("#ui-element-{}", owner.0))
            .ok()
            .flatten();
        if let Some(owner_node) = owner_node {
            if let Ok(fields) = owner_node.query_selector_all("[data-lq-field]") {
                for i in 0..fields.length() {
                    let field = match fields
                        .item(i)
                        .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
                    {
                        Some(f) => f,
                        None => continue,
                    };
                    if nearest_element_handle(&field) != Some(owner) {
                        continue;
                    }
                    let name = match field.get_attribute("data-lq-field") {
                        Some(n) => n,
                        None => continue,
                    };
                    if let Some(value) = read_field_value(&field) {
                        event = event.with_field(name, Value::from(value));
                    }
                }
            }
        }
        ctx.send_ui_event(owner, event);
        true
    }

    /// The live text of an `<input>`, `<textarea>` or `<select>`; a checkbox reads `true` or
    /// `false`; `None` for anything else.
    fn read_field_value(field: &web_sys::Element) -> Option<String> {
        if let Some(input) = field.dyn_ref::<web_sys::HtmlInputElement>() {
            if input.type_() == "checkbox" {
                return Some(input.checked().to_string());
            }
            return Some(input.value());
        }
        if let Some(select) = field.dyn_ref::<web_sys::HtmlSelectElement>() {
            return Some(select.value());
        }
        field
            .dyn_ref::<web_sys::HtmlTextAreaElement>()
            .map(|t| t.value())
    }

    /// Run the first rendered node whose `data-lq-shortcut` parses to `shortcut`.
    fn run_shortcut(root: &web_sys::Element, shortcut: &KeyboardShortcut, ctx: &UIContext) -> bool {
        let nodes = match root.query_selector_all("[data-lq-shortcut]") {
            Ok(n) => n,
            Err(_) => return false,
        };
        for i in 0..nodes.length() {
            let node = match nodes
                .item(i)
                .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            {
                Some(n) => n,
                None => continue,
            };
            let matches = node
                .get_attribute("data-lq-shortcut")
                .and_then(|s| KeyboardShortcut::parse(&s).ok())
                .map(|s| &s == shortcut)
                .unwrap_or(false);
            if matches {
                return run_action(&node, ctx);
            }
        }
        false
    }

    /// Parse and dispatch the `data-lq-action` on `node` (reading the live input value for
    /// `Apply`). Returns false when the node carries no valid action.
    fn run_action(node: &web_sys::Element, ctx: &UIContext) -> bool {
        let json = match node.get_attribute("data-lq-action") {
            Some(a) => a,
            None => return false,
        };
        let action: UiAction = match serde_json::from_str(&json) {
            Ok(a) => a,
            Err(_) => return false,
        };
        match &action {
            UiAction::Apply {
                handle,
                input_id,
                query,
            } => {
                let value = read_input_value(input_id).unwrap_or_default();
                ctx.send_message(AppMessage::ApplyToInput {
                    handle: *handle,
                    input: value,
                    query: query.clone(),
                });
            }
            _ => dispatch_action(&action, ctx, nearest_element_handle(node)),
        }
        true
    }

    /// Re-render all roots into `root` via innerHTML — the whole-tree path.
    fn render_all_roots(root: &web_sys::Element, state: &dyn AppState) {
        let mut html = String::new();
        for r in state.roots() {
            html.push_str(&super::super::render_element_web(r, state));
        }
        root.set_inner_html(&html);
    }

    /// The focused element and, for a text field, its selection and what was typed in it —
    /// captured before markup is replaced so it can be put back afterwards.
    struct FocusSnapshot {
        element_id: String,
        selection: Option<(u32, u32)>,
        /// The field's typed value and the value its markup last rendered.
        draft: Option<(String, String)>,
    }

    fn capture_focus(doc: &web_sys::Document) -> Option<FocusSnapshot> {
        let active = doc.active_element()?;
        let element_id = active.id();
        if element_id.is_empty() {
            return None; // nothing to find it by after the replacement
        }
        let selection = active
            .dyn_ref::<web_sys::HtmlInputElement>()
            .and_then(
                |input| match (input.selection_start(), input.selection_end()) {
                    (Ok(Some(start)), Ok(Some(end))) => Some((start, end)),
                    _ => None,
                },
            );
        let draft = active
            .dyn_ref::<web_sys::HtmlInputElement>()
            .map(|input| (input.value(), input.default_value()));
        Some(FocusSnapshot {
            element_id,
            selection,
            draft,
        })
    }

    fn restore_focus(doc: &web_sys::Document, snapshot: &FocusSnapshot) {
        let element = match doc.get_element_by_id(&snapshot.element_id) {
            Some(el) => el,
            None => return, // the field is gone; nothing to restore
        };
        if let Some(html_el) = element.dyn_ref::<web_sys::HtmlElement>() {
            let _ = html_el.focus();
        }
        // Text typed but not yet sent survives a re-render that did not change the field's
        // rendered value (a timer, a snapshot): only the model's own change replaces it.
        if let (Some(input), Some((typed, rendered))) = (
            element.dyn_ref::<web_sys::HtmlInputElement>(),
            &snapshot.draft,
        ) {
            if input.default_value() == *rendered && input.value() != *typed {
                input.set_value(typed);
            }
        }
        if let (Some(input), Some((start, end))) = (
            element.dyn_ref::<web_sys::HtmlInputElement>(),
            snapshot.selection,
        ) {
            let _ = input.set_selection_range(start, end);
        }
    }

    /// Apply one recorded change to the DOM. Returns false to request the whole-tree fallback.
    ///
    /// Each change re-reads the current model rather than trusting the record, which is what makes
    /// a stale entry harmless — an element inserted and removed within the same batch is simply
    /// skipped.
    fn apply_change(root: &web_sys::Element, change: &UIChange, state: &dyn AppState) -> bool {
        let doc = match web_sys::window().and_then(|w| w.document()) {
            Some(d) => d,
            None => return false,
        };
        match change {
            UIChange::Inserted {
                parent,
                handle,
                index,
            } => insert_element_node(root, &doc, *parent, *handle, *index, state),
            UIChange::Removed { parent, handle } => {
                remove_element_node(&doc, *parent, *handle, state)
            }
            UIChange::Replaced { handle } => replace_element_markup(&doc, *handle, state),
        }
    }

    /// The node an element's children are rendered into: the mount root for a root element, else
    /// the node the parent marked with `data-lq-children="{parent}"`. `None` means the parent did
    /// not declare one, so its markup may depend on its child set and only a re-render is safe.
    fn children_container(
        root: &web_sys::Element,
        doc: &web_sys::Document,
        parent: Option<UIHandle>,
    ) -> Option<web_sys::Element> {
        match parent {
            None => Some(root.clone()),
            Some(p) => doc
                .query_selector(&format!("[data-lq-children=\"{}\"]", p.0))
                .ok()
                .flatten(),
        }
    }

    /// Insert one rendered element node, without disturbing its siblings.
    fn insert_element_node(
        root: &web_sys::Element,
        doc: &web_sys::Document,
        parent: Option<UIHandle>,
        handle: UIHandle,
        index: usize,
        state: &dyn AppState,
    ) -> bool {
        if !state.node_exists(handle) {
            return true; // inserted and removed again before the renderer looked
        }
        let dom_id = super::super::element_dom_id(Some(handle));
        if doc.get_element_by_id(&dom_id).is_some() {
            // Already materialized. One batch can insert an ancestor and its descendant — a
            // command adds a container, whose `init` then adds a child, all before the next tick.
            // Rendering the ancestor draws its whole subtree from the *final* model, so the
            // descendant is already in the DOM by the time its own record is applied; inserting
            // again would duplicate the id and leave a ghost node that a later removal misses.
            return true;
        }
        let container = match children_container(root, doc, parent) {
            Some(c) => c,
            // The parent's markup depends on its child set (or it has never been rendered):
            // re-render it instead.
            None => return fall_back_to_parent(doc, parent, state),
        };

        let markup = super::super::render_element_web(handle, state);
        let holder = match doc.create_element("div") {
            Ok(h) => h,
            Err(_) => return false,
        };
        holder.set_inner_html(&markup);
        let node = match holder.first_element_child() {
            Some(n) => n,
            // `render_element_web` always produces exactly one element; an empty result would mean
            // the renderer changed shape, and only a full render can be trusted then.
            None => return false,
        };

        let children = container.children();
        let result = match children.item(index as u32) {
            Some(before) => container.insert_before(&node, Some(&before)),
            // Index past the end (or an empty container): append.
            None => container.append_child(&node),
        };
        result.is_ok()
    }

    /// Remove one element's node. Siblings and the parent's own markup are untouched, which is
    /// what the parent asserted by declaring a child container.
    fn remove_element_node(
        doc: &web_sys::Document,
        parent: Option<UIHandle>,
        handle: UIHandle,
        state: &dyn AppState,
    ) -> bool {
        let dom_id = super::super::element_dom_id(Some(handle));
        match doc.get_element_by_id(&dom_id) {
            Some(node) => {
                // Only a declared container guarantees the parent's markup is child-independent.
                if parent.is_some()
                    && doc
                        .query_selector(&format!(
                            "[data-lq-children=\"{}\"]",
                            parent.map(|p| p.0).unwrap_or_default()
                        ))
                        .ok()
                        .flatten()
                        .is_none()
                {
                    return fall_back_to_parent(doc, parent, state);
                }
                node.remove();
                true
            }
            // Already absent — nothing to do.
            None => true,
        }
    }

    /// Re-render the parent element; `None` (a root) can only be handled by a whole-tree render.
    fn fall_back_to_parent(
        doc: &web_sys::Document,
        parent: Option<UIHandle>,
        state: &dyn AppState,
    ) -> bool {
        match parent {
            Some(p) => replace_element_markup(doc, p, state),
            None => false,
        }
    }

    /// Replace `#ui-element-{handle}`'s markup in place. False requests the whole-tree fallback.
    fn replace_element_markup(
        doc: &web_sys::Document,
        handle: UIHandle,
        state: &dyn AppState,
    ) -> bool {
        if !state.node_exists(handle) {
            return true; // removed since it was recorded — the parent's record covers it
        }
        let dom_id = super::super::element_dom_id(Some(handle));
        match doc.get_element_by_id(&dom_id) {
            Some(node) => {
                // Editor cards are `<details>`: keep the ones the user opened or closed.
                let cards = details_state(&node);
                node.set_outer_html(&super::super::render_element_web(handle, state));
                if let Some(new) = doc.get_element_by_id(&dom_id) {
                    restore_details_state(&new, &cards);
                }
                true
            }
            // Never rendered: only a full render can place it.
            None => false,
        }
    }

    /// The open state of each editor card (`details[data-path]`) under `node`.
    fn details_state(node: &web_sys::Element) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        if let Ok(list) = node.query_selector_all("details[data-path]") {
            for i in 0..list.length() {
                if let Some(e) = list
                    .item(i)
                    .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
                {
                    if let Some(path) = e.get_attribute("data-path") {
                        out.push((path, e.has_attribute("open")));
                    }
                }
            }
        }
        out
    }

    /// Reapplies [`details_state`] to the re-rendered element: a card keeps the open state the
    /// user gave it; a card that was not there before keeps the rendered one.
    fn restore_details_state(node: &web_sys::Element, cards: &[(String, bool)]) {
        if cards.is_empty() {
            return; // e.g. Simple mode before: Advanced mode starts from its own layout
        }
        let Ok(list) = node.query_selector_all("details[data-path]") else {
            return;
        };
        for i in 0..list.length() {
            let Some(e) = list
                .item(i)
                .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            else {
                continue;
            };
            let Some(path) = e.get_attribute("data-path") else {
                continue;
            };
            if let Some((_, open)) = cards.iter().find(|(p, _)| *p == path) {
                let _ = if *open {
                    e.set_attribute("open", "")
                } else {
                    e.remove_attribute("open")
                };
            }
        }
    }

    /// Apply an invalidation to the DOM, preserving focus and caret across the replacements.
    fn apply_invalidation(
        root: &web_sys::Element,
        app_state: &Arc<tokio::sync::Mutex<dyn AppState>>,
        invalidation: &Invalidation,
    ) {
        let state = match app_state.try_lock() {
            Ok(s) => s,
            // Records stay pending; the next tick applies them.
            Err(_) => return,
        };
        let doc = web_sys::window().and_then(|w| w.document());
        let focus = doc.as_ref().and_then(capture_focus);

        match invalidation {
            Invalidation::None => return,
            Invalidation::All => render_all_roots(root, &*state),
            Invalidation::Changes(changes) => {
                // A change that cannot be applied in place abandons the incremental path: a
                // half-updated page is worse than a redundant full render.
                for change in changes {
                    if !apply_change(root, change, &*state) {
                        render_all_roots(root, &*state);
                        break;
                    }
                }
            }
        }

        if let (Some(doc), Some(focus)) = (doc.as_ref(), focus.as_ref()) {
            restore_focus(doc, focus);
        }
    }

    /// Browser entry point. Attaches the delegated listeners, drives `AppRunner::run` on a
    /// timer loop, and re-renders what the model says changed. Returns a `MountHandle` the
    /// caller must keep alive: dropping it stops the mount.
    pub async fn mount_web<E>(
        root: web_sys::Element,
        envref: EnvRef<E>,
        app_state: Arc<tokio::sync::Mutex<dyn AppState>>,
        sender: AppMessageSender,
        receiver: AppMessageReceiver,
        initial_query: Option<String>,
    ) -> Result<MountHandle, Error>
    where
        E: Environment<Value = Value>,
        E::Payload: UIPayload + From<SimpleUIPayload>,
    {
        if let Some(q) = initial_query {
            let _ = sender.send(AppMessage::SubmitQuery {
                handle: None,
                query: q,
            });
        }
        mount_web_with(root, MountOptions::new(envref), app_state, sender, receiver).await
    }

    /// Writes the theme and the editor stylesheet into `<style id="lq-theme">` (created in the
    /// document head on first use), and the mode and density as attributes of `root`.
    fn write_theme(root: &web_sys::Element, state: &ThemeState, ui: &UiConfig) {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let css = format!(
            "{}{}{}",
            state.theme.to_css(),
            crate::ui::web::editor::EDITOR_CSS,
            crate::ui::web::split::SPLIT_CSS
        );
        let style = match doc.get_element_by_id("lq-theme") {
            Some(style) => Some(style),
            None => doc.create_element("style").ok().and_then(|style| {
                style.set_id("lq-theme");
                let parent = doc
                    .query_selector("head")
                    .ok()
                    .flatten()
                    .or_else(|| doc.body().map(Into::into))?;
                parent.append_child(&style).ok()?;
                Some(style)
            }),
        };
        if let Some(style) = style {
            style.set_text_content(Some(&css));
        }
        if ui.follows_system() {
            let _ = root.remove_attribute("data-lq-theme");
        } else {
            let mode = match state.mode {
                ThemeMode::Dark => "dark",
                ThemeMode::Light => "light",
            };
            let _ = root.set_attribute("data-lq-theme", mode);
        }
        let density = match state.density {
            Density::Comfortable => "comfortable",
            Density::Compact => "compact",
        };
        let _ = root.set_attribute("data-lq-density", density);
    }

    /// [`mount_web`] with options: an environment that can change while mounted, and a callback
    /// after each tick that receives the runner's status events.
    pub async fn mount_web_with<E>(
        root: web_sys::Element,
        options: MountOptions<E>,
        app_state: Arc<tokio::sync::Mutex<dyn AppState>>,
        sender: AppMessageSender,
        receiver: AppMessageReceiver,
    ) -> Result<MountHandle, Error>
    where
        E: Environment<Value = Value>,
        E::Payload: UIPayload + From<SimpleUIPayload>,
    {
        let MountOptions {
            envref,
            current_env,
            mut on_tick,
            ui,
        } = options;
        let ui = ui.unwrap_or_default();
        let cell = ui.cell(true); // the CSS follows the system's mode by itself
        let icons = IconCache::default();
        write_theme(&root, &cell.get(), &ui);
        let ctx = UIContext::new(app_state.clone(), sender.clone())
            .with_command_registry(envref.command_metadata_snapshot())
            .with_theme(cell.clone())
            .with_icon_cache(icons.clone());

        let click_ctx = ctx.clone();
        let click = Closure::wrap(Box::new(move |ev: web_sys::Event| {
            dispatch_click(&ev, &click_ctx);
        }) as Box<dyn FnMut(web_sys::Event)>);
        let keydown_ctx = ctx.clone();
        let keydown_root = root.clone();
        let keydown = Closure::wrap(Box::new(move |ev: web_sys::Event| {
            dispatch_keydown(&ev, &keydown_ctx, &keydown_root);
        }) as Box<dyn FnMut(web_sys::Event)>);
        let change_ctx = ctx.clone();
        let change = Closure::wrap(Box::new(move |ev: web_sys::Event| {
            dispatch_change(&ev, &change_ctx);
        }) as Box<dyn FnMut(web_sys::Event)>);
        root.add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .map_err(|_| Error::general_error("failed to attach click listener".to_string()))?;
        // Dragging the boundary of an editor and its preview (design `editor-preview-split`).
        let drag_state: Rc<std::cell::RefCell<Option<SplitDrag>>> =
            Rc::new(std::cell::RefCell::new(None));
        let drag_ctx = ctx.clone();
        let pointer = Closure::wrap(Box::new(move |ev: web_sys::Event| {
            dispatch_split_pointer(&ev, &drag_state, &drag_ctx);
        }) as Box<dyn FnMut(web_sys::Event)>);
        for kind in SPLIT_POINTER_EVENTS {
            root.add_event_listener_with_callback(kind, pointer.as_ref().unchecked_ref())
                .map_err(|_| {
                    Error::general_error("failed to attach pointer listener".to_string())
                })?;
        }
        root.add_event_listener_with_callback("change", change.as_ref().unchecked_ref())
            .map_err(|_| Error::general_error("failed to attach change listener".to_string()))?;
        // Keys go to the document, not the root: with nothing focused the browser targets
        // `<body>`, outside the root, and a menu shortcut must still work there.
        let key_target: web_sys::EventTarget = match web_sys::window().and_then(|w| w.document()) {
            Some(doc) => doc.into(),
            None => root.clone().into(),
        };
        key_target
            .add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())
            .map_err(|_| Error::general_error("failed to attach keydown listener".to_string()))?;

        let paint_root = root.clone();
        let paint_state = app_state.clone();
        let theme_cell = cell.clone();
        let theme_ui = ui.clone();
        let mut theme_generation = cell.get().generation;
        let after_run: Box<dyn FnMut(Invalidation, Vec<RunnerEvent>)> =
            Box::new(move |invalidation, events| {
                let theme = theme_cell.get();
                if theme.generation != theme_generation {
                    theme_generation = theme.generation;
                    write_theme(&paint_root, &theme, &theme_ui);
                }
                apply_invalidation(&paint_root, &paint_state, &invalidation);
                if let Some(f) = on_tick.as_mut() {
                    f(events);
                }
            });
        let stopped = spawn_driver_loop(
            envref,
            current_env,
            app_state,
            sender,
            receiver,
            after_run,
            Some((ui, cell, icons)),
        );

        Ok(MountHandle {
            dom: Some(DomParts {
                root,
                key_target,
                click,
                keydown,
                change,
                pointer,
            }),
            stopped,
        })
    }

    /// The driver loop shared by the browser and headless mounts: runs the runner, takes the
    /// tick's invalidation, and hands it with the tick's events to `after_run`, with no lock held.
    /// Returns the flag that stops it.
    fn spawn_driver_loop<E>(
        envref: EnvRef<E>,
        mut current_env: Option<Box<dyn FnMut() -> Option<EnvRef<E>>>>,
        app_state: Arc<tokio::sync::Mutex<dyn AppState>>,
        sender: AppMessageSender,
        receiver: AppMessageReceiver,
        mut after_run: Box<dyn FnMut(Invalidation, Vec<RunnerEvent>)>,
        theme: Option<(UiConfig, ThemeCell, IconCache)>,
    ) -> Rc<Cell<bool>>
    where
        E: Environment<Value = Value>,
        E::Payload: UIPayload + From<SimpleUIPayload>,
    {
        let stopped = Rc::new(Cell::new(false));
        let loop_stopped = stopped.clone();
        let mut current = envref.clone();
        let mut runner = AppRunner::new(envref, receiver, sender);
        if let Some((ui, cell, icons)) = theme {
            runner = runner.with_ui_config(&ui, cell).with_icon_cache(icons);
        }
        wasm_bindgen_futures::spawn_local(async move {
            loop {
                if loop_stopped.get() {
                    break;
                }
                if let Some(next) = current_env.as_mut().and_then(|f| f()) {
                    if !Arc::ptr_eq(&next.0, &current.0) {
                        runner.replace_envref(next.clone());
                        current = next;
                    }
                }
                let _ = runner.run(&app_state).await;
                // A stop made while `run` was awaiting must not paint into the emptied root.
                if loop_stopped.get() {
                    break;
                }
                // Rendering follows what the model says changed. `DirectAppState` starts at
                // `All`, so the first paint needs no special case; when the lock is busy the
                // records stay pending and are applied on a later tick.
                let invalidation = match app_state.try_lock() {
                    Ok(mut state) => state.take_invalidation(),
                    Err(_) => Invalidation::None,
                };
                // Events are drained every tick, also when nobody listens, so the outbox stays
                // empty.
                let events = runner.take_events();
                after_run(invalidation, events);
                if loop_stopped.get() {
                    break;
                }
                gloo_timers::future::TimeoutFuture::new(16).await;
            }
        });
        stopped
    }

    /// Options of [`run_headless`].
    pub struct HeadlessOptions<E: Environment> {
        /// The environment the runner starts with.
        pub envref: EnvRef<E>,
        /// As [`MountOptions::current_env`].
        pub current_env: Option<Box<dyn FnMut() -> Option<EnvRef<E>>>>,
        /// Called after each tick with what changed and the tick's runner events, with no lock
        /// held. The first tick of a fresh `DirectAppState` carries `Invalidation::All`.
        pub on_tick: Box<dyn FnMut(Invalidation, Vec<RunnerEvent>)>,
    }

    /// The driver of [`mount_web_with`] without a DOM: the caller renders, from the invalidation
    /// `on_tick` receives. User events reach elements as `AppMessage::UIEvent` on `sender`.
    pub async fn run_headless<E>(
        options: HeadlessOptions<E>,
        app_state: Arc<tokio::sync::Mutex<dyn AppState>>,
        sender: AppMessageSender,
        receiver: AppMessageReceiver,
    ) -> Result<MountHandle, Error>
    where
        E: Environment<Value = Value>,
        E::Payload: UIPayload + From<SimpleUIPayload>,
    {
        let HeadlessOptions {
            envref,
            current_env,
            on_tick,
        } = options;
        let stopped = spawn_driver_loop(
            envref,
            current_env,
            app_state,
            sender,
            receiver,
            on_tick,
            None,
        );
        Ok(MountHandle { dom: None, stopped })
    }
}

#[cfg(all(feature = "webui", target_arch = "wasm32"))]
pub use browser::{
    mount_web, mount_web_with, run_headless, HeadlessOptions, MountHandle, MountOptions,
};
