#!/usr/bin/python3
"""Disposable-container only provisioning lifecycle tests. Never use on a node."""
import hashlib
import json
import os
import pathlib
import pty
import re
import select
import shutil
import subprocess
import sys
import time

assert os.geteuid() == 0
assert os.environ.get('ORACLE_DISPOSABLE_SIGNER_TEST') == '1'
assert pathlib.Path('/.dockerenv').exists()
assert not pathlib.Path('/var/lib/oracle-node/wallet.json').exists()
assert not pathlib.Path('/var/lib/oracle-node2/wallet.json').exists()
assert not pathlib.Path('/var/lib/oracle-node2-credentials/oracle-wallet.credential').exists()
helper = pathlib.Path('/source/tools/manage-signer.py')
config = pathlib.Path('/etc/oracle-node2')
worker_state = pathlib.Path('/var/lib/oracle-node2')
signer_state = pathlib.Path('/var/lib/oracle-node2-signer')
credential_dir = pathlib.Path('/var/lib/oracle-node2-credentials')
if subprocess.run(['getent','group','oracle-signer2'],stdout=subprocess.DEVNULL).returncode:
    subprocess.run(['groupadd', '-g', '994', 'oracle-signer2'], check=True)
if subprocess.run(['getent','passwd','oracle-signer2'],stdout=subprocess.DEVNULL).returncode:
    subprocess.run(['useradd', '--system', '-u', '994', '-g', '994', '-M', '-d', str(signer_state), '-s', '/usr/sbin/nologin', 'oracle-signer2'], check=True)
for path, owner, group, mode in [(config,0,996,0o750),(worker_state,996,996,0o700),(signer_state,994,994,0o700),(credential_dir,0,0,0o700)]:
    path.mkdir(parents=True,exist_ok=True)
    os.chown(path,owner,group)
    os.chmod(path,mode)
worker = config/'config.json'
worker.write_text(json.dumps({'network':'kaspa-mainnet','wallet':str(worker_state/'wallet.json'),'database':str(worker_state/'attested-v4.sqlite3'),'governance_registration':None}))
os.chown(worker,0,996)
os.chmod(worker,0o640)
policy = config/'signer.json'
policy.write_text(json.dumps({'worker_uid':996,'public_wallet_path':str(config/'wallet-public.json'),'journal_path':str(signer_state/'signer-attested-v4.sqlite3'),'compiler':'/opt/oracle-node2/bin/silverc','socket_path':'/run/oracle-node2-signer/sign.sock'}))
os.chown(policy,0,994)
os.chmod(policy,0o640)
# Mock identity derivation isolates root provisioning lifecycle; real crypto is tested by Rust.
signer = pathlib.Path('/opt/oracle-node2/bin/oracle-signer')
if os.environ.get('ORACLE_REAL_SIGNER_BINARY'):
    shutil.copy2(os.environ['ORACLE_REAL_SIGNER_BINARY'],signer)
else:
    signer.write_text("#!/usr/bin/python3\nimport hashlib,json,sys\nx=json.load(sys.stdin);k=bytes.fromhex(x['private_key']);assert len(k)==32;h=hashlib.sha256(k).hexdigest();print(json.dumps({'network':'kaspa-mainnet','node_key':h,'address':'kaspa:fixture'+h}))\n")
os.chmod(signer,0o755)
def derive(key):
    payload=json.dumps({'network':'kaspa-mainnet','private_key':key}).encode()
    result=subprocess.run([str(signer),'--wallet-identity-stdin'],input=payload,stdout=subprocess.PIPE,stderr=subprocess.PIPE,check=True)
    return json.loads(result.stdout)['node_key']
cmd=['python3',str(helper),'--config',str(policy)]
def call(action, expected=0):
    r=subprocess.run(cmd+[action],stdout=subprocess.PIPE,stderr=subprocess.PIPE)
    assert r.returncode==expected,(action,r.returncode,r.stderr)
    assert not re.search(rb'(?<![a-z0-9])[a-f0-9]{64}(?![a-z0-9])',r.stderr)
    return r
machine_path=pathlib.Path('/etc/machine-id')
if not machine_path.exists() or len(machine_path.read_bytes().strip())!=32:
    machine_path.write_text(os.urandom(16).hex()+'\n')
