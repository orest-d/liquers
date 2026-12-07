//! egui helpers that display Liquers values: queries, recipes, errors, status, metadata and assets.
//!
//! # Main components
//!
//! - Queries: [`edit_query`] and [`display_styled_query`] (and variants) draw a highlighted
//!   query; [`styled_query_to_layout_job`] and [`query_to_layout_job_themed`] take the syntax
//!   colours from a [`ThemeState`], and [`query_to_layout_job`] from the built-in theme.
//! - Panels: [`display_recipe`], [`display_error`], [`display_status`], [`display_progress`],
//!   [`display_metadata`], [`display_command_metadata`], [`display_asset_info`] and
//!   [`display_asset_info_table`].
//! - Stateful widgets: [`TextEditor`] and [`AssetStatus`].
//!
//! # Where it is used
//!
//! - The egui renderers of the UI elements (`crate::ui::widgets`, `crate::egui::editor`).
//!
//! # Related concepts
//!
//! - `crate::ui::web::widgets`: the HTML versions; `crate::egui::theme::theme_of`: the theme of a
//!   context.
//!
//! # Examples
//!
//! ```
//! use liquers_lib::egui::widgets::query_to_layout_job;
//!
//! let job = query_to_layout_job("-R/data.csv/-/head-20");
//! assert_eq!(job.text, "-R/data.csv/-/head-20");
//! assert!(job.sections.len() > 1);
//! ```

use image::DynamicImage;
use liquers_core::recipes::Recipe;
/// Display a complete Recipe structure in egui, showing all fields in a user-friendly way
pub fn display_recipe(ui: &mut egui::Ui, recipe: &Recipe) -> egui::Response {
    use egui::Color32;
    ui.vertical(|ui| {
        // Header with icon and title
        ui.horizontal(|ui| {
            let icon = recipe.unicode_icon();
            if !icon.is_empty() {
                ui.label(egui::RichText::new(icon).size(20.0));
            }
            ui.heading(&recipe.title);
            if recipe.volatile {
                ui.colored_label(Color32::YELLOW, "volatile");
            }
        });
        if !recipe.description.is_empty() {
            ui.label(egui::RichText::new(&recipe.description).italics());
        }
        ui.separator();
        // Query
        ui.horizontal(|ui| {
            ui.colored_label(Color32::LIGHT_GRAY, "Query:");
            if let Ok(query) = recipe.get_query() {
                crate::egui::widgets::display_styled_query(ui, query);
            } else {
                ui.colored_label(Color32::RED, "Invalid query");
            }
        });
        // CWD
        if let Some(cwd) = &recipe.cwd {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "CWD:");
                ui.label(cwd);
            });
        }
        // Arguments
        if !recipe.arguments.is_empty() {
            ui.separator();
            ui.strong("Arguments:");
            for (k, v) in &recipe.arguments {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::LIGHT_BLUE, k);
                    ui.label(format!("{}", v));
                });
            }
        }
        // Links
        if !recipe.links.is_empty() {
            ui.separator();
            ui.strong("Links:");
            for (k, v) in &recipe.links {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::LIGHT_GREEN, k);
                    ui.label(v);
                });
            }
        }
        // Data format
        if let Ok(Some(fmt)) = recipe.data_format() {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "Data format:");
                ui.label(fmt);
            });
        }
    })
    .response
}
use std::{fmt::Display, sync::Arc};

use crate::egui::theme::{color as theme_color, theme_of};
use crate::ui::theme::{SyntaxRole, ThemeState};
use egui::{text::LayoutJob, Align, Color32, FontSelection, RichText, Style, TextEdit, Widget};
use liquers_core::{
    assets::{AssetManager, AssetRef},
    command_metadata::{ArgumentType, CommandMetadata},
    context::{EnvRef, Environment},
    error::Error,
    metadata::{AssetInfo, LogEntryKind, MetadataRecord, ProgressEntry, Status},
    parse::parse_query,
    query::{Key, Position, QueryRenderer, StyledQuery, StyledQueryToken, TryToQuery},
};
use tokio::sync::oneshot;

pub trait WidgetValue: std::fmt::Debug + Send {
    fn show(&mut self, ui: &mut egui::Ui) -> egui::Response;
}

impl Widget for &mut dyn WidgetValue {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        self.show(ui)
    }
}

pub struct TextEditor<E: Environment> {
    pub key: Key,
    pub text_receiver: oneshot::Receiver<Result<String, Error>>,
    pub text: Option<Result<String, Error>>,
    phantom: std::marker::PhantomData<E>,
}

