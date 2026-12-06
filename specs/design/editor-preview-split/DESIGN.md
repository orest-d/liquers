---
id: EDITOR-PREVIEW-SPLIT
kind: design
title: An editor and its value preview separated by a draggable boundary, each side toggleable
form: compact
workflow: liquers-project
status: complete
area: [lib/ui, lib/egui]
issues: [EDITOR-AND-PREVIEW-CANNOT-BE-RESIZED-OR-HIDDEN]
gh_pr: [295]
affects_docs: [reference/UI_INTERFACE_FSD.md]
created: 2026-12-06
---
# An editor and its value preview separated by a draggable boundary, each side toggleable

Wherever a query editor is shown together with the value it previews, the two get one shared
layout: two panes with a boundary the user drags, and a toggle for each pane that shows or hides
it, as egui's resizable panels do. Size and visibility are kept with the element.

- **2026-12-06** Phase 1 from Orest's request: "The recipe-action editor when displayed with a
  viewer/value preview, they should be separated by a sliding boundary and toggle-able (as egui
  panels)." Checked where an editor and a value are drawn together today: the standalone
  editor's own preview (stacked below, no boundary, nothing to hide), the query console (editor
  in a resizable right `egui::Panel` toggled by the pencil, value side always shown, browser
  column fixed at 340 px). The recipe form windows have no preview at all
  (`ui/recipes/form.rs` drops `EditorEffect::Preview`); see open question 3.
- **2026-12-06 18:50** Orest: `proceed`. Phase 1 approved with the recommended answers (see
  Decisions); Phase 2 written.
- **2026-12-06 20:01** Orest: `proceed all`. Pre-approved after Phase 2 on 2026-12-06; Phases 3
  and 4 written, decision log: none needing a decision.
- **2026-12-06 20:30** Implemented, tested and documented (Phase 5).
- **2026-12-06 20:41** Orest: "complete and merge". Design complete; issue closed.
- **2026-12-06 21:45** Orest: the editor side should shrink further, with a horizontal
  scrollbar. `MIN_EDITOR` lowered from 220 to 80 (egui and CSS); the pane's content already
  scrolls both ways (`show_split_narrow_editor_scrolls_wide_content`).

## Phase 1: High-Level Design

### Purpose

One reusable split layout (egui, and its browser counterpart) for "editor + value", used by
`EditorElement` and `QueryConsoleElement`, and public so a host that composes an editor with its
own viewer (the DPL workbench: `EditorElement` + mesh viewport) can use it too.

### Problem Example

`-R-key/reports/recipes.yaml/-/ns-acc/accessor/recipe-0/query/ns-lui/query_editor-preview`
opens a query editor in Live preview on a recipe whose result is a 2 000-row table.

- **Today:** each edit shows the preview table *under* the editor, as tall as the table. In
  Advanced mode with five cards the preview starts below the window's bottom edge; the user
  scrolls between the field they edit and the result. Neither part can be hidden or shrunk.
- **Wanted:** the editor and the preview sit side by side with a boundary between them; dragging
  it gives the table more room; a toggle hides the editor to look at the full table, another
  hides the preview to edit with the whole width; the element remembers both.

### Scope and Acceptance Criteria

- **AC-1** Standalone editor: editor and preview split (the problem example)
  WHEN an `EditorElement` that follows no view shows a preview (egui)
  THEN the editor and the preview are two panes separated by a draggable boundary, each scrolling
  on its own, instead of the preview stacked below the editor.
- **AC-2** Dragging resizes and is clamped
  WHEN the user drags the boundary
  THEN the panes are resized, neither below a minimum size; a window too small for both minimums
  keeps the editor's minimum and gives the rest to the preview.
- **AC-3** Each side toggleable
  WHEN the user turns a pane's toggle off
  THEN that pane is hidden and the other takes the whole area; turning it on restores the
  previous size. The last visible pane cannot be hidden (its toggle is disabled).
- **AC-4** Query console uses the same layout
  WHEN the query console shows its editor (the pencil)
  THEN editor and value are the same split as AC-1 to AC-3, the value side gaining a toggle; with
  the pencil off the console looks as it does today.
- **AC-5** Kept with the element
  WHEN an element whose sizes or visibility were changed is serialized and loaded again
  THEN it keeps them; an element saved before this change loads with both panes shown and the
  default size.
- **AC-6** Browser
  WHEN the same elements are rendered in the browser
  THEN the panes and toggles are there, the boundary can be dragged, and the size survives the
  next re-render (the element learns it through a UI event).
