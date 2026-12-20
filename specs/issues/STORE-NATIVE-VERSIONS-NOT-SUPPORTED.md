---
id: STORE-NATIVE-VERSIONS-NOT-SUPPORTED
kind: feature
title: A store that keeps versions of its data, such as git, cannot be asked for one, and its own version is not used
status: draft
priority: P3
complexity: L
area: [core/store, core/query, store/backends, core/assets]
design:
created: 2026-12-20
github:
---

## Problem

Some storage keeps every version of what it holds: a git repository (commits, branches, tags,
blob hashes), S3 or GCS buckets with object versioning, Azure blob snapshots, WebDAV with
versioning, some versioned filesystems. Liquers sees only the current version of each key, and
has nowhere to put the store's own notion of a version:

- **A query cannot name a version.** A key addresses one object and has no revision part
  (`liquers-core/src/query.rs`), so there is no way to write "`data/a.csv` as of commit `abc123`"
  or "as of tag `v1.2`", nor to evaluate a query against such a snapshot. A reproducible report
  over a past state of the data is impossible without copying that state somewhere else first.
- **The store trait has no version operations.** `AsyncStore` (`liquers-core/src/store.rs`)
  reads, writes, lists and stats the current object only. Nothing lists the versions of a key,
  reads a given one, or reports which version a read returned. OpenDAL can do several of these
  for the services that support them (`stat_with_version`, `read_with_version`, versioned
  listing), but `liquers-store`'s OpenDAL store does not use them.
- **The store's own version is not the Liquers version.** A keyed asset's `Version` is a hash
  Liquers computes when it writes the value (`liquers-core/src/metadata.rs`). `DataFacts`
  carries size, modification time and ETag only, with no field for a revision id such as a git
  blob hash or an S3 version id, which would identify the content exactly and for free.
- **There is no git store.** The OpenDAL `github` service is behind `services-github`, but
  nothing in Liquers lets a configuration pick a ref, and there is no store over a local git
  working tree or repository.

## Impact

Anyone keeping data or recipes under version control, or in a versioned bucket, gets only the
latest state. Reproducing an old result, comparing two versions of a dataset, or pinning a
pipeline to a release has to happen outside Liquers. The workaround is to check out or copy the
wanted version into a separate store and mount that, by hand, for each version.

## Expected behaviour

A store that supports versioning says so (a capability, like `data_capabilities`), and then:

1. A query can address a version of a resource, and possibly a whole store or mount at a version
   (for git, a commit, branch or tag). Options include a key-level revision marker, a header
   parameter on the resource segment, a mount configured at a fixed ref, or a command such as
   `-R/data/a.csv/-/at-abc123`. This changes the query encoding, so
   `specs/reference/PROJECT_OVERVIEW.md` changes with it.
2. The store trait gains optional operations to list a key's versions, read one, and report the
   version a read returned, with default implementations that refuse.
3. The store's native version is reported in `DataFacts` (or beside it) and can feed the
   Liquers `Version` and dependency checks, so a change made outside Liquers is seen
   (related: `STORE-VERSION-BLIND-TO-CHANGES-MADE-OUTSIDE-LIQUERS`).
4. A git store exists, at least read-only, over a local repository or a remote one.
5. Assets read at a fixed version are immutable, so they never expire and can be cached
   indefinitely; assets read at a moving ref (a branch) expire when the ref moves.

Writing new versions (committing) may be a later step. These may split into several issues
once a design picks the query form; a design is needed, since the change crosses the query
language, the store trait, `liquers-store` and the asset manager.

## Discovery

Reported by the project owner, 2026-12-20: "version is not supported for filesystems/stores
that support versioning, e.g. git". Confirmed by reading `store.rs`, `query.rs` and
`liquers-store/src/`: no revision-aware API, query syntax or git backend exists.
