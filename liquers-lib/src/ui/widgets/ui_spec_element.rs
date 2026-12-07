//! UISpecElement - Flexible UI widget defined by YAML specification
//!
//! Supports menu bars, configurable layouts (horizontal, vertical, grid, tabs, windows),
//! and keyboard shortcuts. Children are created by init queries and arranged by layout.
//!
//! # Main components
//!
//! - [`UISpec`]: the parsed YAML: `init` queries, an optional `menu`, a `layout`.
//! - [`MenuBarSpec`], [`MenuItem`]: the menu bar; an item submits a query or a UI action.
//! - [`LayoutSpec`]: how children are arranged. In `windows`, each child is a closable window,
//!   which takes exactly its content's size when the child's
//!   [`UIElement::fits_window_to_content`] says so.
//! - [`UISpecElement`]: the element that draws the menu and the children, in egui and the
//!   browser.
//!
//! # Where it is used
//!
//! Applications built on the Liquers UI start from a `UISpecElement` root (the `ns-lui`
//! commands create one from a spec); the native and web hosts draw it.
//!
//! # Related concepts
//!
//! `specs/reference/UI_INTERFACE_FSD.md` (the UI model), `ui::element` (the element trait and
//! its hints).
//!
//! # Examples
//!
//! ```
//! use liquers_lib::ui::widgets::ui_spec_element::{LayoutSpec, UISpec};
//!
//! let spec = UISpec::from_yaml("init: []\nlayout: windows").unwrap();
//! assert!(matches!(spec.layout, LayoutSpec::Windows));
//! ```

use liquers_core::error::Error;
use liquers_core::recipes::Recipe;
use serde::{Deserialize, Serialize};

use crate::ui::app_state::AppState;
use crate::ui::element::{UIElement, UpdateMessage, UpdateResponse};
use crate::ui::handle::UIHandle;
use crate::ui::ui_context::UIContext;

// ============================================================================
// YAML Specification Structs
// ============================================================================

/// Top-level UI specification (deserialized from YAML)
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UISpec {
    /// Initialization queries submitted during element's init() call
    #[serde(default)]
    pub init: Vec<InitQuery>,

    /// Menu bar specification (optional)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<MenuBarSpec>,

    /// Layout specification (how to arrange children)
    #[serde(default)]
    pub layout: LayoutSpec,
}

/// Init query - either a query string or a recipe
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(untagged)]
pub enum InitQuery {
    Query(String),
    Recipe(Recipe),
}

/// Menu bar specification
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MenuBarSpec {
    pub items: Vec<TopLevelItem>,
}

/// Top-level menu item (menu or button)
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "lowercase")]
pub enum TopLevelItem {
    Menu {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shortcut: Option<String>,
        items: Vec<MenuItem>,
    },
    Button {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shortcut: Option<String>,
        #[serde(default)]
        action: MenuAction,
    },
}

/// Menu item (button, submenu, or separator)
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "lowercase")]
pub enum MenuItem {
    Button {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shortcut: Option<String>,
        #[serde(default)]
        action: MenuAction,
    },
    Submenu {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shortcut: Option<String>,
        items: Vec<MenuItem>,
    },
    Separator,
}

/// Menu action: use the shared `UiAction` (was a local `MenuAction`).
/// YAML forms are unchanged (`quit`, `{query: "..."}`, null) plus a bare query string.
pub use crate::ui::action::UiAction as MenuAction;

/// Layout specification (how to arrange children)
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum LayoutSpec {
    #[default]
    Horizontal,
    Vertical,
    Grid {
        #[serde(default)]
        rows: usize,
        #[serde(default)]
        columns: usize,
    },
    Tabs {
        #[serde(default)]
        selected: usize,
    },
    Windows,
}

impl UISpec {
    /// Deserialize from YAML text
    pub fn from_yaml(yaml: &str) -> Result<Self, Error> {
        serde_yaml::from_str(yaml)
            .map_err(|e| Error::general_error(format!("YAML parse error: {}", e)))
    }

    /// Deserialize from YAML bytes
    pub fn from_yaml_bytes(bytes: &[u8]) -> Result<Self, Error> {
        serde_yaml::from_slice(bytes)
            .map_err(|e| Error::general_error(format!("YAML parse error: {}", e)))
    }
}