impl<E: Environment> TextEditor<E> {
    pub fn new(key: Key, envref: EnvRef<E>) -> Self {
        let (text_tx, text_receiver) = oneshot::channel();

        let key_clone = key.clone();

        eprintln!("SPAWNING LOADING for key: {}", key_clone.encode());
        tokio::spawn(async move {
            eprintln!("TASK STARTED for key: {}", key_clone.encode());
            let result = async {
                eprintln!("SUBTASK STARTED for key: {}", key_clone.encode());
                let asset_manager = envref.get_asset_manager();
                asset_manager
                    .get(&key_clone)
                    .await?
                    .get()
                    .await?
                    .try_into_string()
            }
            .await;

            // TODO: Use asset manager above when implemented correctly
            /*
            let result = async {
                let store = envref.get_async_store();
                let (bin, _) = store.get(&key_clone).await?;
                Ok(String::from_utf8_lossy(&bin).to_string())
            }.await;
            */
            let _ = text_tx.send(result);
            eprintln!("TASK ENDED for key: {}", key_clone.encode());
        });

        Self {
            key,
            text: None,
            text_receiver,
            phantom: std::marker::PhantomData,
        }
    }
}

impl<E: Environment> std::fmt::Debug for TextEditor<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextEditor")
            .field("key", &self.key.encode())
            .finish()
    }
}

impl<E: Environment> WidgetValue for TextEditor<E> {
    fn show(&mut self, ui: &mut egui::Ui) -> egui::Response {
        let text_was_loaded = self.text.is_some();

        if !text_was_loaded {
            match self.text_receiver.try_recv() {
                Ok(result) => {
                    self.text = Some(result);
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.text = Some(Err(Error::general_error(
                        "Failed to receive text from channel".to_string(),
                    )));
                }
            }
        }

        match &mut self.text {
            Some(Ok(text)) => {
                // Add header outside of scroll area
                ui.label(format!("Text Editor - Key: {}", self.key.encode()));
                ui.separator();

                let remaining_height = ui.available_height();

                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_sized(
                            [ui.available_width(), remaining_height],
                            egui::TextEdit::multiline(text),
                        )
                    })
                    .inner
            }
            Some(Err(e)) => {
                display_error(ui, e);
                ui.allocate_response(ui.available_size(), egui::Sense::hover())
            }
            None => {
                ui.vertical_centered(|ui| {
                    ui.add_space(50.0);
                    ui.spinner();
                    ui.label("Loading text...");
                    ui.label(format!("Key: {}", self.key.encode()));
                });
                ui.allocate_response(ui.available_size(), egui::Sense::hover())
            }
        }
    }
}

pub struct AssetStatus<E: Environment> {
    pub asset_ref: AssetRef<E>,
    pub asset_info: Arc<std::sync::RwLock<Option<AssetInfo>>>,
    pub error_message: Arc<std::sync::RwLock<Option<String>>>,
    phantom: std::marker::PhantomData<E>,
}

impl<E: Environment> AssetStatus<E> {
    pub fn new(asset_ref: AssetRef<E>) -> Self {
        let asset_info = Arc::new(std::sync::RwLock::new(None));
        let error_message = Arc::new(std::sync::RwLock::new(None));

        // Clone references for the spawned task
        let asset_ref_clone = asset_ref.clone();
        let asset_info_clone = asset_info.clone();
        let error_message_clone = error_message.clone();

        // Spawn task to listen to asset notifications
        tokio::spawn(async move {
            eprintln!(
                "Starting AssetStatus notification listener for asset {}",
                asset_ref_clone.id()
            );

            let mut rx = asset_ref_clone.subscribe_to_notifications().await;

            loop {
                match rx.changed().await {
                    Ok(_) => {
                        let notification = rx.borrow().clone();
                        eprintln!("AssetStatus received notification: {:?}", notification);

                        // Get updated asset info
                        match asset_ref_clone.get_asset_info().await {
                            Ok(info) => {
                                let mut asset_info_lock = asset_info_clone.write().unwrap();
                                *asset_info_lock = Some(info.clone());

                                // Clear error message on successful info update
                                let mut error_lock = error_message_clone.write().unwrap();
                                *error_lock = None;

                                eprintln!("AssetStatus updated info: status={:?}", info.status);

                                // Check if asset is finished
                                if info.status.is_finished() {
                                    eprintln!(
                                        "AssetStatus: Asset {} finished with status {:?}",
                                        asset_ref_clone.id(),
                                        info.status
                                    );
                                    break;
                                }
                            }
                            Err(e) => {
                                eprintln!("AssetStatus failed to get asset info: {}", e);
                                let mut error_lock = error_message_clone.write().unwrap();
                                *error_lock = Some(format!("Failed to get asset info: {}", e));
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("AssetStatus notification channel error: {}", e);
                        let mut error_lock = error_message_clone.write().unwrap();
                        *error_lock = Some(format!("Notification channel error: {}", e));
                        break;
                    }
                }
            }

            eprintln!(
                "AssetStatus notification listener finished for asset {}",
                asset_ref_clone.id()
            );
        });

        Self {
            asset_ref,
            asset_info,
            error_message,
            phantom: std::marker::PhantomData,
        }
    }
}

impl<E: Environment> std::fmt::Debug for AssetStatus<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetStatus")
            .field("asset_id", &self.asset_ref.id())
            .finish()
    }
}

