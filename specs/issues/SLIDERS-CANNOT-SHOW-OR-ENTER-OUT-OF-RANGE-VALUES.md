---
id: SLIDERS-CANNOT-SHOW-OR-ENTER-OUT-OF-RANGE-VALUES
kind: issue
title: Sliders hide out-of-range values and cannot enter them, and no argument can enforce its range
status: draft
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

The opposite need has no expression either: an argument whose range is a real constraint (a
probability in `0..=1`, a count of at least 1) cannot ask for the range to be enforced. The
`register_command!` DSL, the serde form and `ArgumentInfo::check` have no such option.

## Impact

What the editor shows disagrees with what the query computes, and a user cannot set through the UI
a value that the query accepts. A command author who needs a bound must check it by hand in the
command body.

## Expected behaviour

By default a slider accepts and shows a value outside its range (the slider part stops at the
bound; the number beside it shows and accepts any value). An argument may opt in to enforcing the
range, and then an out-of-range value is refused when the query is planned or run.
