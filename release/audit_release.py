#!/usr/bin/env python3
"""Independent release artifact policy gate.

This checks that an otherwise authentic release does not carry runtime state or
wallet material. Run it on the final archive, after release verification.
"""

import argparse
import sys
import tarfile
from pathlib import PurePosixPath


STATE_SUFFIXES = (
    ".sqlite",
    ".sqlite3",
    ".sqlite-wal",
    ".sqlite-shm",
    ".sqlite-journal",
    ".sqlite3-wal",
    ".sqlite3-shm",
    ".sqlite3-journal",
    ".db",
    ".db-wal",
    ".db-shm",
    ".db-journal",
    ".log",
    ".credential",
)
PRIVATE_NAMES = {
    ".env",
    "wallet.json",
    "private-key",
    "private_key",
    "seed.txt",
    "mnemonic.txt",
}
PRIVATE_DIRS = {"persistent", "secrets", "target", "runtime", "logs", "node_modules", ".git", "__pycache__"}


def audit(path):
    try:
        with tarfile.open(path, "r:gz") as release:
            names = set()
            for item in release:
                name = item.name
                parts = PurePosixPath(name).parts
                if (
                    not parts
                    or name.startswith("/")
                    or ".." in parts
                    or name in names
                    or not item.isfile()
                ):
                    raise ValueError(f"unsafe archive member: {name}")
                names.add(name)
                lower = tuple(part.lower() for part in parts)
                basename = lower[-1]
                if any(part in PRIVATE_DIRS for part in lower[:-1]):
                    raise ValueError(f"runtime state directory in release: {name}")
                if basename in PRIVATE_NAMES or basename.endswith(STATE_SUFFIXES):
                    raise ValueError(f"credential or SQLite state in release: {name}")
    except (OSError, tarfile.TarError, ValueError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True)
    parser.add_argument("--allow-unsigned", action="store_true", help="accepted only for test CLI compatibility")
    args = parser.parse_args()
    return audit(args.archive)


if __name__ == "__main__":
    raise SystemExit(main())
