---
id: REGISTER-COMMAND-SIGNED-LITERALS
kind: design
title: register_command! accepts signed numeric literals
form: compact
workflow: liquers-project
status: complete
gh_pr: [298]
readiness: ready
autofix: eligible
area: [macro]
issues: [REGISTER-COMMAND-REJECTS-NEGATIVE-NUMERIC-LITERALS]
created: 2026-12-12
---
# register_command! accepts signed numeric literals

Filed, designed and fixed in one change on the maintainer's request (2026-12-12, "file this,
design and autofix"). No open questions.

## Phase 1: High-Level Design

### Purpose

The `register_command!` DSL takes numeric literals in four places: the bounds and step of the
`IntegerRange`, `IntegerSlider` and `FloatSlider` GUI hints, default values, and enum values. Each
parses a bare `syn::LitInt` / `syn::LitFloat`. A Rust literal carries no sign (`-3.0` is the
tokens `-` and `3.0`), so none of them can be negative. This design lets every one of them take an
optional leading minus.

### Problem Example

```rust
register_command!(cr,
    fn shift(state, offset: f64 = -1.5 (gui: FloatSlider(-3.0, 3.0, 0.05))) -> result
)?;
// today: error: expected floating point literal (at `-3.0`), and the same at `= -1.5`
```

### Scope and Acceptance Criteria

- **AC-1** Float slider
  WHEN an argument declares `gui: FloatSlider(-3.0, 3.0, 0.05)` and `= -1.5`
  THEN it compiles, `gui_info` is `FloatSlider { min: -3.0, max: 3.0, step: 0.05 }` and the default is `-1.5`
- **AC-2** Integer slider and range
  WHEN an argument declares `IntegerSlider(-10, 10, 1)` or `IntegerRange(-100, -1)`, or `= -5`
  THEN it compiles with the signed bounds and default; `i64::MIN` is accepted
- **AC-3** Integers in float positions
  WHEN a `FloatSlider` bound is written as an integer, `FloatSlider(-3, 3, 1)`
  THEN it means `FloatSlider(-3.0, 3.0, 1.0)`
- **AC-4** Enum values
  WHEN an enum maps an alias to a negative number, `enum(type: int): {"quiet" => -6}`
  THEN it compiles and the alternative's value is `-6`

Out of scope: the `usize` widths of `TextField`, `TextArea`, `CodeField`, `CodeArea`, `DateField`
and the `u128` of `version:`, which are unsigned on purpose; general constant expressions.

### Language Integration

Not needed: the change is in the Rust macro only. Python and JavaScript commands build
`ArgumentInfo` from data, where a negative number was always possible.

### Documentation Intent

- API docs: `liquers-macro/src/registration.rs` gains a module doc (purpose; private module).
- User guides: none; the chapters do not describe the slider syntax.
- Specs: `specs/reference/REGISTER_COMMAND_FSD.md` §GUI Info Variants notes signed literals.

### Design Dependencies

None.

## Phase 2: Architecture

### Solution

Two parse helpers in `registration.rs`: `parse_signed_i64` (an optional `Token![-]`, then a
`LitInt`; the digits are parsed with the sign attached so `i64::MIN` fits) and `parse_signed_f64`
(an optional `-`, then a `LitInt` or `LitFloat`). `peek_signed_number` / `peek_signed_float` look
past the minus with `peek2`. `DefaultValue::parse` and `EnumValueLiteral::parse` dispatch on them;
the `IntegerRange`, `IntegerSlider` and `FloatSlider` arms call them directly. Code generation is
unchanged: `quote!` of a negative `i64` / `f64` emits a valid expression.

### Risks

None known; a `-` is accepted only where a number is expected, so no other DSL form changes
meaning.

## Phase 3: Examples and Tests

- `liquers-core/tests/register_command_signed_literals.rs`: AC-1 to AC-4 through the real macro.
- `liquers-macro/src/registration.rs` tests `gui_hints_accept_signed_numeric_literals` (AC-1–AC-3,
  `i64::MIN`, a float refused as an integer bound) and
  `default_and_enum_values_accept_a_leading_minus` (AC-1, AC-2, AC-4).

## Phase 4: Implementation Plan

1. Add the helpers, use them in the four parsers.
2. Add the tests above; `cargo test -p liquers-macro`, `cargo test -p liquers-core --test register_command_signed_literals`.
3. Update the FSD and regenerate `specs/index.{csv,md}`.

No exported command signature changes, so `specs/command_registry.yaml` is untouched.
