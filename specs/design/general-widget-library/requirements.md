---
id: GENERAL-WIDGET-LIBRARY-REQUIREMENTS
kind: analysis
title: General-purpose widget library — requirements
workflow: liquers-project
status: draft
area: [lib/egui, lib/ui, web]
created: 2026-12-27
---
# General-purpose widget library: requirements

Written 2026-12-27 from Orest's list. "The library" is the new repository; it has no name yet.
Text marked **Orest** is his request. Everything else is a proposal.

## 1. Purpose and scope

The library fills gaps in egui that Liquers and DPL both meet, for any egui application.

| Element | Orest's wording | Reading used here |
|---|---|---|
| Dock (§4) | dockable windows, windows that can dock and undock | an arrangement of panes that move between docked and floating |
| Tabs (§5) | tabs (?) | a small tab strip, separate from the dock |
| Palette (§6) | palette | a grid of icon buttons, as in DPL; not a command search box, not a colour picker |
| Drum slider (§7) | slider alternative for input of infinite range float and integer numbers | a rolling scale with no ends |
| Check box, radio button (§8) | nicer check-boxes and radio buttons | one consistent family of choice controls |

**Not in scope:** charts, tables, text and code editors, trees, menus, notifications, a theme
engine. §10 lists candidates for later.

## 2. Where each part belongs

Four kinds of part. The first three are the library; the fourth never enters it.

| Mark | Part | May depend on |
|---|---|---|
| **N** neutral | state, arithmetic, layout rules, events; plain data | `serde` (optional); no GUI toolkit |
| **E** egui | drawing, pointer and keyboard input, accessibility | N, `egui` |
| **W** web | DOM or custom elements, CSS, browser input | N |
| **L** Liquers | queries, commands, metadata, stores, UI specs, sessions | N, E, W and Liquers |

| Element | N | E | W | L (stays in Liquers or DPL) |
|---|---|---|---|---|
| Dock | arrangement tree, moves, saved form | drawing, dragging, floating and native windows | in-page panes and floating boxes | pane = UI element handle; layout commands; saving to a store; layout keys such as `weight` |
| Tabs | order, selection, close rules | strip drawing, overflow | strip markup | the `tabs` layout of a `UISpec` |
| Palette | grid placement, modes, groups | button drawing, tooltip | grid markup | query or pipeline per button; building a palette from command hints; icon names (`ph:…`, `-R/…`); theme hues |
| Drum slider | value arithmetic, scale, ticks, snapping | drum drawing, drag, pointer lock | drum drawing, drag, pointer lock | the `gui_info` hint; when to evaluate; MIDI mapping |
| Check box, radio | three states, options with labels | drawing | styled native inputs | enum alternatives from command metadata; accessor binding |

Rules that keep the boundary:

1. **No Liquers word in the public API**: no query, key, command, asset, recipe, session.
2. **The application owns the state.** A widget borrows a value or a plain serializable state and
   reports what changed. The library keeps only short-lived state (hover, drag in progress).
3. **Actions are returned as identifiers**, never run. A palette says "button `wave` was pressed".
4. **Icons and texts come from the application**: an icon is drawn through a callback or given as
   text or an image, and every visible string can be replaced (DPL is bilingual).
5. **Colours come from egui's `Visuals`** by default, with an optional style per widget. Liquers
   already writes its theme into `Visuals` (`liquers_lib::egui::theme::apply_theme`).

## 3. Requirements for every widget

- **G1 Change and commit are separate.** The response tells a value that is still moving
  (`changed`) from a finished one (`committed`: release, Enter, focus loss, a key step). Liquers
  needs this so that a drag does not start one evaluation per step
  ([`LIVE-PREVIEW-STARTS-AN-EVALUATION-PER-SLIDER-STEP`](../../issues/LIVE-PREVIEW-STARTS-AN-EVALUATION-PER-SLIDER-STEP.md)).
- **G2 Undo.** A drag gives one undo step, and Escape during a drag restores the starting value.
- **G3 Keyboard.** Every widget is reachable by Tab, shows its focus, and works without a pointer.
- **G4 Accessibility.** Role, label, value and actions are published through AccessKit (egui) or
  ARIA (web). This is also how `egui_kittest` finds widgets in tests.
- **G5 Dark and light**, several densities, and any scale factor.
- **G6 Touch.** Targets can be enlarged; no function depends on hover alone.
- **G7 Saved state** is versioned plain data, and an unreadable one falls back to a default with a
  report, never a panic.