impl<E: Environment> WidgetValue for AssetStatus<E> {
    fn show(&mut self, ui: &mut egui::Ui) -> egui::Response {
        ui.vertical(|ui| {
            ui.heading(format!("Asset Status - ID: {}", self.asset_ref.id()));
            ui.separator();

            // Check for error messages first
            if let Ok(error_lock) = self.error_message.read() {
                if let Some(error) = error_lock.as_ref() {
                    ui.colored_label(egui::Color32::RED, format!("❌ Error: {}", error));
                    return ui.allocate_response(ui.available_size(), egui::Sense::hover());
                }
            }

            // Display asset info
            if let Ok(info_lock) = self.asset_info.read() {
                if let Some(info) = info_lock.as_ref() {
                    display_asset_info(ui, info);
                } else {
                    ui.spinner();
                    ui.label("🔄 Obtaining asset info...");
                }
            } else {
                ui.colored_label(egui::Color32::RED, "❌ Failed to read asset info");
            }

            ui.allocate_response(ui.available_size(), egui::Sense::hover())
        })
        .response
    }
}

/// Single-line text edit field with syntax highlighting for queries
pub fn edit_query(ui: &mut egui::Ui, query_text: &mut String) -> egui::Response {
    let qt = query_text.clone();
    let mut layouter = |ui: &egui::Ui, _buf: &dyn egui::TextBuffer, _wrap_width: f32| {
        let layout_job = query_to_layout_job_themed(&qt, None, &theme_of(ui.ctx()));
        ui.fonts_mut(|f| f.layout_job(layout_job))
    };
    ui.horizontal(|ui| {
        //ui.colored_label(egui::Color32::GREEN, "OK");
        ui.add_sized(
            [
                ui.available_width(),
                ui.text_style_height(&egui::TextStyle::Body),
            ],
            TextEdit::singleline(query_text)
                .layouter(&mut layouter)
                .hint_text("Enter query here..."),
        );
    })
    .response
}

/// The layout job of a styled query, coloured by the syntax roles of `theme` in its mode
/// (AC-15); the highlighted token is also underlined.
pub fn styled_query_to_layout_job(styled_query: &StyledQuery, theme: &ThemeState) -> LayoutJob {
    let style = Style::default();
    let mut layout_job = LayoutJob::default();
    for token in styled_query.tokens.iter() {
        let role = SyntaxRole::from(token);
        let text = match token {
            StyledQueryToken::StringParameter(t)
            | StyledQueryToken::Entity(t)
            | StyledQueryToken::Separator(t)
            | StyledQueryToken::ResourceName(t)
            | StyledQueryToken::ActionName(t)
            | StyledQueryToken::Header(t)
            | StyledQueryToken::Highlight(t) => t,
        };
        let mut rich = RichText::new(text)
            .color(theme_color(theme.theme.syntax(theme.mode, role)))
            .monospace();
        if matches!(token, StyledQueryToken::Highlight(_)) {
            rich = rich.underline();
        }
        rich.append_to(
            &mut layout_job,
            &style,
            FontSelection::default(),
            Align::LEFT,
        );
    }
    layout_job
}

/// The layout job of a query in the built-in dark theme; see [`query_to_layout_job_themed`].
pub fn query_to_layout_job<Q: TryToQuery + Display + Clone>(q: Q) -> LayoutJob {
    query_to_layout_job_themed(q, None, &ThemeState::default())
}

/// Convert a query to an egui layout job, highlighting the token at `position` when known.
///
/// Passing `None` preserves the ordinary syntax-only rendering used by query editors that do not
/// have an associated error location.
pub fn query_to_layout_job_with_position<Q: TryToQuery + Display + Clone>(
    q: Q,
    position: Option<&Position>,
) -> LayoutJob {
    query_to_layout_job_themed(q, position, &ThemeState::default())
}

