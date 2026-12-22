---
id: CANCEL-SUPERSEDED-EVALUATIONS
kind: design
title: A keyed asset's run that goes stale is cancelled or detached, by policy
workflow: liquers-project
status: in_review
phase: documentation
area: [core/assets]
issues: [SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED, CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED]
merged: 2026-12-22
affects_docs: [specs/reference/ASSETS.md, specs/reference/ASSET_LIFECYCLE.md, specs/reference/DEPENDENCIES_STATUS.md, specs/reference/ENVIRONMENT_CONFIG.md, specs/guides/ASSET_MANAGER_IMPLEMENTATION_GUIDE.md, specs/guides/COMMAND_DESIGN_GUIDE.md]
created: 2026-12-22
---
# A keyed asset's run that goes stale is cancelled or detached, by policy

Pre-approved after Phase 2 on 2026-12-22 (`proceed all`).

## Decision log

- Assumption (shown at the Phase 2 gate, not objected to): a superseded run, detached or
  cancelled, sends `Removed` to its subscribers; a detached run's value is read only through an
  `AssetRef` kept by its holder. Not blocking.
- No other decision met in Phases 3–4.
- Implementation revised AC-2 and AC-10 (Phase 5 §Conformance); reported to Orest with the result.

## Phases

- [Phase 1](./phase1-high-level-design.md)
- [Phase 2](./phase2-architecture.md)
- [Phase 3](./phase3-examples.md)
- [Phase 4](./phase4-implementation.md)
- [Phase 5](./phase5-documentation.md)