- **G8 Idle is idle.** A widget requests a repaint only while something moves.
- **G9 wasm32.** The N and E parts compile for the browser; native-only functions are features.
- **G10 Tests and demo.** Each widget has unit tests of its N part, `egui_kittest` interaction
  tests, and a page in one demo application that also runs in the browser.

## 4. Dock

### 4.1 Need

- **Orest:** windows that can dock and undock.
- DPL's project tree should be docked at the left with a draggable divider while other windows stay
  loose beside it (DPL issue `DPL-PROJECT-TREE-IS-NOT-DOCKED`). Its windows also open on top of each
  other (`LIQUERS-EGUI-WINDOWS-OPEN-ON-TOP-OF-EACH-OTHER`).
- Liquers' UI redesign has it as requirement R17: resizable layouts and docking, saved and restored.

### 4.2 What "undock" means

| Level | Behaviour | Proposal |
|---|---|---|
| U1 | the pane becomes a floating window inside the main window | first version |
| U2 | a button moves the pane to its own operating-system window, and back | first version, native only |
| U3 | the pane is dragged out of the main window and becomes a system window during the drag | later; needs access to native window handles that `eframe` does not give |

In the browser U1 is the limit of the first version. A separate browser window is possible but is
a different mechanism.

### 4.3 Requirements

- **D1 (N)** The arrangement is a tree: *split* (horizontal or vertical, two or more children, each
  with a share, a minimum and an optional fixed size), *tab group* (ordered panes, one active),
  *pane*. Beside the tree there is a list of floating windows, each with a position, a size and its
  own tree.
- **D2 (N)** A pane is named by the application with a stable string. The library never owns pane
  content.
- **D3 (N)** Every user action is also a function: dock at an edge or a side of a pane, add to a tab
  group, float, dock back to the previous place, close, activate, resize, reset.
- **D4 (N)** Changes are reported as typed events, and the arrangement can be read and replaced as
  data at any time. Liquers' session owns the layout, so the library's copy must not be the only one.
- **D5 (N)** Per pane: may close, may float, may be docked, allowed sides, minimum size, preferred
  size, title, icon, unsaved mark. One pane or area may be marked as the centre that never closes.
- **D6 (N)** Restoring an arrangement that names an unknown pane keeps its place or drops it, as the
  application chooses, and reports it. A new pane gets a default place.
- **D7 (E)** Dragging a title or a tab shows where it would land before release; Escape cancels.
- **D8 (E)** Floating windows open where they do not cover each other. A window that comes back opens
  where it was. A window outside the visible area is moved into it.
- **D9 (E)** A pane can ask for exactly its content's size, with no resize handle (DPL's palette).
- **D10 (E)** Panes keep their widget state when they move between docked, floating and native windows.
- **D11 (E)** A pane drawing with OpenGL works in all three (DPL's 3D viewport uses `eframe`'s glow
  painter).
- **D12 (E)** Narrow areas: an edge pane can collapse to a labelled rail.
- **D13 (E, W)** Dividers and tab moves work from the keyboard.

A plain resizable split is a dock with moving switched off, so no separate split widget is needed.

**Acceptance.**

- **AC-D1** WHEN a docked pane is dragged by its title to an empty spot and released THEN it floats
  there, and *dock back* returns it to its earlier place with its earlier size.
- **AC-D2** WHEN the arrangement is saved, the application restarted and the arrangement loaded THEN
  docked, floating and native windows, sizes and active tabs are as before.
- **AC-D3** WHEN the application replaces the arrangement from outside during no drag THEN the next
  frame shows it and no change event is sent back.
- **AC-D4** WHEN a pane with an OpenGL drawing is moved to a native window and back THEN it draws in
  each place.

### 4.4 Existing crates

Read from the published sources on 2026-12-27. None was built or run for this document.

| | `egui_dock` 0.23 | `egui_tiles` 0.19 | `egui_dockspace` 0.11.2 |
|---|---|---|---|
| Splits | two children | any number, also grids | any number, also grids |
| Tabs | yes | yes | yes, with overflow and unsaved mark |
| U1 floating inside the window | yes | **no** | yes, with dock back |
| U2 own system window | no | no | yes |
| U3 drag out to a system window | no | no | yes, optional; with `eframe` it needs a patch |
| Core without egui | no | no | yes, `dockspace` |
| Saved form | `serde` | `serde` | versioned document with string keys |
| First release | 2022-08 | 2023-05 | **2026-11-29** |
| Releases since | 45 | 26 | 16 in four weeks |
| egui | 0.38 (0.21 for egui 0.36) | 0.38 (0.17 for egui 0.36) | 0.38 (0.1 for egui 0.37) |