call('provision')
assert not (worker_state/'wallet.json').exists()
assert not (credential_dir/'oracle-wallet.credential').exists()
# No controlling terminal must never generate an unattended replacement wallet.
r=subprocess.run(cmd+['init'],start_new_session=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
assert r.returncode!=0
assert not (credential_dir/'oracle-wallet.credential').exists()
checks=2

def init_tty(confirm=True):
    pid, fd=pty.fork()
    if pid==0:
        os.execv('/usr/bin/python3',cmd+['init'])
    output=b''
    answered=False
    deadline=time.monotonic()+15
    while time.monotonic()<deadline:
        ready,_,_=select.select([fd],[],[],0.1)
        if ready:
            try: chunk=os.read(fd,4096)
            except OSError: break
            if not chunk: break
            output+=chunk
            if b'Type BACKUP CONFIRMED' in output and not answered:
                os.write(fd,b'BACKUP CONFIRMED\n' if confirm else b'NO\n')
                answered=True
        result,status=os.waitpid(pid,os.WNOHANG)
        if result:
            os.close(fd)
            return output,os.waitstatus_to_exitcode(status)
    result,status=os.waitpid(pid,os.WNOHANG)
    if not result:
        os.kill(pid,9)
        _,status=os.waitpid(pid,0)
        raise AssertionError(('PTY timeout',re.sub(rb'[a-f0-9]{64}',b'[redacted]',output)))
    os.close(fd)
    return output,os.waitstatus_to_exitcode(status)
output,code=init_tty(False)
assert code!=0
shown=re.findall(rb'\r?\n([a-f0-9]{64})\r?\n',output)
assert len(shown)==1,re.sub(rb'[a-f0-9]{64}',b'[redacted]',output)
first_key=shown[0]
assert (credential_dir/'oracle-wallet.credential').exists()
assert json.loads((credential_dir/'wallet-provision.json').read_text())['phase']=='displayed'
assert not (config/'wallet-ready').exists()
assert not (worker_state/'wallet.json').exists()
checks+=1
output,code=init_tty(True)
assert code==0 and first_key not in output
assert json.loads((credential_dir/'wallet-provision.json').read_text())['phase']=='confirmed'
public=json.loads((worker_state/'wallet.json').read_text())
assert 'private_key' not in public
assert public==json.loads((config/'wallet-public.json').read_text())
assert public['node_key']==derive(first_key.decode())
assert (config/'wallet-ready').exists()
checks+=1
r=call('init')
assert first_key not in r.stdout+r.stderr
checks+=1
(config/'wallet-ready').unlink()
call('init')
assert (config/'wallet-ready').exists()
checks+=1
# Missing files after confirmed state never cause a new wallet.
credential=(credential_dir/'oracle-wallet.credential').read_bytes()
(credential_dir/'oracle-wallet.credential').unlink()
call('init',1)
assert not (credential_dir/'oracle-wallet.credential').exists()
(credential_dir/'oracle-wallet.credential').write_bytes(credential)
os.chmod(credential_dir/'oracle-wallet.credential',0o600)
checks+=1
# Fresh explicit migration preserves the old key and never prints it.
for p in [credential_dir/'oracle-wallet.credential',credential_dir/'wallet-provision.json',config/'wallet-public.json',config/'wallet-ready']:
    p.unlink()
original={'network':'kaspa-mainnet','private_key':'42'*32}
wallet=worker_state/'wallet.json'
wallet.write_text(json.dumps(original));os.chown(wallet,996,996);os.chmod(wallet,0o600)
r=call('migrate')
assert original['private_key'].encode() not in r.stdout+r.stderr
assert json.loads(wallet.read_text())['node_key']==derive(original['private_key'])
assert 'private_key' not in wallet.read_text()
assert json.loads((credential_dir/'wallet-provision.json').read_text())['phase']=='confirmed'
checks+=1
# An interrupted migration intent with no ciphertext resumes from the same raw key.
for p in [credential_dir/'oracle-wallet.credential',config/'wallet-public.json',config/'wallet-ready']:
    p.unlink()
state=json.loads((credential_dir/'wallet-provision.json').read_text())
state['phase']='migrating'
(credential_dir/'wallet-provision.json').write_text(json.dumps(state))
wallet.write_text(json.dumps(original));os.chown(wallet,996,996);os.chmod(wallet,0o600)
call('migrate')
assert json.loads(wallet.read_text())==state['descriptor']
checks+=1
# A foreign machine-id must be rejected before systemd can delete its host secret.
host_key=pathlib.Path('/var/lib/systemd/credential.secret')
original_key=host_key.read_bytes()
machine_path=pathlib.Path('/etc/machine-id')
original_machine=machine_path.read_bytes()
machine_path.write_text('1'*32+'\n')
call('provision',1)
assert host_key.read_bytes()==original_key
machine_path.write_bytes(original_machine)
checks+=1
# Credential or host-key loss must never silently re-key.


pathlib.Path('/var/lib/systemd/credential.secret').unlink()
call('provision',1)
assert not pathlib.Path('/var/lib/systemd/credential.secret').exists()
checks+=1
print(json.dumps({'passed':checks,'scope':'isolated synthetic provisioning; actual systemd host encryption; '+('real Rust identity' if os.environ.get('ORACLE_REAL_SIGNER_BINARY') else 'mock public derivation'),'private_material_printed':False}))
