---
id: SLIDER-RANGE-ENFORCEMENT
kind: design
title: Sliders accept values outside their range unless the argument enforces it
form: compact
workflow: liquers-project
status: in_review
phase: implementation
readiness: ready
autofix: eligible
area: [core/commands, macro, lib/ui]
issues: [SLIDERS-CANNOT-SHOW-OR-ENTER-OUT-OF-RANGE-VALUES]
affects_docs: [specs/reference/REGISTER_COMMAND_FSD.md, specs/reference/COMMAND_DECLARATION.md]
created: 2026-12-14
---
# Sliders accept values outside their range unless the argument enforces it

Requested by the maintainer on 2026-12-14: "The sliders should (by default) allow values out of
the slider range. Check if there is an option to enforce the range or make it optional in CMR."
Phases 1-4 are written. Both decisions were taken by the maintainer on 2026-12-14
(§Decisions): an optional `strict` flag on the range hint, off by default; with it, the editor
clamps what the user enters and the core refuses an out-of-range value from a query or pipeline.

## Findings: what exists today

- **No option to enforce a range exists.** `ArgumentGUIInfo::IntegerRange { min, max }`,
  `IntegerSlider { min, max, step }` and `FloatSlider { min, max, step }`
  (`liquers-core/src/command_metadata.rs`) carry no flag, the `register_command!` DSL
  (`liquers-macro/src/registration.rs`) parses exactly two or three numbers, and nothing in
  `liquers-core` reads the bounds: `plan.rs` parses an integer or float parameter without looking
  at `gui_info`, and `ArgumentInfo::check` does not compare a default with the range.
- **So the core already accepts out-of-range values**; only the editors clamp:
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

A range on a numeric argument is a *suggestion* for the editor by default: the slider covers the
usual values, and any other number the query accepts can still be seen and entered. An argument
whose range is a real constraint opts in with the optional `strict` flag (off by default). Then
clamping is a UI feature: the editor keeps what the user enters inside the range, while a value
outside it that arrives through a query or a pipeline is an error from the core.

### Problem Example

```rust
register_command!(cr,
    fn shift(state, offset: f64 = 0.0 (gui: FloatSlider(-3.0, 3.0, 0.05))) -> result
)?;
// Query `-R/x/-/shift-7.5` runs with 7.5, but the egui editor shows the slider at 3.0 and its
// number box refuses 7.5; the HTML editor shows 3.0 and offers no way to type 7.5.

register_command!(cr,
    fn sample(state, fraction: f64 = 0.1 (gui: FloatSlider(0.0, 1.0, 0.01))) -> result
)?;
// `fraction` must be in 0..=1, but there is no way to say so: `sample-1.5` reaches the body.
```

After this design:

```rust
// Not strict (the default): `shift-7.5` runs, the editor shows 7.5 in the number box and the
// slider handle at its right end.
offset: f64 = 0.0 (gui: FloatSlider(-3.0, 3.0, 0.05))

// Strict: `sample-1.5` fails at planning with
// "argument 'fraction' of 'sample': 1.5 is outside the range 0..=1".
fraction: f64 = 0.1 (gui: FloatSlider(0.0, 1.0, 0.01, strict))
```

### Scope and Acceptance Criteria

- **AC-1** Out-of-range values are accepted by default
  WHEN an argument has `IntegerRange`, `IntegerSlider` or `FloatSlider` without `strict`
  THEN a query with a value outside the range plans and runs with that value (today's core
  behaviour, now covered by a test)
- **AC-2** egui shows and accepts them
  WHEN the egui editor shows such an argument whose value is outside the range
  THEN the number beside the slider shows the real value, typing or dragging the number may leave
  the range, the slider handle rests at the nearer end, and nothing is committed until the user
  changes the value
- **AC-3** HTML shows and accepts them
  WHEN the HTML editor renders `IntegerSlider` or `FloatSlider` without `strict`
  THEN it renders the range input together with a number input without `min`/`max`, both bound to
  the argument, and the number input shows the real value; `IntegerRange` renders its number
  input without `min`/`max`
- **AC-4** The DSL takes `strict`
  WHEN `register_command!` reads `IntegerRange(0, 10, strict)`, `IntegerSlider(0, 10, 1, strict)`
  or `FloatSlider(0.0, 1.0, 0.01, strict)`
  THEN `gui_info` carries `strict: true`; without the word it is `false`; any other trailing word
  is a compile error naming `strict`
- **AC-5** Serde form
  WHEN `gui_info` is serialized
  THEN `strict` appears only when true (`!FloatSlider { min: 0.0, max: 1.0, step: 0.01, strict: true }`),
  and a declaration that omits it reads as `false`
