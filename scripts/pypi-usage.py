#!/usr/bin/env python3
"""Report how much of its PyPI storage limit a project uses, and which old releases to delete.

PyPI keeps every uploaded file, and yanking a release frees nothing; a project may hold 10 GB in
all and 100 MB per file (docs.pypi.org/project-management/storage-limits/). Deleting a release is
done by an owner in the PyPI web interface (Manage project -> Releases -> Options -> Delete): there
is no upload-token or trusted-publishing API for it, so no workflow can delete. This script only
reads the public JSON API and says what to delete.

    pypi-usage.py [--project liquers-py] [--index https://pypi.org] [--limit-gb 10]
                  [--target 0.8] [--keep 5] [--json FILE]

Lists every release (oldest first) with its file count and size, then the total against the limit.
When the total is above `--target` x the limit, it names the oldest releases whose deletion brings
it below, never one of the newest `--keep`. `--json FILE` reads a saved
`<index>/pypi/<project>/json` answer instead of the network. Exits 0 under the target, 2 above it
(a warning, not a failure), 1 on an error. Standard library only.
Procedure: specs/guides/PYTHON_RELEASE_GUIDE.md §5.
"""

from __future__ import annotations

import argparse
import json
import sys
import urllib.error
import urllib.request
from pathlib import Path

GB = 1000**3


def releases_of(document: dict) -> list[tuple[str, str, int, int]]:
    """(version, first upload time, file count, bytes) per release that has files, oldest first."""
    found = []
    for version, files in document.get("releases", {}).items():
        if not files:
            continue
        uploaded = min(f.get("upload_time_iso_8601") or f.get("upload_time", "") for f in files)
        found.append((version, uploaded, len(files), sum(int(f.get("size", 0)) for f in files)))
    return sorted(found, key=lambda release: release[1])


def to_delete(releases: list[tuple[str, str, int, int]], budget: float, keep: int) -> list[str]:
    """The oldest releases whose deletion brings the total to `budget` bytes or below."""
    total = sum(release[3] for release in releases)
    chosen: list[str] = []
    for version, _, _, size in releases[: max(len(releases) - keep, 0)]:
        if total <= budget:
            break
        chosen.append(version)
        total -= size
    return chosen


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--project", default="liquers-py")
    parser.add_argument("--index", default="https://pypi.org")
    parser.add_argument("--limit-gb", type=float, default=10.0)
    parser.add_argument("--target", type=float, default=0.8, help="fraction of the limit to stay under")
    parser.add_argument("--keep", type=int, default=5, help="never propose the newest N releases")
    parser.add_argument("--json", type=Path, help="a saved JSON API answer instead of the network")
    args = parser.parse_args(argv)
    try:
        if args.json is not None:
            document = json.loads(args.json.read_text(encoding="utf-8"))
        else:
            url = f"{args.index.rstrip('/')}/pypi/{args.project}/json"
            with urllib.request.urlopen(url, timeout=30) as answer:
                document = json.load(answer)
    except (OSError, urllib.error.URLError, json.JSONDecodeError) as error:
        print(f"cannot read the release list: {error}", file=sys.stderr)
        return 1
    releases = releases_of(document)
    limit = args.limit_gb * GB
    total = sum(release[3] for release in releases)
    for version, uploaded, count, size in releases:
        print(f"{version:<16} {uploaded[:10]}  {count:>3} files  {size / 1e6:>9.1f} MB")
    print(f"total {total / 1e6:.1f} MB of {limit / 1e6:.0f} MB ({100 * total / limit:.1f}%)")
    if total <= args.target * limit:
        return 0
    chosen = to_delete(releases, args.target * limit, args.keep)
    print(f"above {100 * args.target:.0f}% of the limit; delete on PyPI (web interface), oldest first:")
    for version in chosen:
        print(f"  {version}")
    if not chosen:
        print(f"  nothing outside the newest {args.keep}; ask PyPI for a larger limit")
    return 2


if __name__ == "__main__":
    sys.exit(main())
