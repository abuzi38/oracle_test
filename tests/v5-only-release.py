#!/usr/bin/env python3
"""Exercise the packaged CLI boundary without wallet, RPC or private material."""
import json
import pathlib
import subprocess
import sys
import tempfile

binary = pathlib.Path(sys.argv[1]).resolve()
root = pathlib.Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else pathlib.Path(__file__).resolve().parents[1]

def run(*args, ok=True):
    result = subprocess.run([str(binary), *map(str, args)], text=True, capture_output=True, timeout=30)
    assert (result.returncode == 0) == ok, (args, result.stdout, result.stderr)
    return result

for name in ('attested', 'fifty', 'templates'):
    assert not (root / 'contracts' / name).exists(), name
sources = json.loads(run('--contracts').stdout)
# --contracts is the public inventory, including full inspectable pinned sources.
serialized = json.dumps(sources)
for old in ('contracts/attested/', 'contracts/fifty/', 'contracts/templates/'):
    assert old not in serialized, old
for expected in ('contracts/stake-v5/', 'contracts/fifty-v2/'):
    assert expected in serialized, expected
for old in ('governance-stake', 'governance-payment', 'fifty-job-argent'):
    run('--contract-source', old, ok=False)
with tempfile.TemporaryDirectory(prefix='oracle-v5-only-') as name:
    request = pathlib.Path(name) / 'request.json'
    def builder(value, ok=True):
        request.write_text(json.dumps(value))
        return run('--job-builder', request, ok=ok)
    cap = json.loads(builder({'operation':'fifty-capabilities'}).stdout)
    assert cap['ready'] is True and cap['stake_protocol'] == 5
    assert cap['profile'] == 'oracle-fifty-atomic/3'
    assert cap['supported_profiles'] == ['oracle-fifty-atomic/2', 'oracle-fifty-atomic/3']
    assert 'fifty-prepare-anchor-reclaim' in cap['operations']
    builder({'operation':'fifty-capabilities','profile':'oracle-fifty-atomic/1'}, ok=False)
    for operation in ('prepare-create', 'prepare-refund', 'attested-deposit', 'attested-withdraw'):
        builder({'operation':operation}, ok=False)
    missing = pathlib.Path(name) / 'must-not-be-created.json'
    result = run('--config', missing, '--stake-profile', 'v4', '--stake-withdraw', ok=False)
    assert 'V4' in result.stderr or 'v4' in result.stderr, result.stderr
    assert not missing.exists()
print('PASS: V5-only package inventory, capabilities and legacy CLI rejection')