impl MenuBarSpec {
    /// Extract all shortcuts, detect conflicts
    pub fn validate_shortcuts(&self) -> Vec<(String, usize)> {
        use crate::ui::shortcuts::{find_conflicts, KeyboardShortcut};

        let mut shortcut_strings = Vec::new();
        for item in &self.items {
            collect_shortcut_strings_from_top_level(item, &mut shortcut_strings);
        }

        // Parse shortcuts and detect conflicts
        let parsed: Vec<KeyboardShortcut> = shortcut_strings
            .iter()
            .filter_map(|s| KeyboardShortcut::parse(s).ok())
            .collect();

        let conflicts = find_conflicts(&parsed);
        conflicts
            .into_iter()
            .map(|(sc, count)| (sc.to_string(), count))
            .collect()
    }
}

fn collect_shortcut_strings_from_top_level(item: &TopLevelItem, shortcuts: &mut Vec<String>) {
    match item {
        TopLevelItem::Menu {
            shortcut, items, ..
        } => {
            if let Some(s) = shortcut {
                shortcuts.push(s.clone());
            }
            for menu_item in items {
                collect_shortcut_strings_from_menu_item(menu_item, shortcuts);
            }
        }
        TopLevelItem::Button { shortcut, .. } => {
            if let Some(s) = shortcut {
                shortcuts.push(s.clone());
            }
        }
    }
}

fn collect_shortcut_strings_from_menu_item(item: &MenuItem, shortcuts: &mut Vec<String>) {
    match item {
        MenuItem::Button { shortcut, .. } => {
            if let Some(s) = shortcut {
                shortcuts.push(s.clone());
            }
        }
        MenuItem::Submenu {
            shortcut, items, ..
        } => {
            if let Some(s) = shortcut {
                shortcuts.push(s.clone());
            }
            for menu_item in items {
                collect_shortcut_strings_from_menu_item(menu_item, shortcuts);
            }
        }
        MenuItem::Separator => {}
    }
}

// ============================================================================
// Runtime Element
// ============================================================================

/// Shortcut registry (maps keyboard shortcuts to actions)
#[derive(Clone, Debug)]
struct ShortcutRegistry {
    shortcuts: std::collections::HashMap<String, MenuAction>,
}

impl ShortcutRegistry {
    fn from_menu_spec(menu_spec: &MenuBarSpec) -> Self {
        let mut shortcuts = std::collections::HashMap::new();
        for item in &menu_spec.items {
            collect_actions_from_top_level(item, &mut shortcuts);
        }
        Self { shortcuts }
    }
}

fn collect_actions_from_top_level(
    item: &TopLevelItem,
    shortcuts: &mut std::collections::HashMap<String, MenuAction>,
) {
    match item {
        TopLevelItem::Menu { items, .. } => {
            for menu_item in items {
                collect_actions_from_menu_item(menu_item, shortcuts);
            }
        }
        TopLevelItem::Button {
            shortcut, action, ..
        } => {
            if let Some(s) = shortcut {
                if !matches!(action, MenuAction::None) {
                    shortcuts.entry(s.clone()).or_insert_with(|| action.clone());
                }
            }
        }
    }
}

fn collect_actions_from_menu_item(
    item: &MenuItem,
    shortcuts: &mut std::collections::HashMap<String, MenuAction>,
) {
    match item {
        MenuItem::Button {
            shortcut, action, ..
        } => {
            if let Some(s) = shortcut {
                if !matches!(action, MenuAction::None) {
                    shortcuts.entry(s.clone()).or_insert_with(|| action.clone());
                }
            }
        }
        MenuItem::Submenu { items, .. } => {
            for menu_item in items {
                collect_actions_from_menu_item(menu_item, shortcuts);
            }
        }
        MenuItem::Separator => {}
    }
}

/// UISpecElement - Flexible UI widget defined by YAML specification
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UISpecElement {
    handle: Option<UIHandle>,
    title_text: String,
    init_queries: Vec<InitQuery>,
    menu_spec: Option<MenuBarSpec>,
    layout_spec: LayoutSpec,
    #[serde(skip)]
    shortcut_registry: Option<ShortcutRegistry>,
}

impl UISpecElement {
    pub fn from_spec(title: String, spec: UISpec) -> Self {
        Self {
            handle: None,
            title_text: title,
            init_queries: spec.init,
            menu_spec: spec.menu,
            layout_spec: spec.layout,
            shortcut_registry: None,
        }
    }