/// A query as a layout job coloured by `theme` (AC-15), highlighting the token at `position`; a
/// text that does not parse is shown plain.
pub fn query_to_layout_job_themed<Q: TryToQuery + Display + Clone>(
    q: Q,
    position: Option<&Position>,
    theme: &ThemeState,
) -> LayoutJob {
    let rquery = q.clone().try_to_query();
    if let Ok(query) = rquery {
        let styled_query = match position {
            Some(position) => StyledQuery::from_query(&query, position),
            None => StyledQuery::from(query),
        };
        styled_query_to_layout_job(&styled_query, theme)
    } else {
        let mut layout_job = LayoutJob::default();
        RichText::new(format!("{}", &q))
            .color(theme_color(
                theme.theme.syntax(theme.mode, SyntaxRole::Plain),
            ))
            .monospace()
            .append_to(
                &mut layout_job,
                &Style::default(),
                FontSelection::default(),
                Align::LEFT,
            );
        layout_job
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::ThemeMode;

    #[test]
    fn query_layout_underlines_the_positioned_token_only() {
        let position = Position::new(0, 1, 1);
        let highlighted = query_to_layout_job_with_position("broken", Some(&position));
        let ordinary = query_to_layout_job("broken");

        assert!(highlighted
            .sections
            .iter()
            .any(|section| section.format.underline.width > 0.0));
        assert!(ordinary
            .sections
            .iter()
            .all(|section| section.format.underline.width == 0.0));
    }

    // Test 20a (AC-15): the colours follow the theme's mode.
    #[test]
    fn layout_job_colours_follow_the_theme() {
        let dark = ThemeState::default();
        let light = ThemeState {
            mode: ThemeMode::Light,
            ..ThemeState::default()
        };
        let q = "-R/data/sales.csv/-/head-20";
        let colours = |state: &ThemeState| {
            query_to_layout_job_themed(q, None, state)
                .sections
                .iter()
                .map(|s| s.format.color)
                .collect::<Vec<_>>()
        };
        assert_ne!(colours(&dark), colours(&light));
        let action = theme_color(dark.theme.syntax(ThemeMode::Dark, SyntaxRole::Action));
        assert!(colours(&dark).contains(&action));
    }
}

/// Helper function to display styled query tokens (used by both display functions)
fn display_styled_query_tokens(ui: &mut egui::Ui, styled_query: &StyledQuery) {
    let layout_job = styled_query_to_layout_job(styled_query, &theme_of(ui.ctx()));
    ui.label(layout_job);
}

/// Display a StyledQuery with different colors for each token type
/// Supports any type that implements Into<StyledQuery>
pub fn display_styled_query<T>(ui: &mut egui::Ui, query: T) -> egui::Response
where
    T: Into<StyledQuery>,
{
    let styled_query: StyledQuery = query.into();

    ui.horizontal_wrapped(|ui| {
        display_styled_query_tokens(ui, &styled_query);
    })
    .response
}

/// Display a StyledQuery with different colors for each token type
/// Supports any type that implements Into<StyledQuery>
pub fn display_styled_query_with_position<T: QueryRenderer>(
    ui: &mut egui::Ui,
    query: &T,
    position: &Position,
) -> egui::Response
where
    T: Into<StyledQuery>,
{
    let styled_query = StyledQuery::from_query(query, position);

    ui.horizontal_wrapped(|ui| {
        display_styled_query_tokens(ui, &styled_query);
    })
    .response
}

/// Display a StyledQuery with a label
/// Supports any type that implements Into<StyledQuery>
pub fn labeled_styled_query<T>(ui: &mut egui::Ui, label: &str, query: T) -> egui::Response
where
    T: Into<StyledQuery>,
{
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{}:", label));
        let styled_query: StyledQuery = query.into();
        display_styled_query_tokens(ui, &styled_query);
    })
    .response
}

/// Display an Error object with syntax highlighting for query and key if available
pub fn display_error(ui: &mut egui::Ui, error: &Error) -> egui::Response {
    ui.vertical(|ui| {
        // Error header with type and color coding
        let error_color = Color32::from_rgb(255, 100, 100); // Light red
        ui.colored_label(error_color, format!("❌ {:?}", error.error_type));

        // Error message
        ui.colored_label(Color32::from_rgb(200, 200, 200), &error.message);

        // Position if available
        if !error.position.is_unknown() {
            ui.label(format!("Position: {}", error.position));
        }

        // Query with syntax highlighting if available
        if let Some(query_str) = &error.query {
            ui.separator();
            if let Ok(query) = parse_query(query_str) {
                display_styled_query_with_position(ui, &query, &error.position);
            } else {
                // If parsing fails, display as plain text
                ui.horizontal_wrapped(|ui| {
                    ui.label("Query:");
                    ui.label(query_str);
                });
            }
        }

        // Key as plain text if available
        if let Some(key_str) = &error.key {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label("Key:");
                ui.label(key_str);
            });
        }
    })
    .response
}

pub fn display_status(ui: &mut egui::Ui, status: Status) -> egui::Response {
    match status {
        Status::None => ui.colored_label(Color32::from_rgb(150, 150, 150), "None"),
        Status::Directory => ui.colored_label(Color32::GREEN, "DIR"),
        Status::Recipe => ui.colored_label(Color32::BLUE, "Recipe"),
        Status::Submitted => ui.colored_label(Color32::YELLOW, "Submitted"),
        Status::Dependencies => ui.colored_label(Color32::YELLOW, "Dep."),
        Status::Processing => ui.colored_label(Color32::YELLOW, "Processing"),
        Status::Partial => ui.colored_label(Color32::from_hex("#5dc000ff").unwrap(), "Partial"),
        Status::Error => ui.colored_label(Color32::RED, "Error"),
        Status::Storing => ui.colored_label(Color32::YELLOW, "Storing"),
        Status::Ready => ui.colored_label(Color32::GREEN, "Ready"),
        Status::Expired => ui.colored_label(Color32::from_hex("#57b157ff").unwrap(), "Expired"),
        Status::Cancelled => ui.colored_label(Color32::RED, "Cancelled"),
        Status::Source => ui.colored_label(Color32::from_hex("#00ff73ff").unwrap(), "Source"),
        Status::Override => ui.colored_label(Color32::from_hex("#4cec0dff").unwrap(), "Override"),
        Status::Volatile => ui.colored_label(Color32::from_hex("#9aee08ff").unwrap(), "Volatile"),
    }
}

