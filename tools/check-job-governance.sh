#!/bin/sh
# Reproduce the current unfunded attested contracts without downloads or signing.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ARGENT_DIR=${ARGENT_DIR:-"$PROJECT/../.local/job-governance-tools/argent"}
PIN=9a9f4b107116d0b259fae629f200fa3b663e7e9d
test "$(git -C "$ARGENT_DIR" rev-parse HEAD)" = "$PIN"
git -C "$ARGENT_DIR" diff --exit-code HEAD -- .
printf '%s  %s\n' 613540ed07332b2343b65ad6892851b14213b33227eb5f7c21b8166f7ae74af6 "$ARGENT_DIR/Cargo.lock" | sha256sum --check -
cargo +1.94.0 build --manifest-path "$ARGENT_DIR/Cargo.toml" --target-dir "$ARGENT_DIR/target" --locked --offline --bin argentc
COMPILER="$ARGENT_DIR/target/debug/argentc"
STAGING=$(mktemp -d)
trap 'rm -rf "$STAGING"' EXIT HUP INT TERM
mkdir -p "$STAGING/contracts/attested"
cp "$PROJECT/contracts/attested/"*.ag "$STAGING/contracts/attested/"
cd "$STAGING"
"$COMPILER" build contracts/attested/attested_payment.ag --out payment
"$COMPILER" build contracts/attested/attested_stake.ag --out stake
diff -r "$PROJECT/contracts/attested/payment-build" payment
diff -r "$PROJECT/contracts/attested/stake-build" stake
python3 - "$PROJECT" <<'PY'
import hashlib
import json
import pathlib
import sys
root = pathlib.Path(sys.argv[1])
contracts = root / "contracts/attested"
provenance = json.loads((contracts / "provenance.json").read_text())
for name, record in provenance["files"].items():
    assert hashlib.sha256((contracts / name).read_bytes()).hexdigest() == record["sha256"], name
adapter = root / "tests/support/job_governance/consensus_adapter"
upstream = json.loads((adapter / "UPSTREAM-SHA256.json").read_text())
for name, expected in upstream["files"].items():
    relative = name.removeprefix("consensus/src/")
    assert hashlib.sha256((adapter / "src" / relative).read_bytes()).hexdigest() == expected, name
print("Current attested artifacts and original validator sources match.")
PY
cd "$PROJECT"
cargo +1.94.0 test --locked --offline --test attested_contract_vm --test attested_builder --test attested_consumer --test job_builder_profile