`craft-ui` (egui 0.37, consumed by git revision) also has docking with floating frames; the
[survey of 2026-11-19](../../archive/2026-11-19-egui-craft-suite-survey.md) advises against it as a
foundation.

**Consequence.** An earlier recommendation in this project was `egui_tiles`. It does not fit the
need to undock, because it has no floating windows.

**Proposal: do not write a dock from scratch.** Try `egui_dockspace` first. On paper it covers D1 to
D9 and D12, and its core without egui could serve the web and a terminal too. The risks are its age, the
fast changing API and its size (about 42 500 lines with its core). So:

1. Define the arrangement of D1 to D6 as the library's own small data model, with `egui_dockspace`
   behind it. Applications do not see the crate, so it can be replaced.
2. Spend a short trial on AC-D1 to AC-D4 with DPL's 3D viewport as one of the panes.
3. If it fails, use `egui_dock` (U1 only) behind the same model. Splits with more than two children
   become nested pairs.

### 4.5 Liquers-specific

Pane name = element handle or name; position words `left`, `right`, `above`, `below`, `tab` and the
`weight` key as commands; the arrangement saved with the UI session; a `dock` layout in `UISpec`;
turning events of D4 into session messages (`ui-redesign`, master design §10.9 and §10.10, PR #280).

## 5. Tabs

**Is it needed beside the dock? Proposal: yes, as a small strip.** The dock draws its own tabs, but a
dialog, a settings page or a `UISpec` `tabs` layout needs tabs without docking. In Liquers' egui
frontend that layout cannot switch tabs today
([`UI-SPEC-TABS-CANNOT-BE-SWITCHED`](../../issues/UI-SPEC-TABS-CANNOT-BE-SWITCHED.md)).

- **T1 (N)** State is the order of tab names and the selected one.
- **T2 (N)** Optional per strip: closable, reorderable, an add button. Closing is a request that the
  application may refuse.
- **T3 (E)** Icon, title, unsaved mark, close button, tooltip.
- **T4 (E)** Too many tabs: scroll plus a menu listing all of them. The selected tab is always visible.
- **T5 (E)** Placed at the top, bottom, left or right.
- **T6 (E)** Arrow keys, Home and End move; middle click closes when closable.
- **T7** Same look as the dock's tabs. No dragging out of the strip: that is the dock.

**AC-T1** WHEN a tab is clicked THEN it is selected, its content is shown on the next frame and one
change is reported. **AC-T2** WHEN the strip is too narrow THEN every tab is still reachable by
pointer and by keyboard.

**Liquers-specific:** the `tabs` layout, titles from elements, the selection in saved state.

## 6. Palette

**Starting point: DPL's palette** (`dpl-lib/src/palette.rs`, DPL `specs/reference/PALETTE.md`), which
exists in egui and on the web. Its layout rules are general; its actions are not.

- **P1 (N)** A grid with one fixed dimension; the other grows. Placement as in DPL: explicit cells
  first, then the rest in order; placeholders; an entry may start a new line. A clash is an error
  with the entry's name.
- **P2 (N)** An entry has an identifier, icon, title, description, category, optional background,
  enabled flag and shortcut text.
- **P3 (N)** Modes: *press* (DPL today, reports the identifier), *tool* (one entry stays selected, as
  in a drawing program), *toggle* (each entry on or off).
- **P4 (N)** Named groups with an optional header, which can collapse.
- **P5 (E)** With no icon, the title is fitted into the button. The tooltip shows the title, the
  description and the shortcut.
- **P6 (E)** A category gives a tint. The application supplies the colours.
- **P7 (E)** Two sizing rules: exact size (floating, as in DPL), or refill the columns to the given
  width (docked). In the second, explicit cells become an order.
- **P8 (E)** Arrow keys move in the grid, Enter or Space presses.
- **P9 (E)** An optional search field that filters by title and description.
- **P10 (E), later** Dragging an entry out as a payload; editing the palette by dragging.

**AC-P1** WHEN DPL's built-in palette configuration is given without its queries THEN the library
places its buttons in the same cells as DPL does today. **AC-P2** WHEN a docked palette is made
narrower THEN the buttons flow into fewer columns and none is cut off.

**Liquers-specific:** reading the YAML configuration from a store; `query` and `pipeline` of an
entry; a palette built from command hints
([`COMMANDS-HAVE-NO-TOOL-PALETTE`](../../issues/COMMANDS-HAVE-NO-TOOL-PALETTE.md)); icon names and
theme hues. **DPL-specific:** its categories and the "current recipe".

**Not this element:** a command search box (Ctrl+K). It is a list with search, not a grid (§10).

## 7. Drum slider

### 7.1 Need

- **Orest:** a slider alternative for input of infinite range float and integer numbers.
- An ordinary slider needs a range. In DPL almost every number has one (`FloatSlider(-5, 5, 0.05)` for
  an origin) although larger values are valid, and in Liquers slider ranges are only hints.
- egui's `DragValue` has no range limit but gives no sense of scale, and works through `f64`, which
  cannot hold every 64-bit integer above 2^53.

### 7.2 Behaviour

The widget looks like the edge of a drum seen from the side: a strip of ticks and numbers that rolls
under a fixed mark. The value is at the mark. Ticks are compressed towards the ends, which shows
that the scale continues.

- **S1 (N)** Types: `i64`, `u64` and smaller integers with integer arithmetic; `f64` and `f32`.
  Integers never pass through a float. Results stop at the type's limits instead of wrapping.
- **S2 (N)** The *resolution* is the value of one small tick, from the series 1, 2, 5 × 10ⁿ (whole
  numbers from 1 for integers). Rolling changes the value; the resolution stays until changed.
- **S3 (N)** The user changes the resolution without losing the value: Ctrl and wheel, a drag across
  the roll direction, pinch, or `+` and `-`. The tick numbers show it at once. This is what makes an
  infinite range usable: roll coarsely, then finely.
- **S4 (N)** The starting resolution comes from the application or from the value (about 1/100 of its
  size; the application's default for zero).
- **S5 (N)** Snapping to ticks is on by default and can be held off with a key. A typed value is never
  snapped. Values are computed from the drag's start, so 0.1 added ten times gives 1.0, not
  0.9999999999999999.
- **S6 (N)** Limits, each optional: a *hard* limit stops the drum; a *soft* range is only marked in
  colour and can be passed. The soft range is what Liquers' non-strict slider hint means.
- **S7 (N)** Optional period, for angles: the scale repeats, and the value either wraps or counts
  turns.
- **S8 (N)** Optional logarithmic roll for positive values: each step multiplies.
- **S9 (E, W)** Drag, wheel when focused, arrow keys (one tick), Page Up and Down (ten ticks), Home for
  the default value. Shift is ten times finer.
- **S10 (E, W)** A drag does not end at the screen edge: the pointer is locked or wrapped where the
  platform allows it, and otherwise continues while held at the edge.
- **S11 (E, W)** Double click or Enter opens a text field that accepts any value of the type,
  including `1e-9`. The number is always shown in full beside or on the drum.
- **S12 (E)** Horizontal and vertical; compact (one text line high) and tall.
- **S13 (E)** Coasting after a flick is optional and off by default, because it delays the commit.
- **S14 (N)** `step(n)` moves by ticks from code. A MIDI encoder without end stops maps to it directly.
- **S15 (E, W)** Units, prefix and suffix, and a custom formatter and parser.
- **S16 (N)** NaN and infinity are shown as text; rolling from them starts at the default value.

**Acceptance.**

- **AC-S1** WHEN an `i64` value of 9007199254740993 is rolled by one tick of 1 THEN it is
  9007199254740994.
- **AC-S2** WHEN the user goes from 0 to 1 234.5 by rolling and changing the resolution THEN it takes
  no text entry and at most four drags.
- **AC-S3** WHEN a soft range is −1 to 1 and the drum is rolled past 1 THEN the value is 1.1 and the
  drum shows it is outside.
- **AC-S4** WHEN a drag passes 50 ticks THEN `changed` is reported as it moves and `committed` once.
- **AC-S5** WHEN the value is changed from outside while the drum is idle THEN the drum shows it and
  reports nothing.

### 7.3 Existing widgets

No egui crate with this behaviour was found in a web search on 2026-12-27. `egui_knob` and the knob
of `egui-elegance` take a range. The nearest find is a `thumbwheel` in the crate `mkgraphic`, which
is not an egui widget and was not examined. **Proposal: write it.** It is the most original part of
the library and the best first widget, because it depends on nothing else here.

### 7.4 Liquers-specific

A new way to ask for it in command metadata (a `gui_info` variant with resolution, soft range and
period, which changes the macro, the registry and the web editor); choosing it for number arguments
without a range; waiting for `committed`, or a delay, before a preview; MIDI mapping.

## 8. Check boxes and radio buttons

**Orest:** nicer check boxes and radio buttons. "Nicer" is not defined yet (§11, question 5). The
reading here: larger and calmer shapes, a clear selected state, the whole row clickable, no jump in
size, and labels that explain.

| Control | For | Exists in DPL or Liquers as |
|---|---|---|
| Check box | yes or no, and a third "mixed" state | `Checkbox` |
| Switch | a setting that acts at once | — |
| Radio group | one of a few, listed vertically or horizontally | `VerticalRadioEnum`, `RadioBoolean` |
| Segmented buttons | one of 2 to 5 short words or icons in a row | `HorizontalRadioEnum`: `x`, `y`, `z`; `none`, `flat`, `round` |
| Radio cards | one of a few with an icon and a description | — |

- **C1 (N)** An option has a value, a label, and optionally an icon, a description and a disabled
  flag. Value and label are separate, which DPL needs for translation
  (`LIQUERS-ENUM-ALTERNATIVES-HAVE-NO-LABELS`).
- **C2 (N)** A value that is none of the options is shown as such and is not changed until the user
  picks.
- **C3 (E)** The label is part of the click area. Selected and unselected have the same size.
- **C4 (E)** A selected state differs in shape as well as in colour.
- **C5 (E)** Segmented buttons that do not fit wrap or become a drop-down list.
- **C6 (E)** Arrow keys move within a group, Space toggles; a group is one Tab stop.
- **C7 (E)** Optional short animation, off when the user asks for reduced motion.

**AC-C1** WHEN a radio group is used with the keyboard only THEN every option can be chosen.
**AC-C2** WHEN the theme switches between dark and light THEN selected, focused, disabled and mixed
states can be told apart in both.

**Existing:** `egui-elegance` 0.22 (egui 0.38) has a check box with a mixed state, a switch and
segmented controls. It brings its own theme, which would compete with the application's. **Proposal:**
write ours on `Visuals` (they are small) and use it as a visual reference.

**Web-specific:** native `<input>` elements with CSS, no custom drawing. Liquers' web editor shows
radio hints as a drop-down list today (DPL issue `LIQUERS-WEB-EDITOR-SHOWS-RADIO-ENUMS-AS-SELECT`).
**Liquers-specific:** options from enum alternatives; which control a `gui_info` hint selects.

## 9. Repository

| Question | Proposal |
|---|---|
| Crates | one neutral crate and one egui crate, with a feature per widget; the dock in its own crate, because of its dependency |
| Web | the neutral crate compiles to wasm and is used by Liquers' web frontend; the browser parts are written after the egui ones prove the behaviour |
| egui version | one version at a time, the current one |
| Consequence | Liquers and DPL are on egui 0.36, the current version is 0.38.1; `egui_dockspace` needs 0.38. Both must upgrade before they can use the library ([`EGUI-PINNED-AT-0-36`](../../issues/EGUI-PINNED-AT-0-36.md)) |
| Rust | 1.95, required by egui 0.36 to 0.38 |
| Rules carried over from Liquers | no `unwrap` in library code, nothing printed to stdout, module documentation with examples |

**Order:** 1. drum slider; 2. check boxes and radio buttons; 3. dock trial (§4.4), at the same time as
the egui upgrade of Liquers and DPL; 4. palette, moved out of DPL; 5. tabs; 6. web parts. The first
two need no other crate and set the common style. If docking is more urgent, the trial goes first.

**Done when** DPL uses the dock, the palette and the drum slider from the library with no copy of its
own, and Liquers' egui frontend adds only the L parts of §2.

## 10. Candidates for later

Seen in Liquers or DPL, not asked for: command search box, notifications, status bar, knob and 2D pad
(MIDI), context menu with disabled reasons, property grid (label, control, reset), modal windows with
levels, tree with lazy loading, collapsing toolbar. A candidate enters when two applications need it.

## 11. Open questions

1. **Undocking:** are floating windows inside the main window plus a button for a separate system
   window (U1 and U2) enough at first, without dragging out of the main window (U3)?
2. **Docking crate:** may the library depend on the four-week-old `egui_dockspace` if the trial
   succeeds, hidden behind our own model?
3. **Web:** should the library contain browser widgets, or only the neutral logic, with the browser
   drawing staying in Liquers?
4. **Palette:** is the reading right (a grid of tool buttons as in DPL)?
5. **Check boxes and radio buttons:** what is wrong with egui's: size, look, contrast, the missing
   labels? A picture of something you like would settle it.
6. **Licence:** Liquers and DPL are AGPL-3.0-or-later. The egui crates named here are MIT or Apache-2.0.
   Which should the library have? MIT or Apache-2.0 suits general use. The palette code from DPL
   would then be released under it too.
7. **Name** of the repository.
