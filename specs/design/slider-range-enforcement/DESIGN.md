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
(§Decisions): a `strict` flag on the range hint, and an enforced range clamps.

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
whose range is a real constraint opts in with a `strict` flag; the core then clamps a value
outside the range to the nearer bound before the command runs, and the editor keeps the value
inside it.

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

// Strict: `sample-1.5` runs `sample` with 1.0 (clamped to the nearer bound); `sample--0.2` with 0.0.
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
- **AC-6** Strict literals are clamped while planning
  WHEN a strict argument receives a literal outside `min..=max`
  THEN the plan holds the nearer bound in its place, and the command receives that bound; the
  query text is not rewritten
- **AC-7** Strict link values are clamped when run
  WHEN a strict argument receives its value from a link (`-R-…` / `-q-…`) and it is outside the
  range
  THEN the command body receives the nearer bound
- **AC-7a** What cannot be clamped is refused
  WHEN a strict argument receives a value with no nearer bound (`NaN`) or a float for an integer
  range that is not integral
  THEN the action fails with `Error::invalid_argument` naming the command, the argument and the
  value (strict never rounds)
- **AC-8** Strict defaults are checked at registration
  WHEN a strict argument's default lies outside its range
  THEN `ArgumentInfo::check` reports an error; `register_command!` refuses it at compile time
  when the default is a literal (a default is the author's value, not input, so it is not
  clamped)
- **AC-9** Strict editors stay in range
  WHEN the egui or HTML editor shows a strict argument
  THEN it clamps edits to the range (egui `SliderClamping::Always`; HTML a range input alone for
  sliders, `min`/`max` on the number input of `IntegerRange`)

Out of scope: a range on an argument without a range GUI hint (a bare `i64` stays unconstrained);
refusing instead of clamping (decision D2); a warning or trace when a value is clamped; the
controller mapping `scale_numeric`, which keeps mapping onto the range; `Option<T>` arguments other than checking a present value (`None` passes).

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
  `arginfo.gui_info.is_strict()`, pass the parsed `i64` or `f64` through `clamp_strict_range`
  (below) and store the result in the `ParameterValue`. The query keeps the typed text; only the
  plan carries the clamped value.
- **Run time**: where the interpreter stores a link's resolved value for an argument
  (`CommandArguments::set_value` callers), the value's number goes through the same function and
  the clamped number replaces it. One shared function in `command_metadata.rs` serves both, and it
  keeps integers exact: an `i64` above 2^53 does not survive a round trip through `f64`, so a
  clamp in floats would let `IntegerSlider(0, 9007199254740992, 1, strict)` pass
  `9007199254740993` through unchanged.

  ```rust
  pub enum RangeValue { Integer(i64), Float(f64) }
  /// The value, clamped to the range of a strict range hint; unchanged when not strict.
  pub fn clamp_strict_range(arginfo: &ArgumentInfo, command: &str, value: RangeValue)
      -> Result<RangeValue, Error>;
  ```

  `IntegerRange` / `IntegerSlider` clamp an `Integer` in `i64`; a `Float` reaching them (a link
  that yields a float for an integer argument) must be integral, and is then clamped in `f64` and
  converted (any integral float beyond the bounds clamps to a bound, so no `i64` overflow).
  `FloatSlider` clamps in `f64`, converting an `Integer` with `as f64` and returning a `Float`.
  `NaN` is refused (AC-7a); `±inf` clamps to a bound.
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
- Clamping is silent: a query that names `sample-1.5` runs with `1.0`, and nothing reports it.
  The maintainer chose this over refusing (D2). The editor shows the clamped value for a strict
  argument (egui `Always`, the browser's range input), so the UI and the result agree; only the
  query text keeps the typed number.
- `sample-1.5` and `sample-2` are different queries that compute the same value, so they are
  cached twice. That costs a duplicate result, never a wrong one.

## Phase 3: Examples and Tests

- `liquers-core/tests/argument_range.rs` (new):
  `out_of_range_literal_is_accepted_without_strict` (AC-1),
  `strict_literal_outside_range_is_clamped` (AC-6, both bounds, a command echoing its argument),
  `strict_link_value_outside_range_is_clamped` (AC-7),
  `strict_nan_and_non_integral_float_are_refused` (AC-7a),
  `strict_default_outside_range_is_reported` (AC-8, `ArgumentInfo::check`),
  `strict_integer_check_is_exact_above_2_pow_53` (max `9007199254740992`, value
  `9007199254740993` becomes `9007199254740992`).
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

1. Add `strict` to the three variants, `is_strict`, `RangeValue`, `clamp_strict_range`; fix every match
   (compiler-driven). Run `cargo test -p liquers-core`.
2. Macro: parse `strict`, emit the field, compile-time default check; tests.
   `cargo test -p liquers-macro`.
3. Plan-time and run-time clamping; `ArgumentInfo::check`; `liquers-core/tests/argument_range.rs`.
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

- **D1. Where the option lives: a `strict` flag inside the three range variants**, written
  `FloatSlider(0.0, 1.0, 0.01, strict)`. Rejected: a separate argument-level `range:` constraint
  beside `gui:`, which would bound a plain field too but declare the bounds twice with a slider.
- **D2. What enforcing means: clamp to the nearer bound.** Rejected: refusing an out-of-range
  value with an error. Clamping never fails on an ordinary number; only a value with no nearer
  bound (`NaN`, a non-integral float for an integer range) is refused (AC-7a).
