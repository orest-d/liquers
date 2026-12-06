//! The egui backend: showing Liquers values and UI elements in egui, and the native window.
//!
//! Values render through [`UIValueExtension`]; UI elements through `crate::ui::render_element`.
//! [`app::run_window`] opens a desktop window over a `crate::ui::NativeDriver` and returns when it
//! closes, so a program need not write its own frame loop.
//!
//! # Main components
//!
//! - [`app`] (not on wasm): [`app::run_window`], [`app::WindowOptions`], [`app::WindowCloser`] and
//!   [`app::FrameControl`], the reusable native window.
//! - [`UIValueExtension`]: how a `Value` shows itself in an `egui::Ui`.
//! - [`UiCommand`]: a value that is an egui drawing closure.
//! - [`theme`]: the theme in egui: visuals, Phosphor glyphs, icon drawing, density.
//! - [`widgets`]: asset, metadata, recipe and error panels; `dataframe` (feature `polars`):
//!   DataFrame tables; [`commands`]: the egui commands.
//!
//! # Where it is used
//!
//! - `liquers-lib/examples/` (`ui_query_console_app.rs`, `ui_spec_demo.rs`, the other egui
//!   examples) and `liquers-py`'s `lq.UI.run()` (feature `gui`).
//!
//! # Related concepts
//!
//! - `crate::ui`: the backend-independent UI model this module shows.
//! - `specs/reference/UI_INTERFACE_FSD.md`: the model's contract.
//!
//! # Examples
//!
//! ```
//! use liquers_lib::egui::app::{WindowCloser, WindowOptions};
//!
//! let options = WindowOptions::new("Report");
//! assert_eq!(options.title, "Report");
//! WindowCloser::default().close(); // no window open: nothing happens
//! ```
//!
//! A window needs the main thread and a display; `crate::egui::app` shows a complete program, and
//! `liquers-lib/tests/egui_window.rs` runs windows under a virtual display.

use std::sync::Arc;

use egui::RichText;
use liquers_core::error::Error;

use crate::{
    egui::widgets::{
        display_asset_info, display_asset_info_table, display_command_metadata, display_error,
        display_metadata, display_recipe, display_styled_query,
    },
    value::{simple::SimpleValue, ExtValue, Value},
};

#[cfg(not(target_arch = "wasm32"))]
pub mod app;
pub mod commands;
#[cfg(feature = "polars")]
pub mod dataframe;
pub mod editor;
pub mod recipes;
pub mod split;
pub mod theme;
pub mod widgets;

type UiClosure = Box<dyn FnMut(&mut egui::Ui) -> Result<(), Error> + Send>;
#[derive(Clone)]
pub struct UiCommand {
    value: Arc<std::sync::Mutex<UiClosure>>,
}

impl UiCommand {
    pub fn new<F>(f: F) -> Self
    where
        F: FnMut(&mut egui::Ui) -> Result<(), Error> + Send + 'static,
    {
        UiCommand {
            value: Arc::new(std::sync::Mutex::new(Box::new(f))),
        }
    }

    pub fn execute(&self, ui: &mut egui::Ui) {
        let mut closure = self.value.lock().unwrap();
        let res = (closure)(ui);
        if let Err(e) = res {
            let _ = display_error(ui, &e);
        }
    }
}

impl std::fmt::Debug for UiCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UiCommand")
    }
}

pub trait UIValueExtension {
    fn show(&self, ui: &mut egui::Ui);
    fn from_ui<F>(f: F) -> Self
    where
        F: FnMut(&mut egui::Ui) -> Result<(), Error> + Send + 'static;

    fn from_widget(widget: Arc<std::sync::Mutex<dyn crate::egui::widgets::WidgetValue>>) -> Self;
}

