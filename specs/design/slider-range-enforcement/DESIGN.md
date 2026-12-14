---
id: SLIDER-RANGE-ENFORCEMENT
kind: design
title: Slider ranges are editor hints that accept out-of-range values unless strict
form: compact
workflow: liquers-project
status: complete
gh_pr: [300]
readiness: ready
autofix: eligible
area: [core/commands, macro, lib/ui]
issues: [SLIDERS-CANNOT-SHOW-OR-ENTER-OUT-OF-RANGE-VALUES]
affects_docs: [specs/reference/REGISTER_COMMAND_FSD.md, specs/reference/COMMAND_DECLARATION.md]
created: 2026-12-14
---
# Slider ranges are editor hints that accept out-of-range values unless strict

Requested by the maintainer on 2026-12-14: "The sliders should (by default) allow values out of
the slider range. Check if there is an option to enforce the range or make it optional in CMR."
Phases 1-4 are written and every decision is taken (§Decisions): the range of a GUI hint is
interpreted by the GUI only, never by the planner; an optional `strict` flag, off by default,
makes the editor clamp what the user enters. A range the planner checks belongs on the argument
*type* and is filed separately as `ARGUMENT-TYPES-HAVE-NO-VALUE-RANGE`.

Implemented in PR #300 together with the design, on the maintainer's request ("proceed all",
2026-12-14). The editor tests are in `liquers-lib/src/ui/web/editor.rs` (both the markup and the
event decoding of AC-3), not in `view.rs` as Phase 3 first planned. Phase 5: the two reference
documents of `affects_docs` are updated; no user-guide chapter describes the slider syntax.

## Findings: what exists today

- **No option to keep entries in range exists.** `ArgumentGUIInfo::IntegerRange { min, max }`,
  `IntegerSlider { min, max, step }` and `FloatSlider { min, max, step }`
  (`liquers-core/src/command_metadata.rs`) carry no flag, the `register_command!` DSL
  (`liquers-macro/src/registration.rs`) parses exactly two or three numbers, and nothing in
  `liquers-core` reads the bounds: `plan.rs` parses an integer or float parameter without looking
  at `gui_info`, and `ArgumentInfo::check` does not compare a default with the range.
- **So the core already passes out-of-range values to the command**, which is correct and stays;
  only the editors clamp:
  - egui 0.36's `Slider` defaults to `SliderClamping::Always` (`egui-0.36.2/src/widgets/slider.rs`):
    `get_value` clamps, so an existing out-of-range value is *drawn* as the nearest bound while the
    query keeps the real number (no change is marked, so nothing is committed). The number box
    beside the slider refuses out-of-range typing. The `step` is ignored (`..` in the match).
  - The HTML editor renders both sliders as `<input type="range">`, which the browser clamps the
    same way, and offers no number box. `IntegerRange` is a `<input type="number" min max>`, which
    accepts typing but marks the field invalid.
  - `scale_numeric` (`liquers-lib/src/ui/editor/tree.rs`, MIDI-style controllers) maps a fraction
    onto the range and never leaves it; that is right for a controller and stays.

## Phase 1: High-Level Design

### Purpose

The range of `IntegerRange`, `IntegerSlider` and `FloatSlider` is a hint for the editor. By
default the slider covers the usual values, and any other number can still be seen and entered:
the command receives it and decides what an out-of-range value means. An argument may set the
optional `strict` flag (off by default) to make the editor clamp what the user enters. The
planner, the interpreter and pipelines never read the range, strict or not.

### Problem Example

```rust
register_command!(cr,
    fn shift(state, offset: f64 = 0.0 (gui: FloatSlider(-3.0, 3.0, 0.05))) -> result
)?;
// Query `-R/x/-/shift-7.5` runs with 7.5, but the egui editor shows the slider at 3.0 and its
// number box refuses 7.5; the HTML editor shows 3.0 and offers no way to type 7.5.
```

After this design:

```rust
// Not strict (the default): the editor shows 7.5 in the number box, the slider handle at its
// right end, and lets the user type any number.
offset: f64 = 0.0 (gui: FloatSlider(-3.0, 3.0, 0.05))

// Strict: the editor clamps what the user enters to 0..=1. The query `sample-1.5` still plans
// and runs with 1.5; `sample` decides what that means.
fraction: f64 = 0.1 (gui: FloatSlider(0.0, 1.0, 0.01, strict))
```

### Scope and Acceptance Criteria