pub fn display_progress(ui: &mut egui::Ui, progress: &ProgressEntry) -> egui::Response {
    if progress.is_done() {
        ui.colored_label(Color32::GREEN, "✔ Done")
    } else if progress.is_off() {
        ui.colored_label(Color32::GRAY, " - ")
    } else if progress.is_tick() {
        ui.spinner()
    } else {
        let progress_ratio = if progress.total > 0 {
            progress.done as f32 / progress.total as f32
        } else {
            0.0
        };
        let msg = if let Some(eta) = &progress.eta {
            format!(
                "{}/{} {} (ETA: {})",
                progress.done, progress.total, progress.message, eta
            )
        } else {
            format!("{}/{} {}", progress.done, progress.total, progress.message)
        };
        ui.add(egui::ProgressBar::new(progress_ratio).text(msg))
    }
}

/// Display metadata value in a structured form.
pub fn display_metadata(ui: &mut egui::Ui, metadata: &MetadataRecord) -> egui::Response {
    let asset_info = metadata.get_asset_info();
    ui.vertical(|ui| {
        display_asset_info(ui, &asset_info);

        if !metadata.log.is_empty() {
            ui.separator();
            ui.heading("Log");
            for entry in metadata.log.iter().rev().take(10) {
                let kind_color = match entry.kind {
                    LogEntryKind::Debug => Color32::GRAY,
                    LogEntryKind::Info => Color32::LIGHT_BLUE,
                    LogEntryKind::Warning => Color32::YELLOW,
                    LogEntryKind::Error => Color32::RED,
                };
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(kind_color, format!("{:?}", entry.kind));
                    ui.label(&entry.timestamp);
                    ui.label(&entry.message);
                });
            }
            if metadata.log.len() > 10 {
                ui.label(format!("... {} more log entries", metadata.log.len() - 10));
            }
        }
    })
    .response
}

fn argument_type_label(argument_type: &ArgumentType) -> String {
    match argument_type {
        ArgumentType::String => "string".to_string(),
        ArgumentType::Integer => "int".to_string(),
        ArgumentType::IntegerOption => "int?".to_string(),
        ArgumentType::Float => "float".to_string(),
        ArgumentType::FloatOption => "float?".to_string(),
        ArgumentType::Boolean => "bool".to_string(),
        ArgumentType::BooleanOption => "bool?".to_string(),
        ArgumentType::Any => "any".to_string(),
        ArgumentType::None => "none".to_string(),
        ArgumentType::GlobalEnum(name) => format!("global-enum({})", name),
        ArgumentType::Enum(e) => format!("enum({}; {} values)", e.name, e.values.len()),
        ArgumentType::Node(n) => format!("node(.{})", n.extension),
    }
}

/// Compact one-line command metadata renderer.
pub fn display_command_metadata_compact(
    ui: &mut egui::Ui,
    command_metadata: &CommandMetadata,
) -> egui::Response {
    ui.horizontal_wrapped(|ui| {
        let namespace = if command_metadata.namespace.is_empty() {
            "root"
        } else {
            command_metadata.namespace.as_str()
        };
        let signature = format!(
            "{}::{}({} args)",
            namespace,
            command_metadata.name,
            command_metadata.arguments.len()
        );
        ui.strong(signature);
        if !command_metadata.doc.is_empty() {
            ui.label(format!(" - {}", command_metadata.doc));
        }
    })
    .response
}

