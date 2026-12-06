---
id: RECIPE-FORM-HAS-NO-PREVIEW
kind: feature
title: The recipe form shows no preview of the recipe it edits
status: draft
priority: P3
complexity: M
area: [lib/ui, lib/egui]
created: 2026-12-06
github:
---
## Problem

A recipe window of the recipes editor (`liquers-lib/src/ui/recipes/form.rs` `RecipeForm`,
drawn by `liquers-lib/src/egui/recipes.rs` `show_form`) edits a recipe's query with the query
editor, but drops the editor's `EditorEffect::Preview` / `ClearPreview`: the form has no Live
preview. To see what an edit produces the user saves it and opens the View window, which also
recalculates everything that depends on the recipe.

## Impact

Editing a recipe is blind until it is saved, and every trial save triggers the dependents'
recalculation that Live preview exists to avoid.

## Expected behaviour

The recipe form offers Live preview like a standalone query editor (evaluated in the recipe's
folder, nothing written until ✓), shown beside the form with the split layout of design
`editor-preview-split` (draggable boundary, each side toggleable).
