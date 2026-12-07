//! An editor and its preview in the browser: two panes with a draggable boundary, and the toggles
//! that show and hide them (design `editor-preview-split`).
//!
//! # Purpose
//!
//! The HTML of a [`SplitLayout`]: a flex container whose editor pane has the layout's size (the
//! CSS variable `--lq-split-size`), a handle the browser driver drags, and the preview pane. The
//! driver (`crate::ui::web::app`) moves the boundary while the pointer is down and sends
//! [`SPLIT_EVENT`](crate::ui::split::SPLIT_EVENT) with the new size when it is released, so the
//! element keeps it across re-renders.
//!
//! # Main components
//!
//! - [`split_html`]: the panes, in the order of the layout's side.
//! - [`split_toggles_html`]: the editor (pencil) and preview (monitor) toggle buttons.
//! - [`SPLIT_CSS`]: the stylesheet, written beside `EDITOR_CSS` by the browser driver.
//!
//! # Where it is used
//!
//! - `EditorElement::render_web` and `QueryConsoleElement::render_web`.
//!
//! # Related concepts
//!
//! - `crate::ui::split`: the layout and the pane rule; `crate::egui::split`: the same in egui.
//!
//! # Examples
//!
//! ```
//! use liquers_lib::ui::split::{Panes, SplitLayout, SplitSide};
//! use liquers_lib::ui::web::split::split_html;
//!
//! let html = split_html(&SplitLayout::new(SplitSide::Left), Panes { editor: true, preview: true },
//!     "<p>editor</p>", "<p>value</p>");
//! assert!(html.contains("lq-split-left") && html.contains("--lq-split-size:340px"));
//! assert!(html.find("editor").unwrap() < html.find("value").unwrap());
//! ```

use crate::ui::event::UIEventKind;
use crate::ui::split::{Panes, SplitLayout, SplitSide};
use crate::ui::web::editor::ph_html;
use crate::ui::web::html::{escape_html, event_attr};

/// The split's stylesheet, written beside `EDITOR_CSS` by the browser driver.
pub const SPLIT_CSS: &str = r#"
.lq-split{display:flex;gap:0;align-items:stretch;flex:1 1 auto;width:100%;min-width:0;min-height:0;box-sizing:border-box}
.lq-split-left{flex-direction:row}
.lq-split-right{flex-direction:row-reverse}
.lq-split-top{flex-direction:column}
.lq-split-bottom{flex-direction:column-reverse}
.lq-split-editor{flex:0 1 var(--lq-split-size);min-width:0;min-height:0;overflow:auto}
.lq-split-left>.lq-split-editor,.lq-split-right>.lq-split-editor{min-width:80px}
.lq-split-top>.lq-split-editor,.lq-split-bottom>.lq-split-editor{min-height:80px}
.lq-split-left>.lq-split-preview,.lq-split-right>.lq-split-preview{min-width:160px}
.lq-split-top>.lq-split-preview,.lq-split-bottom>.lq-split-preview{min-height:160px}
.lq-split-preview{flex:1 1 0;min-width:0;min-height:0;overflow:auto;padding:2px 6px}
.lq-split-single>.lq-split-editor,.lq-split-single>.lq-split-preview{flex:1 1 auto;min-width:0;min-height:0}
.lq-split-handle{flex:0 0 6px;background:var(--lq-line);touch-action:none;user-select:none}
.lq-split-left>.lq-split-handle,.lq-split-right>.lq-split-handle{cursor:col-resize}
.lq-split-top>.lq-split-handle,.lq-split-bottom>.lq-split-handle{cursor:row-resize}
.lq-split-handle:hover,.lq-split-dragging>.lq-split-handle{background:var(--lq-accent)}
.lq-split-toggles{display:inline-flex;gap:2px}
.lq-split-toggles button i::before{content:attr(data-fallback);font-style:normal}
"#;

/// The panes of `layout`: the editor pane, the handle and the preview pane when `panes` has
/// both; the one pane, filling the area, otherwise.
pub fn split_html(layout: &SplitLayout, panes: Panes, editor: &str, preview: &str) -> String {
    let side = layout.side.name();
    let editor_pane = format!("<div class=\"lq-split-editor\">{editor}</div>");
    let preview_pane = format!("<div class=\"lq-split-preview\">{preview}</div>");
    match (panes.editor, panes.preview) {
        (true, true) => format!(
            "<div class=\"lq-split lq-split-{side}\" data-lq-split=\"{side}\" style=\"--lq-split-size:{}px\">{editor_pane}<div class=\"lq-split-handle\" role=\"separator\" aria-orientation=\"{}\" title=\"Drag to resize\"></div>{preview_pane}</div>",
            layout.effective_size().round(),
            match layout.side {
                SplitSide::Left | SplitSide::Right => "vertical",
                SplitSide::Top | SplitSide::Bottom => "horizontal",
            },
        ),
        (true, false) => format!("<div class=\"lq-split lq-split-{side} lq-split-single\">{editor_pane}</div>"),
        (false, true) => format!("<div class=\"lq-split lq-split-{side} lq-split-single\">{preview_pane}</div>"),
        (false, false) => String::new(),
    }
}

