//! An editor and its preview in egui: two panes with a draggable boundary, and the toggles that
//! show and hide them (design `editor-preview-split`).
//!
//! # Purpose
//!
//! Draws a [`SplitLayout`]: the editor pane is an `egui::Panel` on the layout's side, resizable
//! and clamped to [`MIN_EDITOR`] and [`MIN_PREVIEW`], the preview fills the rest, each scrolling
//! on its own. The size the user drags is copied back into the layout, so the element that owns
//! it saves it.
//!
//! # Main components
//!
//! - [`show_split`]: the two panes, or one when [`Panes`] says so.
//! - [`split_toggles`]: the editor (pencil) and preview (monitor) toggles; a toggle that would
//!   leave nothing shown is disabled.
//!
//! # Where it is used
//!
//! - `EditorElement::show_in_egui` and `QueryConsoleElement::show_in_egui`; a host drawing an
//!   editor beside a viewer of its own (keeping its own `SplitLayout`).
//!
//! # Related concepts
//!
//! - `crate::ui::split`: the layout, the pane rule and the browser's drag event;
//!   `crate::ui::web::split`: the same panes in HTML.
//!
//! # Examples
//!
//! ```
//! use liquers_lib::egui::split::{show_split, split_toggles};
//! # use liquers_lib::ui::split::{SplitLayout, SplitSide};
//!
//! # let ctx = egui::Context::default();
//! let mut layout = SplitLayout::new(SplitSide::Left).with_size(300.0);
//! # let (mut editor_on, mut preview_on) = (true, true);
//! # let mut drawn = (None, None);
//! let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
//!     split_toggles(ui, &mut editor_on, &mut preview_on, true);
//!     let panes = SplitLayout::panes(editor_on, preview_on, true);
//!     drawn = show_split(ui, egui::Id::new("workbench"), &mut layout, panes,
//!         |ui| { ui.label("editor"); 1 }, |ui| { ui.label("viewer"); 2 });
//! });
//! # output.textures_delta.clear(); // no painter here
//! assert_eq!(drawn, (Some(1), Some(2)));
//! ```

use egui::{Id, Ui};

use crate::ui::split::{Panes, SplitLayout, SplitSide, MIN_EDITOR, MIN_PREVIEW};

/// Draws the editor pane on `layout.side` and the preview in the rest of `ui`; copies a dragged
/// size back into `layout`. A pane not in `panes` is not drawn, its closure is not called, and
/// the other pane takes the whole area. Returns what each closure returned.
pub fn show_split<A, B>(
    ui: &mut Ui,
    id: Id,
    layout: &mut SplitLayout,
    panes: Panes,
    editor: impl FnOnce(&mut Ui) -> A,
    preview: impl FnOnce(&mut Ui) -> B,
) -> (Option<A>, Option<B>) {
    match (panes.editor, panes.preview) {
        (true, true) => {}
        (true, false) => return (Some(scrolled(ui, id.with("editor-scroll"), editor)), None),
        (false, true) => return (None, Some(scrolled(ui, id.with("preview-scroll"), preview))),
        (false, false) => return (None, None),
    }
    let horizontal = layout.side.is_horizontal();
    let available = if horizontal {
        ui.available_width()
    } else {
        ui.available_height()
    };
    // Room for both minimums when there is any; otherwise the editor keeps its minimum (AC-2).
    let max = (available - MIN_PREVIEW).max(MIN_EDITOR);
    let size = layout.effective_size().clamp(MIN_EDITOR, max);
    let panel_id = id.with("editor-pane");
    let panel = match layout.side {
        SplitSide::Left => egui::Panel::left(panel_id),
        SplitSide::Right => egui::Panel::right(panel_id),
        SplitSide::Top => egui::Panel::top(panel_id),
        SplitSide::Bottom => egui::Panel::bottom(panel_id),
    };
    let margin = match layout.side {
        SplitSide::Left => egui::Margin {
            left: 0,
            right: 6,
            top: 0,
            bottom: 0,
        },
        SplitSide::Right => egui::Margin {
            left: 6,
            right: 0,
            top: 0,
            bottom: 0,
        },
        SplitSide::Top => egui::Margin {
            left: 0,
            right: 0,
            top: 0,
            bottom: 6,
        },
        SplitSide::Bottom => egui::Margin {
            left: 0,
            right: 0,
            top: 6,
            bottom: 0,
        },
    };
    let shown = panel
        .resizable(true)
        .default_size(size)
        .size_range(MIN_EDITOR..=max)
        .frame(egui::Frame::new().inner_margin(margin))
        .show(ui, |ui| scrolled(ui, id.with("editor-scroll"), editor));
    let drawn = if horizontal {
        shown.response.rect.width()
    } else {
        shown.response.rect.height()
    };
    if drawn.is_finite() && drawn >= MIN_EDITOR && (drawn - layout.size).abs() > 0.5 {
        layout.set_size(drawn);
    }
    let value = egui::CentralPanel::no_frame()
        .show(ui, |ui| scrolled(ui, id.with("preview-scroll"), preview))
        .inner;
    (Some(shown.inner), Some(value))
}