/// Full command metadata renderer.
pub fn display_command_metadata(
    ui: &mut egui::Ui,
    command_metadata: &CommandMetadata,
) -> egui::Response {
    ui.vertical(|ui| {
        display_command_metadata_compact(ui, command_metadata);

        ui.separator();
        ui.horizontal(|ui| {
            ui.colored_label(Color32::LIGHT_GRAY, "Realm:");
            ui.label(if command_metadata.realm.is_empty() {
                "main"
            } else {
                command_metadata.realm.as_str()
            });
            ui.colored_label(Color32::LIGHT_GRAY, "Namespace:");
            ui.label(if command_metadata.namespace.is_empty() {
                "root"
            } else {
                command_metadata.namespace.as_str()
            });
        });

        if !command_metadata.label.is_empty() {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "Label:");
                ui.label(&command_metadata.label);
            });
        }
        if !command_metadata.module.is_empty() {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "Module:");
                ui.label(&command_metadata.module);
            });
        }
        if !command_metadata.filename.is_empty() {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "Filename:");
                ui.label(&command_metadata.filename);
            });
        }

        ui.horizontal(|ui| {
            ui.colored_label(Color32::LIGHT_GRAY, "Flags:");
            ui.label(format!(
                "volatile={}, async={}",
                command_metadata.volatile, command_metadata.is_async
            ));
        });

        if let Some(state_argument) = &command_metadata.state_argument {
            ui.separator();
            ui.strong("State Argument");
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{}: {}",
                    state_argument.name,
                    argument_type_label(&state_argument.argument_type)
                ));
            });
        }

        ui.separator();
        ui.strong(format!("Arguments ({})", command_metadata.arguments.len()));
        if command_metadata.arguments.is_empty() {
            ui.label("<none>");
        } else {
            for arg in &command_metadata.arguments {
                ui.group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&arg.name);
                        if !arg.label.is_empty() {
                            ui.label(format!("({})", arg.label));
                        }
                        ui.label(format!("type={}", argument_type_label(&arg.argument_type)));
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("default={:?}", arg.default));
                        if arg.multiple {
                            let text = if arg.shape.is_list() {
                                "multiple".to_string()
                            } else {
                                format!("multiple: {}", arg.shape.name())
                            };
                            ui.colored_label(Color32::LIGHT_BLUE, text);
                        }
                        if arg.injected {
                            ui.colored_label(Color32::LIGHT_GREEN, "injected");
                        }
                        if !arg.hints.is_empty() {
                            ui.label(format!("hints={}", arg.hints.len()));
                        }
                        if !arg.presets.is_empty() {
                            ui.label(format!("presets={}", arg.presets.len()));
                        }
                    });
                    if let ArgumentType::Enum(enum_arg) = &arg.argument_type {
                        ui.collapsing("Enum alternatives", |ui| {
                            for alt in &enum_arg.values {
                                ui.label(format!("{} => {:?}", alt.alias, alt.value));
                            }
                            if enum_arg.others_allowed {
                                ui.colored_label(Color32::YELLOW, "others allowed");
                            }
                        });
                    }
                });
            }
        }

        if !command_metadata.presets.is_empty() {
            ui.separator();
            ui.strong(format!("Presets ({})", command_metadata.presets.len()));
            for preset in &command_metadata.presets {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&preset.label);
                    if !preset.description.is_empty() {
                        ui.label(format!(" - {}", &preset.description));
                    }
                    ui.label(format!("action={}", preset.action.encode()));
                });
            }
        }

        if !command_metadata.next.is_empty() {
            ui.separator();
            ui.strong(format!("Next ({})", command_metadata.next.len()));
            for preset in &command_metadata.next {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&preset.label);
                    ui.label(format!("action={}", preset.action.encode()));
                });
            }
        }
    })
    .response
}

/// Display an AssetInfo structure with comprehensive information
pub fn display_asset_info(ui: &mut egui::Ui, asset_info: &AssetInfo) -> egui::Response {
    ui.vertical(|ui| {
        // Header with title and icon
        ui.horizontal(|ui| {
            if !asset_info.unicode_icon.is_empty() {
                ui.label(egui::RichText::new(&asset_info.unicode_icon).size(20.0));
            }
            if let Some(error) = &asset_info.error_data {
                display_status(ui, asset_info.status).on_hover_ui(|ui| {
                    display_error(ui, error);
                });
            } else {
                display_status(ui, asset_info.status);
            }

            let title = if !asset_info.title.is_empty() {
                asset_info.title.clone()
            } else if let Some(filename) = &asset_info.filename {
                filename.clone()
            } else {
                "<no title>".to_string()
            };
            ui.label(&title);

            ui.label(asset_info.filename.as_deref().unwrap_or("<no filename>"));
            if let Some(file_size) = asset_info.file_size {
                ui.colored_label(Color32::LIGHT_GRAY, " Size:");
                ui.label(format_file_size(file_size))
                    .on_hover_text(format!("{} bytes", file_size));
            }
            display_progress(ui, &asset_info.progress);
        });

        ui.heading(asset_info.title.clone());
        ui.separator();
        if let Some(query) = &asset_info.query {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "• Query:");
                display_styled_query(ui, query.clone());
            });
        }
        if let Some(key) = &asset_info.key {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "• Key:");
                ui.label(key.encode());
            });
        }
        if !asset_info.message.is_empty() {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "• Message:");
                ui.label(&asset_info.message);
            });
        }
        if !asset_info.description.is_empty() {
            ui.separator();
            ui.heading("Description:");
            ui.label(&asset_info.description);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.colored_label(Color32::LIGHT_GRAY, "• Type:");
            ui.label(&asset_info.type_identifier);
        });
        ui.horizontal(|ui| {
            ui.colored_label(Color32::LIGHT_GRAY, "• Media Type:");
            ui.label(&asset_info.media_type);
        });
        if let Some(data_format) = &asset_info.data_format {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, "• Data Format:");
                ui.label(data_format);
            });
        }

        // Last updated time if available
        if !asset_info.updated.is_empty() {
            ui.horizontal(|ui| {
                ui.colored_label(Color32::LIGHT_GRAY, " Updated:");
                ui.label(&asset_info.updated);
            });
        }
    })
    .response
}

/// Helper function to format file sizes in human-readable format
fn format_file_size(size: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size_f = size as f64;
    let mut unit_index = 0;

    while size_f >= 1024.0 && unit_index < UNITS.len() - 1 {
        size_f /= 1024.0;
        unit_index += 1;
    }

    if unit_index == 0 {
        format!("{} {}", size, UNITS[unit_index])
    } else {
        format!("{:.1} {}", size_f, UNITS[unit_index])
    }
}