- **AC-6** Strict literals are checked while planning
  WHEN a strict argument receives a literal outside `min..=max`, in a query or as a pipeline
  step's parameter
  THEN planning fails with `Error::invalid_argument` naming the command, the argument, the value
  and the range, at the parameter's position
- **AC-7** Strict link values are checked when run
  WHEN a strict argument receives its value from a link (`-R-…` / `-q-…`) and it is outside the
  range
  THEN the action fails with the same error before the command body runs
- **AC-8** Strict defaults are checked at registration
  WHEN a strict argument's default lies outside its range
  THEN `ArgumentInfo::check` reports an error; `register_command!` refuses it at compile time
  when the default is a literal
- **AC-9** Strict editors stay in range
  WHEN the egui or HTML editor shows a strict argument
  THEN it clamps edits to the range (egui `SliderClamping::Always`; HTML a range input alone for
  sliders, `min`/`max` on the number input of `IntegerRange`)

Out of scope: a range on an argument without a range GUI hint (a bare `i64` stays unconstrained);
clamping in the core (D2: the core refuses, only the UI clamps); the controller mapping `scale_numeric`, which keeps
mapping onto the range; `Option<T>` arguments other than checking a present value (`None` passes).

### Language Integration

Feature ID: `COMMAND` (`LANGUAGE-INTEGRATION_GUIDE.md`), whose argument metadata gains one field;
no new ID.

- **Python (`liquers-py`)**: not needed now. `gui_info` is declared as data
  (`{"FloatSlider": {"min": 0.0, "max": 1.0, "step": 0.01, "strict": true}}`), which serde reads
  once the field exists; the check runs in the core plan for every command whatever its
  language. The decorator keywords design (`py-command-decorator-declaration-keywords`) picks the
  field up when it lands.
- **JavaScript (`liquers-web`)**: not needed. Metadata crosses as serialized `ArgumentInfo`; the
  web UI there is owned by another project and gains the field through serde.

### Documentation Intent

- API docs: the module doc of `liquers-lib/src/ui/web/editor.rs` and the comment on the slider arm
  of `liquers-lib/src/egui/editor.rs` say that a range is a suggestion unless `strict`.
- User guides: none; `docs/guides/rust/05-commands.md` mentions `IntegerSlider(0, 100, 1)` only as
  an example of a `gui` hint and stays true.
- Specs: `REGISTER_COMMAND_FSD.md` §GUI Info Variants (the `strict` word and its meaning);
  `COMMAND_DECLARATION.md` §9 (the serde field).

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

plus one helper, so no caller matches the three variants itself:

```rust
impl ArgumentGUIInfo {
    /// Whether this is a range hint with `strict` set.
    pub fn is_strict(&self) -> bool;
}
```

Every existing pattern `IntegerSlider { min, max, step }` becomes `{ min, max, step, .. }` or
binds `strict`. No wire compatibility is kept or needed (the field is additive anyway).

### Macro (`liquers-macro/src/registration.rs`)

The three arms parse an optional trailing `, strict` (an `Ident` equal to `strict`; any other
ident is an error "expected `strict`"). Code generation emits `strict: #strict`. When `strict` is
set and the default is a numeric literal outside the bounds, the macro emits a compile error at
the default (AC-8).

### Core enforcement

- **Plan time** (`liquers-core/src/plan.rs`, where `Integer`, `IntegerOption`, `Float` and
  `FloatOption` parameters are parsed): after a literal is parsed, if
  `arginfo.gui_info.is_strict()`, call `check_strict_range` (below) with the parsed `i64` or `f64`;
  an out-of-range value is
  `Error::invalid_argument(command, &arginfo.name, "<v> is outside the range <lo>..=<hi>")`
  `.with_position(pos)`. Integer bounds print without a fraction.
- **Pipelines** (`liquers-core/src/pipeline/plan.rs`, `single_value`): a pipeline step's literal
  arrives as JSON and is converted by `convert_scalar`, not `from_string`, so the same check runs
  on the `ConvertedOverride::Value` it returns. A recipe override value (`OverrideValue`) is
  checked the same way, so every non-UI route into the plan refuses.
- **Run time**: where the interpreter stores a link's resolved value for an argument
  (`CommandArguments::set_value` callers), the same check runs on the value's number. One shared
  function in `command_metadata.rs` serves both, and it keeps integers exact: an `i64` above 2^53
  does not survive a round trip through `f64`, so a check in floats would let
  `IntegerSlider(0, 9007199254740992, 1, strict)` accept `9007199254740993`.

  ```rust
  pub enum RangeValue { Integer(i64), Float(f64) }
  pub fn check_strict_range(arginfo: &ArgumentInfo, command: &str, value: RangeValue)
      -> Result<(), Error>;
  ```

  `IntegerRange` / `IntegerSlider` compare an `Integer` in `i64`; a `Float` reaching them (a link
  that yields a float for an integer argument) is converted only if it is integral and within
  `i64`, otherwise refused. `FloatSlider` compares in `f64`, converting an `Integer` with `as f64`
  (its bounds are floats already, so no precision is lost that the bounds had).
