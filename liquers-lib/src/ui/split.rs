//! Two panes, an editor and the value it previews, with a boundary the user drags and a toggle
//! for each pane (design `editor-preview-split`).
//!
//! # Purpose
//!
//! Wherever an editor is shown with its value, the two trade space through one layout: the
//! editor's side and size are a [`SplitLayout`], saved with the element; which panes are drawn is
//! [`SplitLayout::panes`], from the element's own visibility flags. This module is
//! renderer-neutral; `crate::egui::split` draws it in egui and `crate::ui::web::split` in HTML.
//!
//! # Main components
//!
//! - [`SplitSide`]: where the editor pane is (left by default).
//! - [`SplitLayout`]: the side and the editor's size in points; [`SplitLayout::on_event`] takes
//!   the size a browser drag reports ([`SPLIT_EVENT`]).
//! - [`Panes`]: the panes to draw; never neither.
//! - [`MIN_EDITOR`], [`MIN_PREVIEW`]: the smallest sizes a drag leaves.
//!
//! # Where it is used
//!
//! - `crate::ui::editor::EditorElement` (the editor and its own preview) and
//!   `crate::ui::widgets::QueryConsoleElement` (the query editor and the value); a host drawing an
//!   editor beside its own viewer can keep a `SplitLayout` of its own.
//!
//! # Related concepts
//!
//! - `crate::ui::event::UIEvent`: the browser sends [`SPLIT_EVENT`] with a `size` field when a
//!   drag ends; `specs/reference/UI_INTERFACE_FSD.md` §Editors.
//!
//! # Examples
//!
//! ```
//! use liquers_lib::ui::split::{Panes, SplitLayout, SplitSide, SPLIT_EVENT};
//! use liquers_lib::ui::event::{UIEvent, UIEventKind};
//! use liquers_lib::value::Value;
//!
//! let mut layout = SplitLayout::new(SplitSide::Left);
//! let drag = UIEvent::new(UIEventKind::Named(SPLIT_EVENT.into()))
//!     .with_field("size", Value::from("412".to_string()));
//! assert!(layout.on_event(&drag));
//! assert_eq!(layout.size, 412.0);
//! // The editor hidden and no preview to show: the editor is drawn all the same.
//! assert_eq!(SplitLayout::panes(false, true, false), Panes { editor: true, preview: false });
//! ```

use serde::{Deserialize, Serialize};

use liquers_core::value::ValueInterface;

use crate::ui::event::{UIEvent, UIEventKind};

/// The UI event a browser sends when a drag of the boundary ends; its `size` field is the
/// editor pane's new size in pixels, as text.
pub const SPLIT_EVENT: &str = "lq:split";
/// The smallest editor pane a drag leaves; content wider than the pane scrolls sideways.
pub const MIN_EDITOR: f32 = 80.0;
/// The smallest preview pane a drag leaves, when there is room for both minimums.
pub const MIN_PREVIEW: f32 = 160.0;
/// The editor pane's size when none was set.
pub const DEFAULT_EDITOR_SIZE: f32 = 340.0;

/// Where the editor pane is; the preview takes the rest of the area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitSide {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl SplitSide {
    /// Left or right: the panes are side by side and the size is a width.
    pub fn is_horizontal(self) -> bool {
        match self {
            SplitSide::Left | SplitSide::Right => true,
            SplitSide::Top | SplitSide::Bottom => false,
        }
    }

    /// The name used in markup and saved elements.
    pub fn name(self) -> &'static str {
        match self {
            SplitSide::Left => "left",
            SplitSide::Right => "right",
            SplitSide::Top => "top",
            SplitSide::Bottom => "bottom",
        }
    }
}

/// The editor pane's side and size (points in egui, CSS pixels in the browser).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitLayout {
    pub side: SplitSide,
    pub size: f32,
}

impl Default for SplitLayout {
    fn default() -> Self {
        SplitLayout {
            side: SplitSide::Left,
            size: DEFAULT_EDITOR_SIZE,
        }
    }
}

/// The panes to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panes {
    pub editor: bool,
    pub preview: bool,
}

impl SplitLayout {
    /// The editor on `side`, at the default size.
    pub fn new(side: SplitSide) -> Self {
        SplitLayout {
            side,
            size: DEFAULT_EDITOR_SIZE,
        }
    }

    /// At `size` (builder style), at least [`MIN_EDITOR`].
    pub fn with_size(mut self, size: f32) -> Self {
        self.set_size(size);
        self
    }

    /// Sets the editor pane's size, at least [`MIN_EDITOR`]; a size that is not a finite number
    /// is ignored.
    pub fn set_size(&mut self, size: f32) {
        if size.is_finite() {
            self.size = size.max(MIN_EDITOR);
        }
    }

