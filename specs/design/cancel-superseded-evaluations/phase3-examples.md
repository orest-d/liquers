# Phase 3: Examples & Use-cases — cancel-superseded-evaluations

All tests are runnable. They live in `liquers-core/tests/stale_run_policy.rs` (integration) and in
the `tests` modules of `assets.rs` and `environment_builder.rs` (unit). Queries were validated with
`liquers-validate --command slow --command slow_upper --command late_read` (all `Ok`).

Timing is never asserted. A test fixes the policy by its window instead: `0` means always detach,
and one hour means always cancel. Commands are gated, so the order of events is set by the test.

## Overview Table

| # | Kind | Name | Shows / checks | Scenarios |
|---|---|---|---|---|
| 1 | Example | a recipe rewritten while its key runs | supersession, cancel | AC-1, AC-3 |
| 2 | Example | an input rewritten while a dependent runs | the same policy for inputs | AC-10 |
| 3 | Test | `stale01_recipe_change_cancels_a_young_run` | | AC-1, AC-3 |
| 4 | Test | `stale02_a_job_not_started_runs_the_current_recipe` | | AC-2 |
| 5 | Test | `stale03_an_old_run_is_detached_and_ends_expired` | | AC-4, AC-7 |
| 6 | Test | `stale04_a_further_change_cancels_the_newer_stale_run` | | AC-5 |
| 7 | Test | `stale05_a_ready_result_cancels_the_detached_run` | | AC-6 |
| 8 | Test | `stale06_set_cancels_the_detached_run` | | AC-6 |
| 9 | Test | `stale07_a_late_detached_result_changes_nothing` | | AC-7, AC-11 |
| 10 | Test | `stale08_the_window_comes_from_the_configuration` | | AC-8 |
| 11 | Test | `stale09_inline_manager_supersedes_too` | | AC-9 |
| 12 | Test | `stale10_an_input_change_supersedes_a_running_dependent` | | AC-10, AC-1 |
| 13 | Test | `stale11_an_unread_dependency_does_not_supersede` | | AC-10 |
| 14 | Test | `stale12_a_cancelled_command_that_never_polls_is_discarded` | | AC-11 |
| 15 | Unit | `assets::tests::detached_runs_hold_one_run_per_key` | | AC-5 |
| 16 | Unit | `environment_builder::tests::stale_run_cancel_window_default_and_yaml` | | AC-8 |

## Example 1: a recipe rewritten while its key runs

`recipes.yaml` maps `out.txt` to `slow-30/out.txt`. `slow(n)` sets a `started` flag, then polls
`context.is_cancelled()` until its gate opens, and returns `"slow n"`.

```rust
let envref = EnvironmentBuilder::<Value>::new()
    .with_asset_manager_options(AssetManagerOptions::default()
        .with_stale_run_cancel_window(Duration::from_secs(3600)))   // always cancel
    /* store, recipe provider, `slow` */ .build()?;
let am = envref.get_asset_manager();
let old = am.get(&out).await?;          // slow-30 starts and blocks
wait_started(&started_30).await;
write_recipes(&am, "slow-40/out.txt").await?;   // am.set_binary(recipes.yaml, ...)
assert_eq!(wait_finished(&old).await, Status::Cancelled);
let new = am.get(&out).await?;
assert_ne!(new.id(), old.id());
open(&gate_40);
assert_eq!(new.get().await?.try_into_string()?, "slow 40");
```

The write to `recipes.yaml` goes through `refresh_listing_version` and `refresh_recipe_versions`,
then `register_recipe_version`, which bumps `-R-recipe/out.txt`. The cascade reaches `out.txt`,
which has consumed that key, and `supersede_key_asset` unmaps it and cancels it. The next `get`
builds a fresh asset from the new recipe.

## Example 2: an input rewritten while a dependent runs

`data/c.txt` is a source with `a`, and `p.txt` = `-R/data/c.txt/-/slow_upper/p.txt`.
`slow_upper` reads its input, then waits at its gate. While it waits,
`am.set_state(&c, State::from("b"))` cascades through the recorded edge `c → p`. The window is one
hour, so `p`'s run is cancelled, and the next `get(p.txt)` computes `"B"`. Delta from Example 1: the
trigger is an input's new version, not a recipe's (Orest: one policy for both).

## Edge and Error Cases

- **Stale edge, unread input** (Phase 2 risk: over-cancelling). `late_read` waits at its gate
  *before* `context.evaluate("-R/data/c.txt")`. A first, complete run leaves the edge `c → q`. Then
  `q` is expired and re-run, and while it waits `c` changes. Expected: the run is not superseded
  (`c` is not in its consumed set); it finishes `Ready` with the new `c`. Test 13.