- **AC-7** Reusable by a host
  WHEN Rust code draws an editor next to a viewer of its own (egui)
  THEN it can use the same split widget, with its state stored wherever the host likes.
- **AC-8** No preview yet
  WHEN a standalone editor in Live preview has no preview to show (nothing edited yet, or the
  preview ended after ✓ or Revert)
  THEN the editor takes the whole area and the preview pane comes back with the next preview, at
  its kept size (see open question 2).

Out of scope: a preview in the recipe form windows (open question 3); a `split` layout in UI
specs (open question 4); the DPL workbench itself (it can adopt AC-7 in its own repository).

### Language Integration

Not a new capability in `LANGUAGE-INTEGRATION_GUIDE.md`'s sense: a layout of existing Rust UI
elements. Guide unchanged. Python (`liquers-py`): **not needed**, it builds UI models but draws
nothing. JavaScript (`liquers-web`): **in scope** only as far as the browser renderer of these
elements is concerned (AC-6): markup and CSS in `liquers-lib/src/ui/web/`, plus the drag handling
in the browser runtime; no new binding or type stub.

### Documentation Intent

- Reference: `reference/UI_INTERFACE_FSD.md` §Editors (the split, toggles, what is saved).
- API docs: `liquers-lib/src/ui/editor/mod.rs`, `liquers-lib/src/ui/widgets/query_console_element.rs`
  and the module of the new egui split widget (an executed example).
- User guides: `docs/guides/_shared/ui-editors.md` (one paragraph, included by chapter 11 of all
  three guides).

### Decisions

Approved 2026-12-06 with the recommended answer to every open question below.

### Open Questions

Answered at the gate (recommended answer first, rejected alternative after the dash):
1. Arrangement: side by side, editor left, `side` setting in Rust — keep each element's place.
2. No preview yet: no preview pane until one comes — a placeholder so the boundary never jumps.
3. Recipe windows: later (`RECIPE-FORM-HAS-NO-PREVIEW`) — add their preview here (`L`).
4. UI specs: later (`LAYOUT-SPEC-HAS-NO-SPLIT`) — a `split` layout now.
5. Toggles: pencil and eye in the toolbar — a thin clickable edge for a collapsed pane.
6. Command arguments: none — `lui/query_editor` arguments for side and visibility.

## Phase 2: Architecture

### Solution

One renderer-neutral layout value, `SplitLayout` (which side the editor is on and its size in
points), saved with each element; one egui function that draws two panes with it on top of
`egui::Panel` (resizable, inside the element's `Ui`); one HTML function and a pointer listener in
the browser driver for the same layout. Which panes are shown stays with the element, because the
two elements already differ there: the console's editor is its existing `show_parameters`
(closed by default, saved since `query-update-modes`), the standalone editor's is new (open by
default). `SplitLayout::panes` turns the element's two flags and "is there a preview" into what
is drawn, so the "never both hidden" rule (AC-3) and AC-8 live in one place.

Rejected:
- `egui_tiles` / `egui_dock`: a new dependency for two panes, and no browser counterpart.
- A splitter drawn by hand: `egui::Panel` already gives the drag handle, cursor, clamping and
  separator line; its size lives in egui memory, which we seed from and copy back to the element.
- A fraction instead of a size: egui panels and CSS `flex-basis` both work in points/pixels, and
  a fixed editor width is what a user expects when the window grows.

Known-issue preflight (none blocks, none must go first):
- `WEB-QUERY-EDITOR-LIVE-PREVIEW` (design in implementation, not started in code) also edits the
  console's `render_web`; whichever lands second rebases a few lines.
- `PREVIEW-IS-FRAMED-ONLY-IN-THE-QUERY-CONSOLE`, `EDITOR-HAS-NO-KEY-TO-DISCARD-A-PREVIEW`: same
  elements, independent behaviour; untouched.
- `RECIPE-FORM-HAS-NO-PREVIEW`, `LAYOUT-SPEC-HAS-NO-SPLIT` (filed here) build on this design.
  `UI-SPEC-LAYOUT-LOGS-EVERY-FRAME` filed in passing (a horizontal UI-spec layout prints two
  `eprintln!` lines per frame), unrelated.

Command namespaces: none changed (`lui` commands keep their signatures; Q6).

### Changes