impl UIValueExtension for Value {
    fn from_ui<F>(f: F) -> Self
    where
        F: FnMut(&mut egui::Ui) -> Result<(), Error> + Send + 'static,
    {
        Self::new_extended(ExtValue::UiCommand {
            value: crate::egui::UiCommand::new(f),
        })
    }
    fn from_widget(widget: Arc<std::sync::Mutex<dyn crate::egui::widgets::WidgetValue>>) -> Self {
        Self::new_extended(ExtValue::Widget { value: widget })
    }
    fn show(&self, ui: &mut egui::Ui) {
        match self {
            Self::Extended(ExtValue::UiCommand { value }) => {
                value.execute(ui);
            }
            Self::Extended(ExtValue::Widget { value }) => {
                let mut widget = value.lock().expect("Failed to lock widget mutex");
                widget.show(ui);
            }
            Self::Extended(ExtValue::Image { value }) => {
                crate::egui::widgets::display_image(ui, value);
            }
            #[cfg(feature = "polars")]
            Self::Extended(ExtValue::PolarsDataFrame { value }) => {
                let mut sort_state: Option<(usize, bool)> = None;
                crate::egui::dataframe::display_polars_dataframe(ui, &value, &mut sort_state);
            }
            Self::Extended(ExtValue::UIElement { value }) => {
                ui.label(format!("UIElement: {}", value.type_name()));
            }
            Self::Extended(ExtValue::Accessor { value }) => {
                ui.label(format!("Accessor: {}", value.address().encode()));
            }
            // A value owned by an integrated language runtime. egui cannot render it natively,
            // so show its origin and type — enough to identify it while debugging.
            Self::Extended(ExtValue::Foreign { value }) => {
                ui.label(
                    RichText::new(format!("{} value: {}", value.origin(), value.type_name()))
                        .italics(),
                );
            }
            #[cfg(feature = "records")]
            Self::Extended(ExtValue::RecordView { value }) => {
                crate::egui::widgets::display_record_view(ui, value);
            }
            #[cfg(feature = "records")]
            Self::Extended(ExtValue::RecordSource { value }) => {
                crate::egui::widgets::display_record_source(ui, value);
            }
            Self::Base(SimpleValue::None {}) => {
                ui.label(RichText::new("None").italics());
            }
            Self::Base(SimpleValue::Bool { value }) => {
                ui.label(RichText::new(format!("Bool: {}", value)).italics());
            }
            Self::Base(SimpleValue::I32 { value }) => {
                ui.label(RichText::new(format!("I32: {}", value)).italics());
            }
            Self::Base(SimpleValue::I64 { value }) => {
                ui.label(RichText::new(format!("I64: {}", value)).italics());
            }
            Self::Base(SimpleValue::F64 { value }) => {
                ui.label(RichText::new(format!("F64: {}", value)).italics());
            }
            Self::Base(SimpleValue::Text { value }) => {
                ui.label(value);
            }
            Self::Base(SimpleValue::Array { .. }) => {
                ui.label(RichText::new("Array").italics());
            }
            Self::Base(SimpleValue::Object { .. }) => {
                ui.label(RichText::new("Object").italics());
            }
            Self::Base(SimpleValue::Bytes { value }) => {
                ui.label(RichText::new(format!("Bytes: {} bytes", value.len())).italics());
            }
            Self::Base(SimpleValue::Metadata { value }) => {
                display_metadata(ui, value);
            }
            Self::Base(SimpleValue::AssetInfo { value }) => {
                if value.is_empty() {
                    ui.label(RichText::new("Asset Info: <empty>").italics());
                } else {
                    if value.len() == 1 {
                        display_asset_info(ui, &value[0]);
                    } else {
                        display_asset_info_table(ui, &value);
                    }
                }
            }
            Self::Base(SimpleValue::Recipe { value }) => {
                display_recipe(ui, value);
            }
            Self::Base(SimpleValue::CommandMetadata { value }) => {
                display_command_metadata(ui, value);
            }
            Self::Base(SimpleValue::Query { value }) => {
                ui.label("Query:");
                display_styled_query(ui, value.as_ref().clone());
            }
            Self::Base(SimpleValue::Key { value }) => {
                ui.label("Key:");
                display_styled_query(ui, value.clone());
            }
            // A pipeline with a query form shows as that query; otherwise as its YAML.
            Self::Base(SimpleValue::Pipeline { value }) => {
                ui.label("Pipeline:");
                match value.to_query_text() {
                    Ok(text) => {
                        ui.label(RichText::new(text).monospace());
                    }
                    Err(_) => {
                        let yaml = serde_yaml::to_string(value)
                            .unwrap_or_else(|e| format!("<not displayable: {e}>"));
                        ui.label(RichText::new(yaml).monospace());
                    }
                }
            }
        }
    }
}