    // Helper methods for menu rendering
    #[cfg(feature = "egui")]
    fn render_menu_bar(&self, ui: &mut egui::Ui, menu_spec: &MenuBarSpec, ctx: &UIContext) {
        for item in &menu_spec.items {
            match item {
                TopLevelItem::Menu { label, items, .. } => {
                    ui.menu_button(label, |ui| {
                        self.render_menu_items(ui, items, ctx);
                    });
                }
                TopLevelItem::Button { label, action, .. } => {
                    if ui.button(label).clicked() {
                        self.handle_menu_action(action, ctx);
                    }
                }
            }
        }
    }

    #[cfg(feature = "egui")]
    fn render_menu_items(&self, ui: &mut egui::Ui, items: &[MenuItem], ctx: &UIContext) {
        for item in items {
            match item {
                MenuItem::Button { label, action, .. } => {
                    if ui.button(label).clicked() {
                        self.handle_menu_action(action, ctx);
                        ui.close();
                    }
                }
                MenuItem::Submenu { label, items, .. } => {
                    ui.menu_button(label, |ui| {
                        self.render_menu_items(ui, items, ctx);
                    });
                }
                MenuItem::Separator => {
                    ui.separator();
                }
            }
        }
    }

    #[cfg(feature = "egui")]
    fn handle_menu_action(&self, action: &MenuAction, ctx: &UIContext) {
        crate::ui::action::dispatch_action(action, ctx, self.handle);
    }

    #[cfg(feature = "egui")]
    fn check_shortcut(&self, ui: &egui::Ui, shortcut_str: &str) -> bool {
        use crate::ui::shortcuts::KeyboardShortcut;

        match KeyboardShortcut::parse(shortcut_str) {
            Ok(shortcut) => {
                let egui_shortcut = shortcut.to_egui();
                ui.input_mut(|i| i.consume_shortcut(&egui_shortcut))
            }
            Err(_) => false, // Invalid shortcut string
        }
    }
}

// ============================================================================
// UIElement Trait Implementation
// ============================================================================