/// The editor and preview toggles, sending `editor_event` and `preview_event`. A toggle that
/// would leave nothing shown is disabled, the preview's too while there is no preview.
pub fn split_toggles_html(
    editor_on: bool,
    preview_on: bool,
    preview_present: bool,
    editor_event: &str,
    preview_event: &str,
) -> String {
    let panes = SplitLayout::panes(editor_on, preview_on, preview_present);
    let button = |on: bool, enabled: bool, event: &str, icon: &str, fallback: &str, title: &str| {
        format!(
            "<button type=\"button\" class=\"lq-split-toggle{}\" title=\"{}\" aria-pressed=\"{}\"{}{}>{}</button>",
            if on { " lq-mode-on" } else { "" },
            escape_html(title),
            on,
            if enabled { "" } else { " disabled" },
            event_attr(&UIEventKind::Named(event.to_string())),
            ph_html(icon, fallback)
        )
    };
    format!(
        "<span class=\"lq-split-toggles\">{}{}</span>",
        button(
            panes.editor,
            panes.preview,
            editor_event,
            "pencil-simple",
            "\u{270E}",
            "Show or hide the editor"
        ),
        button(
            panes.preview,
            preview_present,
            preview_event,
            "monitor",
            "\u{25A3}",
            if preview_present {
                "Show or hide the preview"
            } else {
                "No preview yet"
            }
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AC-6: the panes, the handle and the size; one pane fills the area.
    #[test]
    fn split_html_orders_panes_by_side() {
        let both = Panes {
            editor: true,
            preview: true,
        };
        for side in [
            SplitSide::Left,
            SplitSide::Right,
            SplitSide::Top,
            SplitSide::Bottom,
        ] {
            let html = split_html(
                &SplitLayout::new(side).with_size(412.0),
                both,
                "EDITOR",
                "PREVIEW",
            );
            assert!(
                html.contains(&format!("lq-split-{}", side.name())),
                "{html}"
            );
            assert!(html.contains("--lq-split-size:412px"), "{html}");
            assert!(html.contains("lq-split-handle"), "{html}");
            // Markup order is always editor, handle, preview; the side is CSS.
            assert!(html.find("EDITOR").unwrap() < html.find("lq-split-handle").unwrap());
            assert!(html.find("lq-split-handle").unwrap() < html.find("PREVIEW").unwrap());
        }
        let one = split_html(
            &SplitLayout::default(),
            Panes {
                editor: false,
                preview: true,
            },
            "EDITOR",
            "PREVIEW",
        );
        assert!(
            !one.contains("EDITOR")
                && !one.contains("lq-split-handle")
                && one.contains("lq-split-single")
        );
        assert!(SPLIT_CSS.contains(".lq-split-handle"));
        // The split fills its container, and a saved size wider than it shrinks to leave the
        // preview its minimum.
        assert!(SPLIT_CSS
            .contains(".lq-split{display:flex;gap:0;align-items:stretch;flex:1 1 auto;width:100%"));
        assert!(SPLIT_CSS.contains(".lq-split-editor{flex:0 1 var(--lq-split-size)"));
        assert!(SPLIT_CSS.contains(
            ".lq-split-left>.lq-split-preview,.lq-split-right>.lq-split-preview{min-width:160px}"
        ));
    }

    /// AC-3, AC-6: the toggles' state and what is disabled.
    #[test]
    fn split_toggles_html_disables_the_last_pane() {
        let html = split_toggles_html(true, true, true, "a", "b");
        assert!(html.contains("data-lq-event=\"a\"") && html.contains("data-lq-event=\"b\""));
        assert!(!html.contains("disabled"), "{html}");
        // Only the editor drawn: its toggle is disabled.
        let html = split_toggles_html(true, false, true, "a", "b");
        assert_eq!(html.matches("disabled").count(), 1, "{html}");
        // No preview: the preview toggle is disabled, and so is the editor's.
        let html = split_toggles_html(true, true, false, "a", "b");
        assert_eq!(html.matches(" disabled").count(), 2, "{html}");
    }
}