**New `liquers-lib/src/ui/split.rs`** (every configuration; `pub mod split` in `ui/mod.rs`):

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitSide { #[default] Left, Right, Top, Bottom }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitLayout { pub side: SplitSide, pub size: f32 }   // Default: Left, 340.0

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panes { pub editor: bool, pub preview: bool }

pub const SPLIT_EVENT: &str = "lq:split";          // field "size": the dragged size, as text
pub const MIN_EDITOR: f32 = 80.0;
pub const MIN_PREVIEW: f32 = 160.0;

impl SplitLayout {
    pub fn new(side: SplitSide) -> Self;
    pub fn with_size(self, size: f32) -> Self;        // clamped to >= MIN_EDITOR
    /// The panes to draw: the preview only when present and wanted; the editor whenever the
    /// preview is not drawn (AC-3, AC-8).
    pub fn panes(editor_on: bool, preview_on: bool, preview_present: bool) -> Panes;
    /// A `SPLIT_EVENT` with a numeric `size` field sets the size; false for any other event.
    pub fn on_event(&mut self, event: &UIEvent) -> bool;
}
```

**New `liquers-lib/src/egui/split.rs`** (feature `egui`):

```rust
/// Draws the editor pane as an `egui::Panel` on `layout.side` (resizable, default size
/// `layout.size`, range MIN_EDITOR ..= available - MIN_PREVIEW) and the preview in the rest,
/// each in its own ScrollArea; copies the dragged size back into `layout`. A pane not in
/// `panes` is not drawn and its closure not called; the other gets the whole area.
pub fn show_split<A, B>(ui: &mut egui::Ui, id: egui::Id, layout: &mut SplitLayout, panes: Panes,
    editor: impl FnOnce(&mut egui::Ui) -> A, preview: impl FnOnce(&mut egui::Ui) -> B,
) -> (Option<A>, Option<B>);

/// The pencil (editor) and eye (preview) toggles; a toggle that would hide the last pane is
/// disabled, the eye too while there is no preview. Returns true when one changed.
pub fn split_toggles(ui: &mut egui::Ui, editor_on: &mut bool, preview_on: &mut bool,
    preview_present: bool) -> bool;
```

**New `liquers-lib/src/ui/web/split.rs`** (feature `webui`): `split_html(layout, panes,
editor_html, preview_html) -> String` — `<div class="lq-split lq-split-<side>"
style="--lq-split-size:<n>px">` holding the editor pane, a `.lq-split-handle` and the preview
pane (only the panes in `panes`); `split_toggles_html(editor_on, preview_on, preview_present,
editor_event, preview_event) -> String`. CSS beside the editor's in `ui/web/editor.rs`: flex row
(column for top/bottom), editor `flex:0 0 var(--lq-split-size)`, preview `flex:1;min-width:0`,
handle 6 px with `cursor:col-resize` / `row-resize`; `.lq-qc-editor`'s fixed 340 px goes.

**Browser driver `liquers-lib/src/ui/web/app.rs`** (`browser` module, wasm): `pointerdown` on a
`.lq-split-handle` starts a drag (pointer capture); `pointermove` sets `--lq-split-size` on its
`.lq-split` directly (no re-render while dragging); `pointerup` sends `UIEvent` `SPLIT_EVENT`
with field `size` to the nearest element handle, like `send_field_event`. `liquers-web`'s
`mountUI` uses this driver unchanged.

**`EditorElement`** (`ui/editor/element.rs`): new saved fields `#[serde(default)] split:
SplitLayout`, `#[serde(default)] editor_hidden: bool`, `#[serde(default)] preview_hidden: bool`;
builders `with_split(SplitLayout)`, getters/setters `split()`, `set_split`, `editor_shown`,
`set_editor_shown`, `preview_shown`, `set_preview_shown`. `show_in_egui`: a thin strip with
`split_toggles`, then `show_split` with the editor (today's `show_editor` call) and the framed
preview (today's frame) as the two closures; `preview_present` is
`display.is_preview()`. `render_web`: `split_toggles_html` + `split_html` over today's two HTML
parts. `update`: `SPLIT_EVENT` → `split.on_event`; `lq:split-editor` / `lq:split-preview` flip
the flags. An editor that follows a view has no own preview, so it draws only the editor, as now.

**`QueryConsoleElement`** (`ui/widgets/query_console_element.rs`): new saved fields
`#[serde(default)] split: SplitLayout`, `#[serde(default)] value_hidden: bool`; the editor pane
is `show_parameters` as today, the value pane `!value_hidden` (always present). The toolbar's
pencil stays; an eye toggle `qc:value` is added (egui and web). `show_in_egui` replaces its
`egui::Panel::right` block with `show_split` (editor left by default, Q1); `render_web` replaces
`lq-qc-body` with `split_html`. With the pencil off the layout is one pane, as today (AC-4).

Errors: none new; a malformed `size` field is ignored (`on_event` returns false). Everything is
synchronous UI code. No `ExtValue`, command, registry or `#[cfg]` change beyond the new modules'
feature gates.

Documents: `reference/UI_INTERFACE_FSD.md` §Editors (the split, toggles, saved fields, the
`lq:split` event), `docs/guides/_shared/ui-editors.md` (one paragraph). Module docs: new
`ui/split.rs`, `egui/split.rs`, `ui/web/split.rs`; changed `ui/editor/mod.rs` (the element's
layout), `ui/widgets/query_console_element.rs`, `ui/web/app.rs` (the drag listener).

### Risks

- **egui panel inside a window:** a `Panel` drawn inside an auto-sizing `Window` can make the
  window grow with the panel; the console already does this, so the same behaviour, but the
  standalone editor is new there. Mitigation: the preview pane takes `available_width`, and
  `show_split` sets the outer `Ui`'s minimum width to the two minimums; checked by a screenshot.
- **Panel memory vs saved size:** egui keeps the panel width in its memory by id; the element's
  size seeds `default_size` only on the first frame. Copying back after every frame keeps the
  two in step; a loaded element with a different id starts from its saved size.
- Tests likely to change: the console's `render_web` tests that look for `lq-qc-editor` /
  `lq-qc-body` (they move to `lq-split`), and editor element HTML tests that check the preview
  markup. Compatibility: older saved elements load with defaults (AC-5); the console's editor
  moves from right to left (Q1, approved).
- Certainty: high for egui (existing pattern), medium for the browser drag (new listener).

## Phase 3: Examples and Tests

### Examples

Rust host (AC-7), egui:

```rust
use liquers_lib::ui::split::{SplitLayout, SplitSide};
let mut layout = SplitLayout::new(SplitSide::Left).with_size(300.0);
let (mut editor_on, mut preview_on) = (true, true);
liquers_lib::egui::split::split_toggles(ui, &mut editor_on, &mut preview_on, true);
let panes = SplitLayout::panes(editor_on, preview_on, true);
liquers_lib::egui::split::show_split(ui, ui.id().with("ws"), &mut layout, panes,
    |ui| ui.label("editor"), |ui| ui.label("viewer"));
```

An element: `EditorElement::new(..).with_split(SplitLayout::new(SplitSide::Top))` puts the editor
above its preview. Saved YAML of an element gains `split: {side: left, size: 340.0}` and
`editor_hidden` / `preview_hidden` (console: `value_hidden`); a save without them loads the
defaults. Browser: releasing a drag sends `lq:split` with field `size=412`.

Edge cases: a size below `MIN_EDITOR` (from a hand-edited save or event) is clamped; a non-number
`size` is ignored; hiding the editor while no preview is present still draws the editor (AC-8);
a followed editor (`with_follow`) has no own preview and draws one pane.

### Tests

`cargo test -p liquers-lib --lib split` and `cargo test -p liquers-lib --lib editor console`:

- `ui::split::tests::panes_never_hides_both` — AC-3, AC-8
- `ui::split::tests::split_event_sets_and_clamps_size` — AC-2, AC-6
- `ui::split::tests::layout_serde_defaults` — AC-5
- `egui::split::tests::show_split_draws_two_panes_side_by_side` — AC-1, AC-7
- `egui::split::tests::show_split_one_pane_takes_the_area` — AC-3
- `egui::split::tests::show_split_keeps_minimums` — AC-2
- `ui::web::split::tests::split_html_orders_panes_by_side` — AC-6
- `ui::editor::tests::editor_split_toggles_and_round_trip` — AC-3, AC-5
- `ui::editor::tests::editor_web_split_markup` — AC-1, AC-6
- `ui::editor::tests::editor_without_preview_draws_editor_only` — AC-8
- `ui::widgets::query_console_element::tests::console_value_toggle_uses_split` — AC-4
- `ui::widgets::query_console_element::tests::console_old_save_loads_defaults` — AC-5

The browser drag listener (wasm only) cannot run natively: its event path is `on_event`
(tested above), and it is compiled by the wasm32 rows of `scripts/check-build-matrix.sh`.

## Phase 4: Implementation Plan

### Steps

- [x] 1. `ui/split.rs` (new) — `SplitSide`, `SplitLayout`, `Panes`, constants, `on_event`; `pub mod split` — `cargo test -p liquers-lib --lib split`
- [x] 2. `egui/split.rs` (new) — `show_split`, `split_toggles` — same command
- [x] 3. `ui/web/split.rs` (new) + CSS in `ui/web/editor.rs` — `split_html`, `split_toggles_html` — same command
- [x] 4. `ui/editor/element.rs` `EditorElement` — fields, builders, `show_in_egui`, `render_web`, `update` events — `cargo test -p liquers-lib --lib editor`
- [x] 5. `ui/widgets/query_console_element.rs` — fields, eye toggle `qc:value`, `show_split` / `split_html` — `cargo test -p liquers-lib --lib query_console`
- [x] 6. `ui/web/app.rs` browser module — pointer drag listener sending `lq:split` — `cargo check -p liquers-lib --target wasm32-unknown-unknown --no-default-features --features webui`
- [x] 7. Docs: `UI_INTERFACE_FSD.md` §Editors, `_shared/ui-editors.md`, module docs — `python3 scripts/check_api_docs.py <files>`, `cargo run -p liquers-docs -- check`

Rollback: revert commit 18adef5 (steps 1-7 landed together) and its follow-up.
Steps 1-7: commit 18adef5.

### Validation

`cargo test -p liquers-lib --lib --tests`; `bash scripts/check-build-matrix.sh` (new `#[cfg]`
modules); a screenshot of the console and the standalone editor (`examples/` egui app, headless
where possible); `python3 scripts/docs_index.py --check`.

## Phase 5: Documentation

### Built versus approved

Built as approved (AC-1 to AC-8), with these differences:

- **The value toggle is a `monitor` icon, not an eye.** The eye is already the Live preview
  mode's icon in the same toolbar; a second eye meaning something else would mislead.
- **Toggles of the standalone editor** appear only while it has a preview of its own (with none,
  there is one pane and nothing to toggle, AC-8), in a strip above the panes; the console's are
  in its toolbar beside the pencil.
- **Console rules:** hiding the value opens the editor; closing the editor shows the value, so
  the console never shows nothing. Its saved fields are `split` and `value_hidden`; the editor's
  `split`, `editor_hidden`, `preview_hidden` (both omitted from a save while false).
- **Browser:** the console's fixed 340 px editor column is gone; the editor is now on the left in
  both renderers (Q1). The drag listener is compiled for wasm32 but not driven by a browser test:
  filed `WEB-SPLIT-DRAG-HAS-NO-BROWSER-TEST`.
- **egui:** proved by headless egui tests (`egui::split::tests`, `editor_egui_draws_split`), no
  screenshot; browser screenshots of the SSR markup are in the project files
  (`editor-preview-split/console.png`, `console-value-hidden.png`, `editor.png`).

### Tests

`cargo test -p liquers-lib --lib --tests` (default features) and
`cargo test -p liquers-lib --lib --features webui ui::` pass; `cargo check -p liquers-lib` with
`--no-default-features` alone, with `egui`, with `webui`, and for `wasm32-unknown-unknown` with
`webui` is clean. The tests of Phase 3 exist under the names listed there, plus
`egui::split::tests::split_toggles_keep_one_pane`,
`ui::web::split::tests::split_toggles_html_disables_the_last_pane` (AC-3) and
`ui::editor::tests::editor_egui_draws_split` (AC-1).

### Documents

- `reference/UI_INTERFACE_FSD.md` §Editors: new paragraph "Editor and preview panes"; History row.
- `docs/guides/_shared/ui-editors.md`: one paragraph (chapter 11 of the three guides).
- Module docs: new `ui/split.rs`, `egui/split.rs`, `ui/web/split.rs`; updated `ui/editor/mod.rs`
  and `ui/widgets/query_console_element.rs` (`check_api_docs.py` clean).

### Issues

- `EDITOR-AND-PREVIEW-CANNOT-BE-RESIZED-OR-HIDDEN`: resolved by this design; `closed`.
- Filed: `RECIPE-FORM-HAS-NO-PREVIEW` (Q3), `LAYOUT-SPEC-HAS-NO-SPLIT` (Q4),
  `UI-SPEC-LAYOUT-LOGS-EVERY-FRAME` (seen in passing), `WEB-SPLIT-DRAG-HAS-NO-BROWSER-TEST`.

### Language integration

Python: not needed, as decided. JavaScript: shipped in the browser renderer and driver of
`liquers-lib` (`webui`), which `liquers-web`'s `mountUI` uses unchanged; no binding or stub
changed, so the conformance matrix is unchanged.