- **Race with completion**: a run that finishes between the cascade's status read and its action
  is handled by the `Ready` branch. This is covered by the lock design rather than by a timing
  test; tests 3 and 7 cover both orders deterministically.
- **Command ignores cancellation** (AC-11): the asset is `Cancelled` at once, and the late return
  changes neither the asset nor the store. Tests 9 and 14.
- **Detached result after the current one** (AC-7): test 9 uses a command that ignores
  cancellation, so the detached run outlives AC-6's cancel. Its late `Expired` finish changes
  nothing.
- **Configuration**: a missing field means 10 s, `0` is accepted, and the YAML round-trip keeps it.
  Test 16.
- **Persistence**: tests 3, 7 and 9 read the store after the detached run ends. It must hold the
  current run's value and status, or nothing, never the stale run's.

## Test Plan

- Integration, `liquers-core/tests/stale_run_policy.rs`, multi-thread runtime (sync commands block
  a worker), helpers as in `asset_cancellation.rs` (`within`, `wait_started`, `wait_finished`):
  - `stale01_recipe_change_cancels_a_young_run` (AC-1, AC-3): Example 1.
  - `stale02_a_job_not_started_runs_the_current_recipe` (AC-2): `job_capacity` 1 and another key holding the
    slot; `out.txt` is `Submitted` when its recipe changes. It keeps its place, `slow-30` never
    sets `started`, and the same asset returns `"slow 40"` (AC-2 as revised).
  - `stale03_an_old_run_is_detached_and_ends_expired` (AC-4, AC-7): window 0. After the rewrite,
    the old asset is unmapped and still running. Its gate opens first: it ends `Expired` with a
    `Direct { StaleDependency }` reason, `poll_state_any_status` gives `"slow 30"`, and the store has
    no `"slow 30"`. Then the new run gives `"slow 40"`, stored `Ready`.
  - `stale04_a_further_change_cancels_the_newer_stale_run` (AC-5): window 0. 30 runs, then 40
    (30 is detached), then 50: 40 ends `Cancelled`, 30 is still in flight, 50 runs.
  - `stale05_a_ready_result_cancels_the_detached_run` (AC-6): window 0. 30 is detached, and 40's
    gate opens: 40 is `Ready`, and 30 ends `Cancelled`.
  - `stale06_set_cancels_the_detached_run` (AC-6): window 0. 30 is detached, and
    `am.set_binary(out.txt, …)`: 30 ends `Cancelled`.
  - `stale07_a_late_detached_result_changes_nothing` (AC-7, AC-11): window 0. `stubborn` ignores
    cancellation. 30 is detached, 40 finishes `Ready`, then 30's gate opens. The store and the
    map entry are unchanged (40's value and asset id).
  - `stale08_the_window_comes_from_the_configuration` (AC-8): `AssetManagerOptions`
    deserialized from the `assets:` YAML `stale_run_cancel_window_ms: 0` and passed to the
    builder detaches (as in test 5's
    setup), and one without the field cancels a run that started just now.
  - `stale09_inline_manager_supersedes_too` (AC-9): the `Inline` kind; the evaluation runs in a
    spawned task, and the recipe is rewritten from the test task. The old asset ends `Cancelled`,
    and a new `get` returns `"slow 40"`.
  - `stale10_an_input_change_supersedes_a_running_dependent` (AC-10, AC-1): Example 2.
  - `stale11_an_unread_dependency_does_not_supersede` (AC-10): Edge case 1.
  - `stale12_a_cancelled_command_that_never_polls_is_discarded` (AC-11): window one hour.
    `stubborn` runs and the recipe changes: the old asset is `Cancelled` before the command
    returns, and after its gate opens the store holds no `"stubborn 30"`.
- Unit, `liquers-core/src/assets.rs`: `detached_runs_hold_one_run_per_key` (AC-5): `try_insert`
  refuses a second run, `remove_if` ignores another id, and `take` empties the entry.
- Unit, `liquers-core/src/environment_builder.rs`:
  `stale_run_cancel_window_default_and_yaml` (AC-8).
- Regression: `cargo test -p liquers-core` (whole crate: `expiration_integration`,
  `asset_cancellation`, `keyed_version_cascade` exercise the changed cascade).
- Command to run: `cargo test -p liquers-core --test stale_run_policy`.

## Learning Log

- A recipe edit already reaches the graph: a manager-mediated write into a folder re-resolves the
  recipes of keys the dependency manager knows (`refresh_recipe_versions`). The missing piece was
  only the cascade's treatment of a running asset.
- `cancel_for_replacement` + `notify_removed` is the established "unmap and stop" idiom
  (`set_binary`); supersession reuses it rather than inventing another.
