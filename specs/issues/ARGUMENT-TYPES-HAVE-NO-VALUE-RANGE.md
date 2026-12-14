---
id: ARGUMENT-TYPES-HAVE-NO-VALUE-RANGE
kind: issue
title: Numeric argument types cannot declare a value range that the planner checks
status: draft
priority: P3
complexity: M
area: [core/commands, core/plan, macro]
created: 2026-12-14
github:
---
## Problem

`ArgumentType` (`liquers-core/src/command_metadata.rs`) has `Integer`, `IntegerOption`, `Float`
and `FloatOption` with no bounds. A command whose argument has a real domain (a probability in
`0..=1`, a count of at least 1) cannot say so in its metadata, so the planner cannot refuse
`sample-1.5` and every such command has to check the value in its body.

The range of `IntegerRange`, `IntegerSlider` and `FloatSlider` is not that constraint, and must
not become it: it is a GUI hint, read only by the editors (maintainer, 2026-12-14; design
`slider-range-enforcement`). Today the planner ignores it, and an out-of-range value reaches the
command, which decides how to handle it.

## Impact

Validation of a numeric domain is duplicated in command bodies, happens only when the command
runs (not while planning or validating a query with `liquers-validate`), and is invisible to
tooling that reads the metadata, such as the editors, the MCP tool schemas and
`specs/command_registry.yaml`.

## Expected behaviour

A numeric argument type can carry an optional range (for example `Integer { min, max }` or a
range field on `ArgumentInfo` tied to the type), declared through `register_command!`, serde and
the Python and JavaScript declarations. The planner checks literals and pipeline parameters
against it, the interpreter checks link values before the body runs, and `liquers-validate`
reports a violation. It stays separate from the GUI range hint; an editor may use the type range
as its default slider range.