fn scrolled<R>(ui: &mut Ui, id: Id, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::ScrollArea::both()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, add)
        .inner
}

/// The editor (pencil) and preview (monitor) toggles. A toggle that would leave nothing shown is
/// disabled, and the preview's too while there is no preview. Returns true when one changed.
pub fn split_toggles(
    ui: &mut Ui,
    editor_on: &mut bool,
    preview_on: &mut bool,
    preview_present: bool,
) -> bool {
    crate::egui::theme::ensure_icon_font(ui.ctx());
    let glyph = |name: &str, fallback: &'static str| {
        crate::egui::theme::phosphor_glyph(name).unwrap_or(fallback)
    };
    let panes = SplitLayout::panes(*editor_on, *preview_on, preview_present);
    let mut changed = false;
    // Hiding the editor is allowed only while the preview is drawn.
    let editor_enabled = !(panes.editor && !panes.preview);
    if ui
        .add_enabled(
            editor_enabled,
            egui::Button::selectable(panes.editor, glyph("pencil-simple", "\u{270E}")),
        )
        .on_hover_text("Show or hide the editor")
        .clicked()
    {
        *editor_on = !panes.editor;
        changed = true;
    }
    // Hiding the preview is allowed only while the editor is shown too (the editor comes back
    // on its own when the preview goes, so this only needs a preview).
    if ui
        .add_enabled(
            preview_present,
            egui::Button::selectable(*preview_on && preview_present, glyph("monitor", "\u{25A3}")),
        )
        .on_hover_text(if preview_present {
            "Show or hide the preview"
        } else {
            "No preview yet"
        })
        .clicked()
    {
        *preview_on = !*preview_on;
        if !*preview_on {
            *editor_on = true;
        }
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one frame of `width` × `height` and returns what the closure returned.
    fn frame<R>(width: f32, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, height),
            )),
            ..Default::default()
        };
        let mut out = None;
        let mut add = Some(add);
        let mut output = ctx.run_ui(input, |ui| {
            if let Some(add) = add.take() {
                out = Some(add(ui));
            }
        });
        output.textures_delta.clear(); // no painter here
        out.expect("the frame ran")
    }

    /// AC-1, AC-7: two panes side by side, the editor left at the layout's size.
    #[test]
    fn show_split_draws_two_panes_side_by_side() {
        let mut layout = SplitLayout::new(SplitSide::Left).with_size(300.0);
        let (editor, preview) = frame(1000.0, 600.0, |ui| {
            show_split(
                ui,
                Id::new("t"),
                &mut layout,
                Panes {
                    editor: true,
                    preview: true,
                },
                |ui| ui.max_rect(),
                |ui| ui.max_rect(),
            )
        });
        let (editor, preview) = (editor.expect("editor"), preview.expect("preview"));
        assert!(
            editor.max.x <= preview.min.x + 1.0,
            "{editor:?} {preview:?}"
        );
        assert!((editor.width() - 300.0).abs() < 20.0, "{editor:?}");
        assert!(preview.width() > 500.0, "{preview:?}");

        let mut top = SplitLayout::new(SplitSide::Top).with_size(250.0);
        let (editor, preview) = frame(800.0, 800.0, |ui| {
            show_split(
                ui,
                Id::new("t2"),
                &mut top,
                Panes {
                    editor: true,
                    preview: true,
                },
                |ui| ui.max_rect(),
                |ui| ui.max_rect(),
            )
        });
        assert!(editor.expect("editor").max.y <= preview.expect("preview").min.y + 1.0);
    }

    /// AC-3: one pane takes the whole area; the hidden one's closure is not called.
    #[test]
    fn show_split_one_pane_takes_the_area() {
        let mut layout = SplitLayout::default();
        let (editor, preview) = frame(1000.0, 600.0, |ui| {
            show_split(
                ui,
                Id::new("t"),
                &mut layout,
                Panes {
                    editor: false,
                    preview: true,
                },
                |ui| ui.max_rect(),
                |ui| ui.max_rect(),
            )
        });
        assert!(editor.is_none());
        assert!(preview.expect("preview").width() > 900.0);
        let (editor, preview) = frame(1000.0, 600.0, |ui| {
            show_split(
                ui,
                Id::new("t"),
                &mut layout,
                Panes {
                    editor: true,
                    preview: false,
                },
                |ui| ui.max_rect(),
                |_ui: &mut Ui| -> egui::Rect { panic!("hidden pane drawn") },
            )
        });
        assert!(preview.is_none());
        assert!(editor.expect("editor").width() > 900.0);
    }

    /// AC-2: a size larger than the area leaves the preview its minimum; a tiny area keeps the
    /// editor's minimum.
    #[test]
    fn show_split_keeps_minimums() {
        let mut layout = SplitLayout::new(SplitSide::Left).with_size(2000.0);
        let (editor, preview) = frame(800.0, 600.0, |ui| {
            show_split(
                ui,
                Id::new("t"),
                &mut layout,
                Panes {
                    editor: true,
                    preview: true,
                },
                |ui| ui.max_rect(),
                |ui| ui.max_rect(),
            )
        });
        assert!(editor.expect("editor").width() <= 800.0 - MIN_PREVIEW + 20.0);
        assert!(preview.expect("preview").width() >= MIN_PREVIEW - 20.0);
        let mut small = SplitLayout::default();
        let (editor, _) = frame(300.0, 300.0, |ui| {
            show_split(
                ui,
                Id::new("t"),
                &mut small,
                Panes {
                    editor: true,
                    preview: true,
                },
                |ui| ui.max_rect(),
                |ui| ui.max_rect(),
            )
        });
        assert!(editor.expect("editor").width() >= MIN_EDITOR - 20.0);
    }

    /// AC-2: wide editor content does not hold the pane open: it scrolls sideways, and the pane
    /// keeps the narrow size it was given.
    #[test]
    fn show_split_narrow_editor_scrolls_wide_content() {
        let ctx = egui::Context::default();
        let mut layout = SplitLayout::new(SplitSide::Left).with_size(MIN_EDITOR);
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                show_split(
                    ui,
                    Id::new("narrow"),
                    &mut layout,
                    Panes {
                        editor: true,
                        preview: true,
                    },
                    |ui| {
                        ui.add_sized([600.0, 20.0], egui::Label::new("a very wide editor row"));
                    },
                    |ui| ui.label("preview"),
                );
            });
            output.textures_delta.clear();
        }
        let panel =
            egui::containers::panel::PanelState::load(&ctx, Id::new("narrow").with("editor-pane"))
                .expect("panel");
        assert!(panel.size().x < MIN_EDITOR + 20.0, "{:?}", panel.size());
        assert!(layout.size < MIN_EDITOR + 20.0, "{}", layout.size);
    }

    /// AC-3: the toggles never hide both panes.
    #[test]
    fn split_toggles_keep_one_pane() {
        let (mut editor_on, mut preview_on) = (true, true);
        let _ = frame(400.0, 100.0, |ui| {
            split_toggles(ui, &mut editor_on, &mut preview_on, true)
        });
        assert!(editor_on && preview_on);
    }
}
