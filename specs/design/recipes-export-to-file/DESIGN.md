---
id: RECIPES-EXPORT-TO-FILE
kind: design
title: Save as and Export in the recipes editor choose the file with a file dialog
form: compact
workflow: liquers-project
status: in_review
phase: high-level
area: [lib/egui, lib/ui]
issues: [RECIPES-EDITOR-SAVE-AS-HAS-NO-FILE-DIALOG, WEB-RECIPES-EDITOR-CANNOT-DOWNLOAD]
affects_docs: [reference/UI_INTERFACE_FSD.md]
created: 2026-12-12
---
# Save as and Export in the recipes editor choose the file with a file dialog

The recipes editor's row menu (design `recipes-editor`, AC-19) has Save as and Export as
`<format>`. On the desktop both ask for a path in a small egui window with one text field, which
reads like a store key and offers no folder browsing; in a browser both are disabled. This design
gives egui a native save dialog and the browser a download.

- **2026-12-12** Phase 1 from Orest's request in the DPL thread "Export tree items to a file": "The
  export button in the tree item menu should export to a file, not to a store. It should thus use
  an egui file dialogue to export the value." DPL's project tree is Liquers' `RecipesElement`, so
  the change is made here and DPL re-pins.
- **2026-12-12 18:41** Orest: the web version includes the download (open question 1: both now),
  as a link to download, e.g. a data URL, generated only after the item is picked (AC-5, AC-7).

## Phase 1: High-Level Design

### Purpose

A user exports or saves a recipe's value to a file they pick the way every desktop program lets
them: a native Save dialog with folders, a suggested name and an overwrite check. In a browser the
same items download the file. Nothing is written to the store either way.

### Problem Example

DPL's project `p` has a node `wave.obj` (`-R/projects/p/wave.obj`, a `dpl.Mesh`). The user
right-clicks its row in the project tree and picks **Export as stl…**.
**Today (egui)** a window "Export projects/p/wave.obj as stl" with a text field `wave.stl` opens;
Save writes `wave.stl` relative to the process's working directory, wherever that is, and the
outcome appears as the panel's notice. There is no way to browse to a folder.
**Today (web)** the item is greyed out: "Saving files is not available here".
**Wanted (egui)** the operating system's Save dialog opens, titled "Export wave.obj as stl",
suggesting `wave.stl`, filtered to `*.stl`; the user picks `~/prints/wave.stl` and the notice says
"Saved 48213 bytes to /home/u/prints/wave.stl". Cancel writes nothing and shows no notice.
**Wanted (web)** picking the item serializes the value and shows a link "Download wave.stl" (a
`data:` URL); clicking it saves the file.

### Scope and Acceptance Criteria

- **AC-1** Export opens a native Save dialog (egui, native)
  WHEN Export as `<format>` is picked on a row whose file is `f` and the file dialog is available
  THEN a native Save dialog opens without blocking egui's frame, suggesting the name of `f` with
  the extension `<format>` and filtering on that extension; choosing a path writes the value
  serialized as `<format>` there (as `AppMessage::SaveAs` does today) and the notice reports it.
- **AC-2** Save as opens the same dialog
  WHEN Save as is picked on the row of `f`
  THEN the dialog suggests the name of `f` and the value is written in its own data format.
- **AC-3** Cancel writes nothing
  WHEN the dialog is cancelled or closed
  THEN no file is written, no message is sent and the notice does not change.
- **AC-4** Without the dialog the typed path stays
  WHEN liquers-lib is built without the file-dialog feature
  THEN Save as and Export ask for the path in the egui window as today.
- **AC-5** The browser offers a download link
  WHEN Save as or Export as `<format>` is picked in the web recipes panel
  THEN the items are enabled; only then is the value evaluated and serialized (as on the desktop)
  and the panel shows a link "Download `<name>`" whose `href` is a `data:` URL of the bytes and
  whose `download` attribute is the suggested name; clicking it saves the file. No link or URL
  exists before the item is picked. A failure (evaluation, serialization) shows as the panel's
  notice instead of the link.
- **AC-7** The download link is replaced, not accumulated
  WHEN another Save as or Export is picked in the same panel, or the notice is dismissed
  THEN the previous link disappears (one link at a time).
- **AC-6** Liquers' egui build does not gain a system library
  WHEN liquers-lib is built with the file-dialog feature on Linux
  THEN it needs no GTK or other system development package (the dialog talks to the XDG desktop
  portal over a runtime-loaded libdbus, falling back to `zenity`); wasm32 builds do not compile it.

Out of scope: an Open dialog, choosing the format inside the dialog, Save as / Export from places
other than the recipes panel (the query console's own save), and what a Tauri webview does with a
download (a host concern; DPL checks it).

### Language Integration

Not a new language feature: a UI element's menu in Rust's egui and web renderings. Python and
JavaScript: not needed, neither binds the recipes panel's menu. No change to
`LANGUAGE-INTEGRATION_GUIDE.md`.

### Documentation Intent

- API docs: `liquers-lib/src/egui/recipes.rs` and `liquers-lib/src/ui/web/recipes.rs` module docs
  (Save as / Export behaviour); `liquers-lib/src/ui/message.rs` doc of `AppMessage::SaveAs`.
- User guides: `docs/guides/_shared/ui-editors.md` (the menu paragraph), shared by the three
  guides; no other chapter.
- Reference: `specs/reference/UI_INTERFACE_FSD.md` (the recipes panel's menu and "Save as is
  native only").

### Open Questions

1. ~~Should the browser download be in this design?~~ Answered (Orest, 18:41): yes, as a link
   with a `data:` URL made when the item is picked (AC-5, AC-7).
2. Feature name and default: a new optional feature `file-dialog` (needs `egui`) in liquers-lib's
   `default`, which DPL turns on (it builds with `default-features = false`)? *Recommended: yes;
   the issue proposed `egui-file-dialog`, but the feature name need not repeat `egui`.*
3. When neither the portal nor `zenity` is available, `rfd` returns the same "nothing chosen" as
   Cancel. Accept that (nothing happens, a warning on stderr), or fall back to the typed path
   window? *Recommended: accept; desktops ship the portal, and a detection heuristic would be
   fragile.*
