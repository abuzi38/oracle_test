#!/usr/bin/env python3
"""Verify the pinned StakeV5 and both Fifty job profiles."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

PINNED_FILES = {'contracts/fifty-v3/SHA256SUMS': '37ee4de7e90fcc1ac7300a0cef4f33649b4c086e3651e328731fe8042c125260',
 'contracts/fifty-v3/provenance.json': 'a4519388ccbfbed0dfc3cf7f9f56cf8731a7b68237f2bf58459c06ab8f500ab7',
 'contracts/stake-v5/SHA256SUMS': 'd0748f8e40469503597f3df2cfcdb3ae53b76c4a59cde7750a413277cb08f7e1',
 'contracts/stake-v5/provenance.json': '97bafa38be86e81f71b70e7e932518a20f452290f1bf2b4880bba352e584ca7c',
 'contracts/fifty-v2/SHA256SUMS': '8930db04d7a9ea8e159df7314175e0ff4a19eab919b258fe8671f13a953aa60f',
 'contracts/fifty-v2/provenance.json': '1e7386c3e28004224e433840b31f3f2e2410a288aa670574f4f63305c1e9b5d3',
 'contracts/vendor/kcc20/upstream-token-artifact.json': '150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432'}
COMPILER = {
    "argent": "9a9f4b107116d0b259fae629f200fa3b663e7e9d",
    "silverscript": "3ed973335b59269293564805cc2c58a14595ec03",
    "kaspa": "a41a333b08848f41bf737b72592e463a6011b8ac",
    "argent_lock_sha256": "613540ed07332b2343b65ad6892851b14213b33227eb5f7c21b8166f7ae74af6",
}
PROFILES = {"stake-v5": "oracle-stake-v5/1", "fifty-v2": "oracle-fifty-atomic/2", "fifty-v3": "oracle-fifty-atomic/3"}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(root):
    for relative, expected in PINNED_FILES.items():
        if digest(root / relative) != expected:
            raise ValueError(f"Pinned contract input differs: {relative}")
    count = 0
    for directory, profile in PROFILES.items():
        contract = root / "contracts" / directory
        provenance = json.loads((contract / "provenance.json").read_text())
        if (provenance["profile"] != profile
                or provenance["compiler"] != COMPILER
                or provenance["transaction_version"] != 1):
            raise ValueError(f"Contract provenance differs: {directory}")
        inventory = {}
        for line in (contract / "SHA256SUMS").read_text().splitlines():
            expected, relative = line.split("  ", 1)
            path = Path(relative)
            if path.is_absolute() or ".." in path.parts or relative in inventory:
                raise ValueError(f"Invalid contract inventory path: {relative}")
            inventory[relative] = expected
            if digest(contract / relative) != expected:
                raise ValueError(f"Contract source/artifact differs: {directory}/{relative}")
            count += 1
        if inventory != provenance["files"]:
            raise ValueError(f"Inventory/provenance mismatch: {directory}")
        actual = set()
        for path in contract.rglob("*"):
            if path.is_symlink():
                raise ValueError(f"Symlink in pinned contract tree: {path.relative_to(root)}")
            if path.is_file():
                actual.add(path.relative_to(contract).as_posix())
        expected_files = set(inventory) | {"SHA256SUMS", "provenance.json"}
        if actual != expected_files:
            raise ValueError(f"Unpinned or missing contract files: {directory}")
    if count != 84:
        raise ValueError(f"Contract inventory count differs: {count}")
    stake = root / "contracts/stake-v5/attested_stake.ag"
    for profile in ["fifty-v2", "fifty-v3"]:
        imported = root / "contracts" / profile / "vendor/attested_stake.ag"
        if stake.read_bytes() != imported.read_bytes():
            raise ValueError(f"{profile} imports a different StakeV5 source")
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    try:
        count = verify(args.project.resolve())
    except (OSError, ValueError, KeyError) as error:
        print(f"Contract verification failed: {error}", file=sys.stderr)
        return 1
    print(f"Verified {count} StakeV5/Fifty2/Fifty3 source and artifact hashes, compiler provenance and KCC artifact.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
