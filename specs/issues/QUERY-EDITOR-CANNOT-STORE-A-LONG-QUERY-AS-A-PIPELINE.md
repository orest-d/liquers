---
id: QUERY-EDITOR-CANNOT-STORE-A-LONG-QUERY-AS-A-PIPELINE
kind: feature
title: The query editor and the recipe form cannot store a query as a pipeline, however long it gets
status: closed
priority: P3
complexity: M
area: [lib/ui, lib/egui]
design: editor-query-form
created: 2026-12-06
github:
---
## Problem

The query and pipeline editor (`liquers-lib/src/ui/editor/`) writes back the form it loaded: a
query stays a query and a pipeline stays a pipeline (`EditorState::load`, `Edited::Query` /
`Edited::Pipeline`). Simple, Advanced and the densities change only how it is drawn. The recipe
form (`liquers-lib/src/ui/recipes/form.rs`) follows the same rule, so a recipe written as a query
in `recipes.yaml` stays one line of query text however many steps are added to it.

## Impact

Long recipes are hard to read and diff in `recipes.yaml`. The only way to get a recipe's pipeline
form is to rewrite the YAML by hand.

## Expected behaviour

The editor has a stored-form setting, *keep* (today), *pipeline* (always) or *auto* (a pipeline
once the query text is longer than a limit), and the recipes editor passes it to every recipe form.

## Discovery

Orest's request, 2026-12-06: "an option for a tree recipes editor to stick to a pipeline version -
or to automatically switch to a pipeline when the query gets too long".

## Resolution

2026-12-06: implemented by design `editor-query-form` (PR #294): `StoredForm` keep / pipeline /
auto on the query editor, passed on by the recipe editors.
