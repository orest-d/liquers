---
id: SLIDERS-CANNOT-SHOW-OR-ENTER-OUT-OF-RANGE-VALUES
kind: issue
title: Sliders hide out-of-range values and cannot enter them
status: closed
priority: P2
complexity: S
area: [core/commands, macro, lib/ui]
design: slider-range-enforcement
created: 2026-12-14
github:
---
## Problem

The range of `IntegerRange`, `IntegerSlider` and `FloatSlider` (`ArgumentGUIInfo`,
`liquers-core/src/command_metadata.rs`) is a GUI hint only: the plan accepts any number for such an
argument, so `-R/x/-/shift-7.5` with `FloatSlider(-3.0, 3.0, 0.05)` runs with `7.5`. The editors,
however, treat the range as a hard limit, and do it badly:

- **egui** (`liquers-lib/src/egui/editor.rs`) builds `egui::Slider::new(&mut x, min..=max)` with
  egui 0.36's default `SliderClamping::Always`. A value outside the range is drawn as the nearest
  bound while the query keeps the real value, and the slider's number box refuses to type one.
- **HTML** (`liquers-lib/src/ui/web/editor.rs`) renders the sliders as `<input type="range">`,
  which the browser clamps the same way, with no number box at all.

Nor can an argument ask the editor to keep entries inside the range: the `register_command!`
DSL and the serde form have no option for it. (A range the planner checks is a different thing,
a property of the argument type: `ARGUMENT-TYPES-HAVE-NO-VALUE-RANGE`.)

## Impact

What the editor shows disagrees with what the query computes, and a user cannot set through the UI
a value that the query accepts.

## Expected behaviour

By default a slider accepts and shows a value outside its range (the slider part stops at the
bound; the number beside it shows and accepts any value). An argument may opt in to having the
editor clamp what the user enters. The range never affects the planner: an out-of-range value in
a query reaches the command, which decides what it means.

## Resolution

Fixed in PR #300 (design `slider-range-enforcement`). The range hints gained an optional `strict`
flag (`FloatSlider(0.0, 1.0, 0.01, strict)`, off by default). egui sliders use
`SliderClamping::Never`, or `Edits` when strict; the HTML editor puts an unbounded number input
beside a non-strict slider (the range input is the `<field>~slider` field). The planner still
never checks a GUI range; `liquers-core/tests/argument_range.rs` pins that.
