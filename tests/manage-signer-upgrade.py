#!/usr/bin/env python3
"""Only scratch public config/journals; no provisioning, wallet or system APIs."""
import hashlib
import json
from pathlib import Path
import runpy
import sqlite3
import tempfile

helper = Path(__file__).resolve().parents[1] / 'tools/manage-signer.py'
check_update = runpy.run_path(str(helper))['check_update']


def journal(path, application):
    with sqlite3.connect(path) as db:
        db.execute('CREATE TABLE synthetic_marker(value TEXT)')
        db.execute("INSERT INTO synthetic_marker VALUES('retain exactly')")
        db.execute('PRAGMA application_id=' + str(application))


def digest(root):
    return {str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in root.rglob('*') if p.is_file() and not p.is_symlink()}


def case(name, registration, expected=True, mutate=None):
    with tempfile.TemporaryDirectory(prefix='oracle-public-upgrade-check.') as directory:
        root = Path(directory)
        worker = root / 'attested-v4.sqlite3'
        signer = root / 'signer-attested-v4.sqlite3'
        journal(worker, 0x4f524134)
        journal(signer, 0x4f535134)
        config = root / 'config.json'
        config.write_text(json.dumps({'database': str(worker), 'governance_registration': registration}))
        (root / 'signer.json').write_text(json.dumps({'journal_path': str(signer)}))
        (root / 'wallet.json').write_bytes(b'synthetic identity sentinel; never parsed')
        if mutate:
            mutate(root, config, worker, signer)
        before = digest(root)
        try:
            check_update(config)
            passed = True
        except ValueError:
            passed = False
        assert passed == expected, name
        assert digest(root) == before, name + ': guard modified operator files'
        print('PASS ' + name)


def app_id(path, value):
    with sqlite3.connect(path) as db:
        db.execute('PRAGMA application_id=' + str(value))


for profile in (None, {'protocol': 5}):
    case('retain current journals with profile ' + str(profile), profile)
for profile in ({'protocol': 4}, {'protocol': 3}, {'protocol': 6}, {'protocol': '5'}, {'protocol': 5.0}, {}, []):
    case('reject unsupported profile ' + str(profile), profile, False)
case('v5 still rejects old populated worker journal', {'protocol': 5}, False,
     lambda r, c, w, s: app_id(w, 0))
case('v5 still rejects old populated signer journal', {'protocol': 5}, False,
     lambda r, c, w, s: app_id(s, 0))
case('v5 still rejects wrong journal application id', {'protocol': 5}, False,
     lambda r, c, w, s: app_id(w, 0x4f535134))
case('v5 still rejects legacy worker sibling', {'protocol': 5}, False,
     lambda r, c, w, s: (r / 'jobs.sqlite3').write_bytes(b'old journal sentinel'))
case('v5 still rejects legacy signer sibling', {'protocol': 5}, False,
     lambda r, c, w, s: (r / 'signer.sqlite3').write_bytes(b'old journal sentinel'))
case('v5 still rejects legacy registration field', {'protocol': 5}, False,
     lambda r, c, w, s: c.write_text(json.dumps({'database': str(w), 'registration': None, 'governance_registration': {'protocol': 5}})))
case('v5 still rejects symlink configuration', {'protocol': 5}, False,
     lambda r, c, w, s: (c.rename(r / 'real-config.json'), c.symlink_to(r / 'real-config.json')))
case('wallet format metadata is not an active stake profile', None, True,
     lambda r, c, w, s: (r / 'wallet.json').write_text(json.dumps({'protocol':4,'public_only':True})))
print('17 isolated signer update-guard checks passed; all fixture bytes preserved')