/// Display a table of AssetInfo items with columns for key properties
/// Returns the response and optionally the index of a clicked row
pub fn display_asset_info_table(ui: &mut egui::Ui, assets: &[AssetInfo]) -> Option<usize> {
    use egui_extras::{Column, TableBuilder};

    let text_height = egui::TextStyle::Body
        .resolve(ui.style())
        .size
        .max(ui.spacing().interact_size.y);

    let mut clicked_row: Option<usize> = None;

    let table = TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::auto()) // Icon
        .column(Column::auto()) // Status
        .column(Column::initial(200.0).at_least(100.0).resizable(true)) // Name/Title
        .column(Column::auto()) // Size
        .column(Column::initial(150.0).at_least(80.0).resizable(true)) // Progress
        .column(Column::remainder()) // Message
        .min_scrolled_height(0.0);

    let _table_output = table
        .header(20.0, |mut header| {
            header.col(|ui| {
                ui.strong("");
            });
            header.col(|ui| {
                ui.strong("Status");
            });
            header.col(|ui| {
                ui.strong("Name");
            });
            header.col(|ui| {
                ui.strong("Size");
            });
            header.col(|ui| {
                ui.strong("Progress");
            });
            header.col(|ui| {
                ui.strong("Message");
            });
        })
        .body(|mut body| {
            for (row_index, asset_info) in assets.iter().enumerate() {
                body.row(text_height, |mut row| {
                    // Icon column
                    row.col(|ui| {
                        if !asset_info.unicode_icon.is_empty() {
                            ui.label(&asset_info.unicode_icon);
                        }
                    });

                    // Status column
                    row.col(|ui| {
                        if let Some(error) = &asset_info.error_data {
                            display_status(ui, asset_info.status).on_hover_ui(|ui| {
                                display_error(ui, error);
                            });
                        } else {
                            display_status(ui, asset_info.status);
                        }
                    });

                    // Name/Title column
                    row.col(|ui| {
                        let name = if !asset_info.title.is_empty() {
                            asset_info.title.clone()
                        } else if let Some(filename) = &asset_info.filename {
                            filename.clone()
                        } else if let Some(key) = &asset_info.key {
                            key.encode()
                        } else {
                            "<unnamed>".to_string()
                        };

                        if ui.selectable_label(false, name).clicked() {
                            clicked_row = Some(row_index);
                        }
                    });

                    // Size column
                    row.col(|ui| {
                        if let Some(file_size) = asset_info.file_size {
                            ui.label(format_file_size(file_size))
                                .on_hover_text(format!("{} bytes", file_size));
                        } else {
                            ui.label("-");
                        }
                    });

                    // Progress column
                    row.col(|ui| {
                        display_progress(ui, &asset_info.progress);
                    });

                    // Message column
                    row.col(|ui| {
                        if !asset_info.message.is_empty() {
                            ui.label(&asset_info.message);
                        }
                    });
                });
            }
        });
    clicked_row
}

