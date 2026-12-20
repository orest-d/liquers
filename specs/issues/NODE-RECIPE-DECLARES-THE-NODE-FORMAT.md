---
id: NODE-RECIPE-DECLARES-THE-NODE-FORMAT
kind: issue
title: A computed .node node is serialized in the format "node" and so is never stored
status: closed
priority: P2
complexity: S
area: [core/assets]
created: 2026-12-20
github:
---
## Problem

`.node` is the extension of a node of any type: a value stored under it is written in its type's
default format and read back by its metadata (`reference/RECIPE_TREES.md` §Nodes and names). The
metadata setters follow this (`metadata::format_of_extension`), but `Recipe::data_format`
(`liquers-core/src/recipes.rs`) returned the filename's extension unfiltered. A computed recipe
`…/1.node` therefore declared the data format `node`, `State::as_bytes` asked the value for bytes in
format `node`, and serialization failed: the asset became `NonSerializable`, nothing was written,
and the value was recomputed in every run.

## Impact

DPL (`orest-d/dpl`, design `node-everywhere`) names every computed project node `.node`. A mesh
node (`net-8-8-2-2/n.node`) logged "a mesh is written as obj or stl, not node" and was never
stored. Any built-in value in a computed `.node` node was affected the same way (a text in
`attach-body/1.node`).

## Expected behaviour

A `.node` recipe declares no data format, so the value's default format applies.

## Resolution, 2026-12-20

Fixed: `Recipe::data_format` filters out `NODE_EXTENSION`. Tests: `liquers-core/src/recipes.rs`
`node_recipe_declares_no_data_format`, `liquers-core/tests/recipe_tree.rs`
`computed_node_file_is_stored_in_the_value_format`. Found in DPL's thread on node references.
