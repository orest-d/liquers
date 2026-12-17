---
id: CUT-PREDECESSOR-LOSES-THE-CWD-OF-A-NODE-NAME
kind: issue
title: A recipe whose first action names a node fails when more actions follow, because the predecessor boundary loses the working directory
status: closed
priority: P1
complexity: S
area: [core/plan]
created: 2026-12-17
github:
---
## Problem

In a folder's `recipes.yaml`, `{query: locate-wheel/attach-wheel/axle.txt}` failed with
`KeyNotAbsolute`: "Argument 'dir': node 'wheel' needs a working directory". `Plan::cut_predecessor`
(`liquers-core/src/plan.rs`) replaced the prefix `locate-wheel` by `Step::Evaluate(locate-wheel)`.
That boundary is evaluated as a query of its own; the interpreter resolves its resource segments
against the working directory (`Context::resolve_query_from_cwd`), but a bare Node name is an
action parameter, made a link only while planning, and the boundary's own plan has no working
directory. The same query typed with `-R-cwd/scenes/car/-/…`, a recipe with a single action, and a
recipe whose node name is not in the first action all worked.

## Impact

DPL (`orest-d/dpl`, design `node-field-transform`) reads project nodes with `field-<node>`,
`transform-<node>`, `mesh-<node>`, `reference-<node>`, and its typical recipe is
`field-wavy/polygonise-128-8`: every such recipe failed. Workaround before the fix: name the node
with a link (`field-~X~-R/./wavy.obj~E`), which strict trees refuse.

## Expected behaviour

The recipe evaluates as the expanded plan does.

## Resolution, 2026-12-17

Fixed: `Plan::cut_predecessor_bounded` declines a candidate boundary whose actions (or nested plans)
name a node by its bare name (`Plan::names_a_node`), with the planning note "names a node, which
needs the working directory", and walks back as for any other uncacheable candidate. Such a prefix
is planned inline and not cached as an intermediate; the keyed result is cached as before.
Carrying the working directory into the boundary query instead would keep the intermediate cached;
it is not needed now. Test: `liquers-core/tests/node_argument.rs`
`node_name_in_the_first_of_several_actions`. Found while implementing DPL's `node-field-transform`.
