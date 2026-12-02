#!/usr/bin/env python3
"""Guard ThumbLib's bundled SQLite against RUSTSEC-2026-0459."""

import argparse
from pathlib import Path
import re
import sys
import tomllib


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lockfile", type=Path)
    args = parser.parse_args()

    try:
        with args.lockfile.open("rb") as data:
            packages = tomllib.load(data)["package"]
        versions = [package["version"] for package in packages if package["name"] == "libsqlite3-sys"]
        if len(versions) != 1:
            raise ValueError(f"expected one bundled SQLite dependency, found {len(versions)}")
        version = versions[0]
        match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:\+[\w.-]+)?", version, re.ASCII)
        if match is None:
            raise ValueError(f"expected a stable libsqlite3-sys version, found {version}")
    except (OSError, ValueError, TypeError, KeyError) as error:
        print(f"{args.lockfile}: unable to check bundled SQLite: {error}", file=sys.stderr)
        return 2

    if tuple(map(int, match.groups())) < (0, 39, 0):
        print(
            f"{args.lockfile}: RUSTSEC-2026-0459 requires libsqlite3-sys >= 0.39.0 for "
            f"bundled SQLite, found {version}",
            file=sys.stderr,
        )
        return 1

    print(f"{args.lockfile}: libsqlite3-sys {version} meets RUSTSEC-2026-0459")
    return 0


if __name__ == "__main__":
    sys.exit(main())