#[typetag::serde]
impl UIElement for UISpecElement {
    fn type_name(&self) -> &'static str {
        "UISpecElement"
    }

    fn handle(&self) -> Option<UIHandle> {
        self.handle
    }

    fn set_handle(&mut self, handle: UIHandle) {
        self.handle = Some(handle);
    }

    fn title(&self) -> String {
        self.title_text.clone()
    }

    fn set_title(&mut self, title: String) {
        self.title_text = title;
    }

    fn clone_boxed(&self) -> Box<dyn UIElement> {
        Box::new(self.clone())
    }

    fn init(&mut self, handle: UIHandle, ctx: &UIContext) -> Result<(), Error> {
        self.set_handle(handle);

        // Build shortcut registry
        if let Some(menu_spec) = &self.menu_spec {
            self.shortcut_registry = Some(ShortcutRegistry::from_menu_spec(menu_spec));
        }

        // Submit init queries
        for init_query in &self.init_queries {
            match init_query {
                InitQuery::Query(query_str) => {
                    ctx.submit_query(handle, query_str.clone());
                }
                InitQuery::Recipe(_) => {
                    // Future: submit recipe
                }
            }
        }

        Ok(())
    }

    fn update(&mut self, _message: &UpdateMessage, _ctx: &UIContext) -> UpdateResponse {
        UpdateResponse::Unchanged
    }

    #[cfg(feature = "egui")]
    fn show_in_egui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &UIContext,
        app_state: &mut dyn AppState,
    ) -> egui::Response {
        //let mut response = ui.allocate_response(ui.available_size(), egui::Sense::hover());

        // 1. Check keyboard shortcuts
        if let Some(registry) = &self.shortcut_registry {
            for (shortcut_str, action) in &registry.shortcuts {
                if self.check_shortcut(ui, shortcut_str) {
                    self.handle_menu_action(action, ctx);
                }
            }
        }

        // 2. Render menu bar
        if let Some(menu_spec) = &self.menu_spec {
            egui::MenuBar::new().ui(ui, |ui| {
                self.render_menu_bar(ui, menu_spec, ctx);
            });
        }

        // 3. Get children
        let child_handles = if let Some(handle) = self.handle {
            app_state.children(handle).unwrap_or_else(|_| Vec::new())
        } else {
            Vec::new()
        };

        // 4. Render layout
        match &self.layout_spec {
            LayoutSpec::Horizontal => {
                eprintln!(
                    "Rendering horizontal layout with {} children",
                    child_handles.len()
                );
                return ui
                    .horizontal(|ui| {
                        for child_handle in child_handles {
                            if let Ok(mut child) = app_state.take_element(child_handle) {
                                eprintln!("Rendering child with handle {:?}", child_handle);
                                child.show_in_egui(ui, ctx, app_state);
                                let _ = app_state.put_element(child_handle, child);
                            }
                        }
                    })
                    .response;
            }
            LayoutSpec::Vertical => {
                return ui
                    .vertical(|ui| {
                        for child_handle in child_handles {
                            if let Ok(mut child) = app_state.take_element(child_handle) {
                                child.show_in_egui(ui, ctx, app_state);
                                let _ = app_state.put_element(child_handle, child);
                            }
                        }
                    })
                    .response;
            }
            LayoutSpec::Grid { rows, columns } => {
                let num_children = child_handles.len();
                let (_actual_rows, actual_columns) = match (rows, columns) {
                    (0, 0) => {
                        let r = (num_children as f64).sqrt().floor() as usize;
                        let r = r.max(1);
                        let c = (num_children + r - 1) / r;
                        (r, c)
                    }
                    (0, c) if *c > 0 => {
                        let r = (num_children + c - 1) / c;
                        (r, *c)
                    }
                    (r, 0) if *r > 0 => {
                        let c = (num_children + r - 1) / r;
                        (*r, c)
                    }
                    (r, c) => (*r, *c),
                };

                return egui::Grid::new(format!("grid_{:?}", self.handle))
                    .num_columns(actual_columns)
                    .show(ui, |ui| {
                        for (i, child_handle) in child_handles.iter().enumerate() {
                            if let Ok(mut child) = app_state.take_element(*child_handle) {
                                child.show_in_egui(ui, ctx, app_state);
                                let _ = app_state.put_element(*child_handle, child);
                            }
                            if (i + 1) % actual_columns == 0 {
                                ui.end_row();
                            }
                        }
                    })
                    .response;
            }
            LayoutSpec::Tabs { selected } => {
                return ui
                    .horizontal(|ui| {
                        if let Some(child_handle) = child_handles.get(*selected) {
                            if let Ok(mut child) = app_state.take_element(*child_handle) {
                                ui.horizontal(|ui| {
                                    for (i, handle) in child_handles.iter().enumerate() {
                                        if let Ok(Some(element)) = app_state.get_element(*handle) {
                                            let _ = ui
                                                .selectable_label(i == *selected, element.title());
                                        }
                                    }
                                });
                                ui.separator();
                                child.show_in_egui(ui, ctx, app_state);
                                let _ = app_state.put_element(*child_handle, child);
                            }
                        }
                    })
                    .response;
            }
            LayoutSpec::Windows => {
                return ui
                    .horizontal(|ui| {
                        let mut to_remove = Vec::new();
                        for child_handle in child_handles {
                            if let Ok(mut child) = app_state.take_element(child_handle) {
                                let window_title = child.title();
                                let mut open = true;
                                let mut window = egui::Window::new(window_title)
                                    .id(egui::Id::new(format!("window_{:?}", child_handle)))
                                    .open(&mut open);
                                if child.fits_window_to_content() {
                                    window = window.auto_sized();
                                }
                                window.show(ui.ctx(), |ui| {
                                    child.show_in_egui(ui, ctx, app_state);
                                });
                                if open {
                                    let _ = app_state.put_element(child_handle, child);
                                } else {
                                    to_remove.push(child_handle);
                                }
                            }
                        }
                        for handle in to_remove {
                            let _ = app_state.remove(handle);
                        }
                    })
                    .response;
            }
        }
    }

    #[cfg(feature = "webui")]
    fn render_web(&self, app_state: &dyn AppState) -> String {
        use crate::ui::web::{element_dom_id, render_element_web};

        let dom_id = element_dom_id(self.handle());

        let mut menu_html = String::new();
        if let Some(menu_spec) = &self.menu_spec {
            menu_html.push_str("<div class=\"lq-menubar\">");
            for item in &menu_spec.items {
                menu_html.push_str(&render_top_level_item_web(item));
            }
            menu_html.push_str("</div>");
        }

        let layout_class = match &self.layout_spec {
            LayoutSpec::Horizontal => "lq-layout-horizontal",
            LayoutSpec::Vertical => "lq-layout-vertical",
            LayoutSpec::Grid { .. } => "lq-layout-grid",
            LayoutSpec::Tabs { .. } => "lq-layout-tabs",
            LayoutSpec::Windows => "lq-layout-windows",
        };

        let child_handles = self
            .handle()
            .and_then(|h| app_state.children(h).ok())
            .unwrap_or_default();
        let mut children_html = String::new();
        for ch in child_handles {
            children_html.push_str(&render_element_web(ch, app_state));
        }

        // `data-lq-children` marks the node children are rendered into, and asserts that this
        // element's own markup does not depend on which children exist — so a backend may insert
        // or remove one child node instead of re-rendering the whole subtree. The value carries
        // the owning handle so the lookup cannot match a descendant's container. A widget whose
        // markup *does* depend on its child set (a tab bar, a grid with row breaks, a counter)
        // must not emit this attribute; the backend then falls back to re-rendering the parent.
        let children_marker = match self.handle() {
            Some(h) => format!(" data-lq-children=\"{}\"", h.0),
            None => String::new(),
        };

        format!(
            "<div id=\"{}\" class=\"lq-element lq-UISpecElement\">{}<div class=\"lq-layout {}\"{}>{}</div></div>",
            dom_id, menu_html, layout_class, children_marker, children_html
        )
    }
}