    /// The size to draw with: a saved size below the minimum (a hand-edited file) is raised.
    pub fn effective_size(&self) -> f32 {
        if self.size.is_finite() {
            self.size.max(MIN_EDITOR)
        } else {
            DEFAULT_EDITOR_SIZE
        }
    }

    /// The panes to draw from the element's flags: the preview when there is one and it is
    /// wanted; the editor when wanted, and whenever the preview is not drawn, so that something
    /// is always shown.
    pub fn panes(editor_on: bool, preview_on: bool, preview_present: bool) -> Panes {
        let preview = preview_on && preview_present;
        Panes {
            editor: editor_on || !preview,
            preview,
        }
    }

    /// A [`SPLIT_EVENT`] with a numeric `size` field sets the size; false for any other event.
    pub fn on_event(&mut self, event: &UIEvent) -> bool {
        let UIEventKind::Named(name) = &event.kind else {
            return false;
        };
        if name != SPLIT_EVENT {
            return false;
        }
        let Some(value) = event.field("size") else {
            return false;
        };
        let size = match value.try_into_f64() {
            Ok(size) => Some(size),
            Err(_) => value
                .try_into_string()
                .ok()
                .and_then(|text| text.trim().parse::<f64>().ok()),
        };
        match size {
            Some(size) if size.is_finite() => {
                self.set_size(size as f32);
                true
            }
            Some(_) | None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    fn drag(size: &str) -> UIEvent {
        UIEvent::new(UIEventKind::Named(SPLIT_EVENT.into()))
            .with_field("size", Value::from(size.to_string()))
    }

    /// AC-3, AC-8: never neither pane; no preview pane without a preview.
    #[test]
    fn panes_never_hides_both() {
        assert_eq!(
            SplitLayout::panes(true, true, true),
            Panes {
                editor: true,
                preview: true
            }
        );
        assert_eq!(
            SplitLayout::panes(false, true, true),
            Panes {
                editor: false,
                preview: true
            }
        );
        assert_eq!(
            SplitLayout::panes(true, false, true),
            Panes {
                editor: true,
                preview: false
            }
        );
        // Both off: the editor stays.
        assert_eq!(
            SplitLayout::panes(false, false, true),
            Panes {
                editor: true,
                preview: false
            }
        );
        // No preview: the editor takes the area whatever its flag.
        assert_eq!(
            SplitLayout::panes(false, true, false),
            Panes {
                editor: true,
                preview: false
            }
        );
        assert_eq!(
            SplitLayout::panes(true, true, false),
            Panes {
                editor: true,
                preview: false
            }
        );
    }

    /// AC-2, AC-6: a drag's size is taken, clamped; anything else is ignored.
    #[test]
    fn split_event_sets_and_clamps_size() {
        let mut layout = SplitLayout::default();
        assert!(layout.on_event(&drag("412.5")));
        assert_eq!(layout.size, 412.5);
        assert!(layout.on_event(&drag("10")));
        assert_eq!(layout.size, MIN_EDITOR);
        assert!(!layout.on_event(&drag("wide")));
        assert!(!layout.on_event(&drag("NaN")));
        assert_eq!(layout.size, MIN_EDITOR);
        let other = UIEvent::new(UIEventKind::Named("qc:params".into()))
            .with_field("size", Value::from("300".to_string()));
        assert!(!layout.on_event(&other));
        assert!(!layout.on_event(&UIEvent::new(UIEventKind::Named(SPLIT_EVENT.into()))));
        let numeric = UIEvent::new(UIEventKind::Named(SPLIT_EVENT.into()))
            .with_field("size", Value::from(300.0));
        assert!(layout.on_event(&numeric));
        assert_eq!(layout.size, 300.0);
    }

    /// AC-5: missing fields load as the defaults; a saved layout round-trips.
    #[test]
    fn layout_serde_defaults() {
        let layout: SplitLayout = serde_json::from_str("{}").unwrap();
        assert_eq!(layout, SplitLayout::default());
        let top: SplitLayout = serde_json::from_str("{\"side\":\"top\"}").unwrap();
        assert_eq!(top, SplitLayout::new(SplitSide::Top));
        let saved = SplitLayout::new(SplitSide::Bottom).with_size(500.0);
        let text = serde_json::to_string(&saved).unwrap();
        assert_eq!(serde_json::from_str::<SplitLayout>(&text).unwrap(), saved);
        let tiny: SplitLayout = serde_json::from_str("{\"size\":3}").unwrap();
        assert_eq!(tiny.effective_size(), MIN_EDITOR);
    }
}