- **AC-1** The planner ignores GUI ranges
  WHEN an argument has `IntegerRange`, `IntegerSlider` or `FloatSlider`, strict or not
  THEN a query or pipeline with a value outside the range plans and runs, and the command receives
  that value (today's behaviour, now covered by a test)
- **AC-2** egui shows and accepts out-of-range values
  WHEN the egui editor shows a non-strict argument whose value is outside the range
  THEN the number beside the slider shows the real value, typing or dragging the number may leave
  the range, the slider handle rests at the nearer end, and nothing is committed until the user
  changes the value
- **AC-3** HTML shows and accepts them
  WHEN the HTML editor renders `IntegerSlider` or `FloatSlider` without `strict`
  THEN it renders the range input together with a number input without `min`/`max`, and the
  number input shows the real value; `IntegerRange` renders its number input without `min`/`max`
- **AC-4** The DSL takes `strict`
  WHEN `register_command!` reads `IntegerRange(0, 10, strict)`, `IntegerSlider(0, 10, 1, strict)`
  or `FloatSlider(0.0, 1.0, 0.01, strict)`
  THEN `gui_info` carries `strict: true`; without the word it is `false`; any other trailing word
  is a compile error naming `strict`
- **AC-5** Serde form
  WHEN `gui_info` is serialized
  THEN `strict` appears only when true (`!FloatSlider { min: 0.0, max: 1.0, step: 0.01, strict: true }`),
  and a declaration that omits it reads as `false`
- **AC-6** Strict editors clamp user entries
  WHEN the egui or HTML editor shows a strict argument
  THEN what the user enters is clamped to the range (egui `SliderClamping::Edits`; HTML a range
  input alone for sliders, `min`/`max` on the number input of `IntegerRange`)
- **AC-7** A strict editor does not rewrite a value it did not edit
  WHEN a strict argument's current value (from the query text) is outside the range
  THEN the editor shows that value and does not commit a clamped one until the user edits it
  (egui: `Edits` keeps existing values, unlike `Always`; HTML: the value attribute is the query's
  text, and only a change event commits)

Out of scope: any check of a GUI range by the planner, interpreter, pipelines or `liquers-validate`
(D2); a range on the argument type (`ARGUMENT-TYPES-HAVE-NO-VALUE-RANGE`); the controller mapping
`scale_numeric`, which keeps mapping onto the range.

### Language Integration

Feature ID: `COMMAND` (`LANGUAGE-INTEGRATION_GUIDE.md`), whose argument metadata gains one field;
no new ID.

- **Python (`liquers-py`)**: not needed now. `gui_info` is declared as data
  (`{"FloatSlider": {"min": 0.0, "max": 1.0, "step": 0.01, "strict": true}}`), which serde reads
  once the field exists. The decorator keywords design (`py-command-decorator-declaration-keywords`)
  picks the field up when it lands.
- **JavaScript (`liquers-web`)**: not needed. Metadata crosses as serialized `ArgumentInfo`; the
  web UI there is owned by another project and gains the field through serde.

### Documentation Intent

- API docs: the module doc of `liquers-lib/src/ui/web/editor.rs` and the comment on the slider arm
  of `liquers-lib/src/egui/editor.rs` say that a range is an editor hint and what `strict` does.
- User guides: none; `docs/guides/rust/05-commands.md` mentions `IntegerSlider(0, 100, 1)` only as
  an example of a `gui` hint and stays true.
- Specs: `REGISTER_COMMAND_FSD.md` §GUI Info Variants (the `strict` word, and that a GUI range is
  never checked by the planner); `COMMAND_DECLARATION.md` §9 (the serde field).

### Design Dependencies

None. Builds on `register-command-signed-literals` (merged, PR #298).

## Phase 2: Architecture

### Data model (`liquers-core/src/command_metadata.rs`)

```rust
IntegerRange { min: i64, max: i64,
    #[serde(default, skip_serializing_if = "is_false")] strict: bool },
IntegerSlider { min: i64, max: i64, step: i64,
    #[serde(default, skip_serializing_if = "is_false")] strict: bool },
FloatSlider { min: f64, max: f64, step: f64,
    #[serde(default, skip_serializing_if = "is_false")] strict: bool },
```

plus one helper, so no caller matches the three variants for it:

```rust
impl ArgumentGUIInfo {
    /// Whether this is a range hint with `strict` set: the editor clamps what the user enters.
    pub fn is_strict(&self) -> bool;
}
```

Every existing pattern `IntegerSlider { min, max, step }` becomes `{ min, max, step, .. }` or
binds `strict`. No wire compatibility is kept or needed (the field is additive anyway).
`ArgumentInfo::check` gains one warning: `min > max` on a range hint. The doc comments of the
three variants state that the range is read by editors only.

### Macro (`liquers-macro/src/registration.rs`)

The three arms parse an optional trailing `, strict` (an `Ident` equal to `strict`; any other
ident is an error "expected `strict`"). Code generation emits `strict: #strict`. A default
outside the range is allowed, strict or not, since the command defines what it means.

### Core

No change to `plan.rs`, `pipeline/plan.rs`, the interpreter or `liquers-validate`. A test pins
AC-1 so a later change cannot start enforcing a GUI range by accident.

### Editors

- **egui**: `Slider::new(..).clamping(if strict { Edits } else { Never })` and `.step_by(step)`.
  With `Never` the number box shows and accepts any value and the handle rests at the end. With
  `Edits` the user cannot enter a value outside the range, but an existing one is kept and shown
  (AC-7); `Always`, today's default, is not used because it hides the real value.
- **HTML**: a non-strict slider renders `<input type="range">` followed by an
  `<input type="number" step=…>` with no `min`/`max`. The two must not share a field name:
  `send_field_event` (`liquers-lib/src/ui/web/app.rs`) collects every `data-lq-field` of the
  element in DOM order and `UIEvent::field` returns the first match, so a shared name would commit
  the range input's clamped value when the number is typed. Instead the number input carries the
  argument's field name `<f>` and the range input `<f>~slider`, each with its own `Change` event.
  In `EditorView::from_ui_event` (`liquers-lib/src/ui/editor/view.rs`) a `Change("<f>~slider")`
  reads the `<f>~slider` value and commits it to `<f>`; a `Change("<f>")` reads `<f>`, so the
  source of the event decides which value wins. `draft_commands` (Submit, mode switch) skips
  `~slider` fields, since the number input always holds the full value. After a commit the editor
  re-renders, which brings the other input up to date; no inline script is needed. Strict keeps
  the range input alone under `<f>`. `IntegerRange` drops `min`/`max` unless strict.

### Risks

- A command that relied on the editor's clamp to keep its value in range loses it unless the
  argument is marked `strict`; and even then a query can pass any value. None in the repository
  relies on it: the one registered ranged argument (`times` of `repeat` in the
  `ui_spec_editor` example) takes any value.

## Phase 3: Examples and Tests

- `liquers-core/tests/argument_range.rs` (new): `gui_range_is_not_checked_by_the_planner` (AC-1:
  a query and a pipeline with an out-of-range value, strict and not, reach a command that echoes
  its argument).
- `liquers-macro/src/registration.rs` tests: `gui_hints_accept_strict` and
  `gui_hints_reject_an_unknown_trailing_word` (AC-4).
- `liquers-core/src/command_metadata.rs` tests: `strict_is_omitted_when_false` and
  `strict_defaults_to_false` for YAML and JSON (AC-5); `check_warns_when_min_exceeds_max`.
- `liquers-lib/src/ui/web/editor.rs` tests: the non-strict slider renders a range input `<f>~slider`
  and a number input `<f>` without `min`/`max` showing the out-of-range value; the strict one
  renders the range input alone, with the query's value (AC-3, AC-6, AC-7).
- `liquers-lib/src/ui/editor/view.rs` tests (behaviour, not markup): a `UIEvent` carrying both
  fields, `<f>~slider = 3` (clamped) and `<f> = 7.5`, commits `7.5` for `Change("<f>")` and `3` for
  `Change("<f>~slider")`; a Submit with both commits `7.5` only (AC-3).
- `liquers-lib/src/egui/editor.rs`: the slider arm takes its clamping from a small helper
  `slider_clamping(&ArgumentGUIInfo) -> egui::SliderClamping`, unit-tested for both cases
  (AC-2, AC-6, AC-7); egui has no headless harness in this repository, so the drawing itself is
  checked by hand with `cargo run --example ui_spec_editor`.

## Phase 4: Implementation Plan

1. Add `strict` to the three variants, `is_strict`, the `min > max` warning; fix every match
   (compiler-driven). Run `cargo test -p liquers-core`.
2. Macro: parse `strict`, emit the field; tests. `cargo test -p liquers-macro`.
3. `liquers-core/tests/argument_range.rs` (AC-1).
4. egui and HTML editors, the `~slider` field in `EditorView::from_ui_event` / `draft_commands`;
   their tests. `cargo test -p liquers-lib --lib --tests`.
5. `bash scripts/check-build-matrix.sh` (a `match` over `ArgumentGUIInfo` changes in gated
   modules).
6. Regenerate `specs/command_registry.yaml` (the exported `gui_info` gains nothing unless a
   command opts in, so the check should pass unchanged; regenerate to confirm).
7. Update `REGISTER_COMMAND_FSD.md` and `COMMAND_DECLARATION.md` (History row, `reviewed:`); close
   the issue; `python3 scripts/docs_index.py`.

## Decisions

All taken by the maintainer on 2026-12-14.

- **D1. Where the option lives: an optional `strict` flag inside the three range variants**,
  written `FloatSlider(0.0, 1.0, 0.01, strict)`, `false` when omitted. Rejected: a separate
  argument-level `range:` beside `gui:`.
- **D2. A GUI range is interpreted by the GUI only.** With `strict` the editor clamps what the
  user enters; the planner never checks a GUI range, strict or not, and a value outside it reaches
  the command, which decides how to handle it. Superseded answers, in order: the core clamps; the
  core refuses values from queries and pipelines. A range the planner checks belongs on the
  argument type: `ARGUMENT-TYPES-HAVE-NO-VALUE-RANGE`.