pub(crate) fn display_image(ui: &mut egui::Ui, value: &DynamicImage) -> egui::Response {
    use egui::ColorImage;
    use image::GenericImageView;

    let (width, height) = value.dimensions();
    let size = [width as f32, height as f32];

    // Convert DynamicImage to ColorImage
    let color_image = match value {
        DynamicImage::ImageLuma8(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let luma = p[0];
                    Color32::from_rgb(luma, luma, luma)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageLumaA8(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let luma = p[0];
                    let alpha = p[1];
                    Color32::from_rgba_unmultiplied(luma, luma, luma, alpha)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageRgb8(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| Color32::from_rgb(p[0], p[1], p[2]))
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageRgba8(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]))
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageLuma16(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let luma = (p[0] >> 8) as u8; // Downsample from 16-bit to 8-bit
                    Color32::from_rgb(luma, luma, luma)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageLumaA16(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let luma = (p[0] >> 8) as u8; // Downsample from 16-bit to 8-bit
                    let alpha = (p[1] >> 8) as u8;
                    Color32::from_rgba_unmultiplied(luma, luma, luma, alpha)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageRgb16(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let r = (p[0] >> 8) as u8; // Downsample from 16-bit to 8-bit
                    let g = (p[1] >> 8) as u8;
                    let b = (p[2] >> 8) as u8;
                    Color32::from_rgb(r, g, b)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageRgba16(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let r = (p[0] >> 8) as u8; // Downsample from 16-bit to 8-bit
                    let g = (p[1] >> 8) as u8;
                    let b = (p[2] >> 8) as u8;
                    let a = (p[3] >> 8) as u8;
                    Color32::from_rgba_unmultiplied(r, g, b, a)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageRgb32F(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let r = (p[0].clamp(0.0, 1.0) * 255.0) as u8; // Convert float to 8-bit
                    let g = (p[1].clamp(0.0, 1.0) * 255.0) as u8;
                    let b = (p[2].clamp(0.0, 1.0) * 255.0) as u8;
                    Color32::from_rgb(r, g, b)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        DynamicImage::ImageRgba32F(img) => {
            let pixels: Vec<Color32> = img
                .pixels()
                .map(|p| {
                    let r = (p[0].clamp(0.0, 1.0) * 255.0) as u8; // Convert float to 8-bit
                    let g = (p[1].clamp(0.0, 1.0) * 255.0) as u8;
                    let b = (p[2].clamp(0.0, 1.0) * 255.0) as u8;
                    let a = (p[3].clamp(0.0, 1.0) * 255.0) as u8;
                    Color32::from_rgba_unmultiplied(r, g, b, a)
                })
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
        _ => {
            // Fallback for any unsupported image format: convert to RGBA8
            let rgba8 = value.to_rgba8();
            let pixels: Vec<Color32> = rgba8
                .pixels()
                .map(|p| Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]))
                .collect();
            ColorImage::from_rgba_unmultiplied(
                [rgba8.width() as usize, rgba8.height() as usize],
                &pixels
                    .iter()
                    .flat_map(|c| c.to_array())
                    .collect::<Vec<u8>>(),
            )
        }
    };

    let texture = ui.ctx().load_texture(
        "dynamic_image",
        color_image,
        egui::TextureOptions::default(),
    );
    ui.add(egui::Image::new(&texture).fit_to_exact_size(size.into()))
}

/// How many rows of a `RecordView` the egui preview grid shows. Small on purpose: this is a
/// debugging/inspection aid, not a scrollable data browser (`display_asset_info_table`'s
/// `egui_extras::TableBuilder` is the pattern for that, when a record view needs one).
#[cfg(feature = "records")]
const RECORD_VIEW_GRID_PREVIEW_ROWS: usize = 20;

/// A small grid preview of a `RecordView`: field labels as headers, up to
/// [`RECORD_VIEW_GRID_PREVIEW_ROWS`] rows of cells below. `RecordView` is synchronous
/// (phase2-architecture.md §"Views are synchronous; asynchronous work is a source"), so reading
/// cells directly here — rather than going through `write_table` as the web backend's HTML
/// rendering does — needs no materialization step.
#[cfg(feature = "records")]
pub(crate) fn display_record_view(
    ui: &mut egui::Ui,
    value: &std::sync::Arc<dyn liquers_records::RecordView>,
) -> egui::Response {
    ui.vertical(|ui| {
        let schema = value.schema();
        let total = value.len();
        let preview_len = total.min(RECORD_VIEW_GRID_PREVIEW_ROWS);
        ui.label(format!(
            "Record view: {} row(s) x {} column(s){}",
            total,
            schema.fields.len(),
            if total > preview_len {
                format!(" (showing first {})", preview_len)
            } else {
                String::new()
            }
        ));
        egui::Grid::new(format!(
            "record_view_preview_{:p}",
            std::sync::Arc::as_ptr(value)
        ))
        .striped(true)
        .show(ui, |ui| {
            for field in &schema.fields {
                ui.strong(&field.label);
            }
            ui.end_row();
            for row in 0..preview_len {
                for col in 0..schema.fields.len() {
                    let text = match value.value(row, col) {
                        Ok(field_value) => record_field_value_to_text(&field_value),
                        Err(err) => format!("<{}>", err),
                    };
                    ui.label(text);
                }
                ui.end_row();
            }
        });
    })
    .response
}

/// A `FieldValue` as short display text for the egui grid preview. Enumerated rather than a
/// catch-all so a new `FieldValue` variant is a compile error here, per `CLAUDE.md`'s rule
/// against `_ =>` on an enum this project owns.
#[cfg(feature = "records")]
fn record_field_value_to_text(value: &liquers_records::FieldValue) -> String {
    match value {
        liquers_records::FieldValue::Null => String::new(),
        liquers_records::FieldValue::Bool(v) => v.to_string(),
        liquers_records::FieldValue::Int(v) => v.to_string(),
        liquers_records::FieldValue::UInt(v) => v.to_string(),
        liquers_records::FieldValue::Float(v) => v.to_string(),
        liquers_records::FieldValue::Text(v) => v.to_string(),
        liquers_records::FieldValue::Bytes(v) => format!("<{} bytes>", v.len()),
        liquers_records::FieldValue::Date(v) => format!("date:{}", v),
        liquers_records::FieldValue::Timestamp(v) => format!("ts:{}", v),
        liquers_records::FieldValue::Vector(v) => format!("[{} floats]", v.len()),
    }
}

/// A `RecordSource` cannot be previewed as a grid here: opening its stream needs an `await`, and
/// egui rendering is synchronous (phase2-architecture.md §"Views are synchronous; asynchronous
/// work is a source"). So it gets a one-line summary, from `chunks()`/`manifest()` — both
/// synchronous, no I/O.
#[cfg(feature = "records")]
pub(crate) fn display_record_source(
    ui: &mut egui::Ui,
    value: &std::sync::Arc<dyn liquers_records::RecordSource>,
) -> egui::Response {
    let chunk_summary = match value.chunks() {
        liquers_records::ChunkList::Known(ids) => format!("{} chunk(s)", ids.len()),
        liquers_records::ChunkList::Unbounded { computed } => {
            format!("at least {} chunk(s) (unbounded)", computed.len())
        }
    };
    let manifest_note = if value.manifest().is_some() {
        " \u{b7} has a manifest"
    } else {
        ""
    };
    ui.label(format!("Record source: {}{}", chunk_summary, manifest_note))
}