- **Registration**: `ArgumentInfo::check` adds an `IssueSeverity::Error` for a strict argument
  whose `default` is a number outside the range, and for `min > max` on any range hint.

### Editors

- **egui**: `Slider::new(..).clamping(if strict { Always } else { Never })` and `.step_by(step)`.
  With `Never` the number box shows and accepts any value and the handle rests at the end.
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

- Commands that rely on an editor clamp to keep a value in range lose it unless marked `strict`.
  None in the repository does: the registered ranged arguments (`repeat`'s `times` in the
  examples) all take any value.
- A strict float range and a value computed with rounding error (`1.0000000002`) fails; this is
  the intended meaning of strict (D2).

## Phase 3: Examples and Tests

- `liquers-core/tests/argument_range.rs` (new):
  `out_of_range_literal_is_accepted_without_strict` (AC-1),
  `strict_literal_outside_range_fails_at_planning` (AC-6, checks message and position),
  `strict_link_value_outside_range_fails_before_the_body` (AC-7),
  `strict_default_outside_range_is_reported` (AC-8, `ArgumentInfo::check`),
  `strict_pipeline_literal_outside_range_fails_at_planning` (AC-6 through `plan_pipeline`),
  `strict_integer_check_is_exact_above_2_pow_53` (max `9007199254740992`, value
  `9007199254740993` refused).
- `liquers-macro/src/registration.rs` tests: `gui_hints_accept_strict` and
  `gui_hints_reject_an_unknown_trailing_word` (AC-4); `strict_literal_default_outside_range_is_a_compile_error`
  as a `trybuild`-free check of the parse result.
- `liquers-core/src/command_metadata.rs` tests: `strict_is_omitted_when_false` and
  `strict_defaults_to_false` for YAML and JSON (AC-5).
- `liquers-lib/src/ui/web/editor.rs` tests: the non-strict slider renders a range input `<f>~slider`
  and a number input `<f>` without `min`/`max` showing the out-of-range value; the strict one
  renders the range input alone (AC-3, AC-9).
- `liquers-lib/src/ui/editor/view.rs` tests (behaviour, not markup): a `UIEvent` carrying both
  fields, `<f>~slider = 3` (clamped) and `<f> = 7.5`, commits `7.5` for `Change("<f>")` and `3` for
  `Change("<f>~slider")`; a Submit with both commits `7.5` only (AC-3).
- `liquers-lib/src/egui/editor.rs`: the slider arm takes its clamping from a small helper
  `slider_clamping(&ArgumentGUIInfo) -> egui::SliderClamping`, unit-tested for both cases
  (AC-2, AC-9); egui has no headless harness in this repository, so the drawing itself is checked
  by hand with `cargo run --example ui_spec_editor`.

## Phase 4: Implementation Plan

1. Add `strict` to the three variants, `is_strict`, `RangeValue`, `check_strict_range`; fix every match
   (compiler-driven). Run `cargo test -p liquers-core`.
2. Macro: parse `strict`, emit the field, compile-time default check; tests.
   `cargo test -p liquers-macro`.
3. Plan-time and run-time checks; `ArgumentInfo::check`; `liquers-core/tests/argument_range.rs`.
4. egui and HTML editors, the `~slider` field in `EditorView::from_ui_event` / `draft_commands`;
   their tests. `cargo test -p liquers-lib --lib --tests`.
5. `bash scripts/check-build-matrix.sh` (a `match` over `ArgumentGUIInfo` changes in gated
   modules).
6. Regenerate `specs/command_registry.yaml` (the exported `gui_info` gains nothing unless a
   command opts in, so the check should pass unchanged; regenerate to confirm).
7. Update `REGISTER_COMMAND_FSD.md` and `COMMAND_DECLARATION.md` (History row, `reviewed:`); close
   the issue; `python3 scripts/docs_index.py`.

## Decisions

Both taken by the maintainer on 2026-12-14.

- **D1. Where the option lives: an optional `strict` flag inside the three range variants**,
  written `FloatSlider(0.0, 1.0, 0.01, strict)`, `false` when omitted (not strict). Rejected: a
  separate argument-level `range:` constraint beside `gui:`, which would bound a plain field too
  but declare the bounds twice with a slider.
- **D2. What enforcing means: clamping is a UI feature.** A value entered in the editor is clamped
  to the range (AC-9); a value that arrives through a query or a pipeline (a literal, a link, a
  pipeline step's parameter) is refused with an error (AC-6, AC-7). The core never clamps.
