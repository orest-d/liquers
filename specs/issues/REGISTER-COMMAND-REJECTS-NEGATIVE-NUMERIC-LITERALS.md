---
id: REGISTER-COMMAND-REJECTS-NEGATIVE-NUMERIC-LITERALS
kind: issue
title: register_command! rejects negative numbers in slider bounds, defaults and enum values
status: closed
priority: P2
complexity: S
area: [macro]
design: register-command-signed-literals
created: 2026-12-12
github:
---
## Problem

`register_command!` (`liquers-macro/src/registration.rs`) parses the bounds and step of
`FloatSlider(min, max, step)` as `syn::LitFloat` and those of `IntegerSlider` / `IntegerRange` as
`syn::LitInt`. A Rust literal has no sign: `-3.0` is the tokens `-` and `3.0`, so
`gui: FloatSlider(-3.0, 3.0, 0.05)` fails to compile ("expected floating point literal"). The same
flaw is in the parsers of default values (`offset: f64 = -1.5`, `n: i64 = -1`) and of enum
values (`enum(type: int): {"quiet" => -6}`), which peek for `LitInt` / `LitFloat` and reject a
leading minus.

## Impact

Any argument whose natural range includes negative numbers (an offset, an angle, a gain) cannot
get a slider, a range or a negative default through the macro. Workaround: manual registration of
the `ArgumentInfo`.

## Expected behaviour

Every numeric literal in the DSL accepts an optional leading `-`. A float position also accepts an
integer literal (`FloatSlider(-3, 3, 1)`).

## Discovery

Reported by the maintainer on 2026-12-12. The width arguments of `TextField`, `TextArea`,
`CodeField`, `CodeArea` and `DateField` (`usize`) and `version:` (`u128`) are unsigned on
purpose and are left as they are.

## Resolution

Fixed in PR #298 (design `register-command-signed-literals`): shared `parse_signed_i64` /
`parse_signed_f64` helpers are used by the range and slider hints, default values and enum values.