// ============================================================================
// Web rendering helpers (menu bar → HTML with data-lq-action)
// ============================================================================

#[cfg(feature = "webui")]
fn render_top_level_item_web(item: &TopLevelItem) -> String {
    use crate::ui::web::html::{action_attr, escape_html, shortcut_attr};
    match item {
        TopLevelItem::Menu { label, items, .. } => {
            let mut sub = String::new();
            for mi in items {
                sub.push_str(&render_menu_item_web(mi));
            }
            format!(
                "<div class=\"lq-menu\"><span class=\"lq-menu-label\">{}</span><div class=\"lq-submenu\">{}</div></div>",
                escape_html(label),
                sub
            )
        }
        TopLevelItem::Button {
            label,
            action,
            shortcut,
            ..
        } => format!(
            "<button class=\"lq-menu-button\"{}{}>{}</button>",
            action_attr(action),
            shortcut.as_deref().map(shortcut_attr).unwrap_or_default(),
            escape_html(label)
        ),
    }
}

#[cfg(feature = "webui")]
fn render_menu_item_web(item: &MenuItem) -> String {
    use crate::ui::web::html::{action_attr, escape_html, shortcut_attr};
    match item {
        MenuItem::Button {
            label,
            action,
            shortcut,
            ..
        } => format!(
            "<button class=\"lq-menu-button\"{}{}>{}</button>",
            action_attr(action),
            shortcut.as_deref().map(shortcut_attr).unwrap_or_default(),
            escape_html(label)
        ),
        MenuItem::Submenu { label, items, .. } => {
            let mut sub = String::new();
            for mi in items {
                sub.push_str(&render_menu_item_web(mi));
            }
            format!(
                "<div class=\"lq-submenu-item\"><span>{}</span><div class=\"lq-submenu\">{}</div></div>",
                escape_html(label),
                sub
            )
        }
        MenuItem::Separator => "<hr class=\"lq-separator\"/>".to_string(),
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// A child of a fixed 100 × 40 size whose window may fit its content
    /// (UI-WINDOWS-LAYOUT-CANNOT-FIT-A-WINDOW-TO-ITS-CONTENT).
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct FixedBox {
        handle: Option<UIHandle>,
        fits: bool,
    }

    #[typetag::serde]
    impl UIElement for FixedBox {
        fn type_name(&self) -> &'static str {
            "FixedBox"
        }
        fn handle(&self) -> Option<UIHandle> {
            self.handle
        }
        fn set_handle(&mut self, handle: UIHandle) {
            self.handle = Some(handle);
        }
        fn title(&self) -> String {
            "Box".to_string()
        }
        fn set_title(&mut self, _title: String) {}
        fn clone_boxed(&self) -> Box<dyn UIElement> {
            Box::new(self.clone())
        }
        fn fits_window_to_content(&self) -> bool {
            self.fits
        }
        #[cfg(feature = "egui")]
        fn show_in_egui(
            &mut self,
            ui: &mut egui::Ui,
            _ctx: &UIContext,
            _app_state: &mut dyn AppState,
        ) -> egui::Response {
            ui.allocate_exact_size(egui::vec2(100.0, 40.0), egui::Sense::hover())
                .1
        }
    }

    /// The rectangle of the window a `windows` layout draws for a `FixedBox` child, after a few
    /// frames.
    #[cfg(feature = "egui")]
    fn window_rect(fits: bool) -> Result<egui::Rect, Error> {
        use crate::ui::app_state::DirectAppState;
        use crate::ui::element::ElementSource;
        use crate::ui::message::app_message_channel;
        use std::sync::Arc;
        let (tx, _rx) = app_message_channel();
        let shared: Arc<tokio::sync::Mutex<dyn AppState>> =
            Arc::new(tokio::sync::Mutex::new(DirectAppState::new()));
        let ctx = UIContext::new(shared, tx);
        let mut state = DirectAppState::new();
        let root = state.add_node(None, 0, ElementSource::None)?;
        let child = state.add_node(Some(root), 0, ElementSource::None)?;
        state.set_element(
            child,
            Box::new(FixedBox {
                handle: Some(child),
                fits,
            }),
        )?;
        let spec = UISpec {
            init: vec![],
            menu: None,
            layout: LayoutSpec::Windows,
        };
        let mut element = UISpecElement::from_spec("Root".to_string(), spec);
        element.set_handle(root);
        let egui_ctx = egui::Context::default();
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 800.0),
                )),
                ..Default::default()
            };
            let mut output = egui_ctx.run_ui(input, |ui| {
                element.show_in_egui(ui, &ctx, &mut state);
            });
            output.textures_delta.clear();
        }
        let id = egui::Id::new(format!("window_{:?}", child));
        egui_ctx
            .memory(|m| m.area_rect(id))
            .ok_or_else(|| Error::general_error("no window was drawn".to_string()))
    }

    #[cfg(feature = "egui")]
    #[test]
    fn a_fitting_child_window_takes_its_content_size() -> Result<(), Error> {
        let fitted = window_rect(true)?;
        let default = window_rect(false)?;
        // The content is 100 px wide; a window adds only its margins and title bar.
        assert!(fitted.width() < 140.0, "fitted window {fitted:?}");
        assert!(fitted.height() < 100.0, "fitted window {fitted:?}");
        // A resizable window starts at egui's default size, wider than the content.
        assert!(default.width() > 300.0, "default window {default:?}");
        Ok(())
    }

    #[test]
    fn test_yaml_parse_simple() {
        let yaml = r#"
            init: []
            layout: horizontal
        "#;
        let spec = UISpec::from_yaml(yaml).unwrap();
        assert_eq!(spec.init.len(), 0);
        assert!(matches!(spec.layout, LayoutSpec::Horizontal));
    }

    #[test]
    fn test_yaml_parse_with_defaults() {
        let yaml = r#"init: []"#;
        let spec = UISpec::from_yaml(yaml).unwrap();
        assert_eq!(spec.init.len(), 0);
        assert!(matches!(spec.layout, LayoutSpec::Horizontal));
        assert!(spec.menu.is_none());
    }

    #[test]
    fn test_yaml_parse_invalid() {
        let yaml = "invalid: { yaml: [syntax";
        assert!(UISpec::from_yaml(yaml).is_err());
    }

    #[test]
    fn test_shortcut_validation() {
        let menu = MenuBarSpec {
            items: vec![
                TopLevelItem::Button {
                    label: "Save".to_string(),
                    icon: None,
                    shortcut: Some("Ctrl+S".to_string()),
                    action: MenuAction::Quit,
                },
                TopLevelItem::Button {
                    label: "Submit".to_string(),
                    icon: None,
                    shortcut: Some("Ctrl+S".to_string()),
                    action: MenuAction::Quit,
                },
            ],
        };
        let conflicts = menu.validate_shortcuts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].0, "Ctrl+S");
        assert_eq!(conflicts[0].1, 2);
    }

    #[test]
    fn test_element_from_spec() {
        let spec = UISpec {
            init: vec![InitQuery::Query("-R/test/-/add".to_string())],
            menu: None,
            layout: LayoutSpec::Horizontal,
        };
        let element = UISpecElement::from_spec("Test".to_string(), spec);
        assert_eq!(element.title(), "Test");
        assert_eq!(element.init_queries.len(), 1);
    }

    #[test]
    fn test_grid_auto_layout() {
        let num = 9;
        let r = (num as f64).sqrt().floor() as usize;
        assert_eq!(r, 3);
        let c = (num + r - 1) / r;
        assert_eq!(c, 3);
    }
}
