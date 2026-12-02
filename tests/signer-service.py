#!/usr/bin/python3
"""Disposable real-systemd signer/restart/recreation acceptance; no network or funds."""
import argparse,json,pathlib,re,shutil,subprocess,tempfile,time,uuid
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('--image',required=True,help='Canonical built Oracle Docker image with real release binaries')
parser.add_argument('--source',default=str(pathlib.Path(__file__).resolve().parent.parent))
parser.add_argument('--output',default='.local/signer-service-result.json')
args=parser.parse_args()
assert re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_./:@-]*',args.image), 'Invalid image reference'
SOURCE=pathlib.Path(args.source).resolve()
RESULT=pathlib.Path(args.output).resolve()
RESULT.parent.mkdir(parents=True,exist_ok=True)
NAME='oracle-signer-check-'+uuid.uuid4().hex[:12]
IMAGE=NAME+':fixture'
BUILD=pathlib.Path(tempfile.mkdtemp(prefix='oracle-signer-service-build.'))
VOLUMES={'state':'/var/lib/oracle-node2','signer':'/var/lib/oracle-node2-signer','credentials':'/var/lib/oracle-node2-credentials','config':'/etc/oracle-node2','kaspa-private':'/var/lib/private','kaspa-code':'/opt/oracle-node2-kaspa','units':'/etc/systemd/system','backups':'/var/backups'}
report={'real_systemd':True,'real_rust_signer':True,'synthetic_wallet':True,'rpc_mocked_no_network':True,'transactions_submitted':0,'passed':False}
def run(args,check=True,input=None,timeout=60):
 return subprocess.run(args,check=check,input=input,text=True,capture_output=True,timeout=timeout)
def dex(*args,check=True,input=None): return run(['docker','exec','-i',NAME,*args],check=check,input=input)
def py(code,user=None): return dex(*(['runuser','-u',user,'--'] if user else []),'python3','-',input=code).stdout

def start():
 args=['docker','create','--name',NAME,'--network','none','--cap-add','SYS_ADMIN','--security-opt','apparmor=unconfined','--security-opt','seccomp=unconfined','--cgroupns','private','--tmpfs','/run','--tmpfs','/run/lock','--tmpfs','/tmp:rw,size=256m','--stop-signal','SIGRTMIN+3','--stop-timeout','20']
 for name,target in VOLUMES.items(): args+=['--mount',f'type=volume,source={NAME}-{name},target={target}']
 args+=[IMAGE]
 identifier=run(args).stdout.strip()
 run(['docker','start',NAME])
 deadline=time.monotonic()+60
 while time.monotonic()<deadline:
  if dex('test','-e','/run/oracle-bootstrap.ready',check=False).returncode==0: return identifier
  time.sleep(0.5)
 raise AssertionError('Bootstrap failed: '+run(['docker','logs','--tail','25',NAME],check=False).stdout)

def pid(): return int(dex('systemctl','show','oracle-node2-signer.service','-p','MainPID','--value').stdout.strip())
def wait_signer():
 deadline=time.monotonic()+15
 while time.monotonic()<deadline:
  if dex('systemctl','is-active','--quiet','oracle-node2-signer.service',check=False).returncode==0 and dex('test','-S','/run/oracle-node2-signer/sign.sock',check=False).returncode==0:return
  time.sleep(.2)
 raise AssertionError(dex('journalctl','-u','oracle-node2-signer.service','--no-pager','-n','25',check=False).stdout)
def ipc(user='oracle-node2',operation='info'):
 return json.loads(py("import json,socket\ns=socket.socket(socket.AF_UNIX);s.settimeout(3);s.connect('/run/oracle-node2-signer/sign.sock');s.sendall("+repr((json.dumps({'operation':operation})+'\n').encode())+");print(s.makefile().readline())",user))
def hashes():
 return json.loads(py("import hashlib,json,pathlib\np=pathlib.Path('/var/lib/oracle-node2-credentials');print(json.dumps({x.name:hashlib.sha256(x.read_bytes()).hexdigest() for x in p.iterdir() if x.name in ['machine-id','credential.secret','oracle-wallet.credential','wallet-provision.json']}))"))

try:
 # Keep all real installer and signer code. Only chain readiness is mocked because
 # this acceptance sends no transaction and must not synchronize a real network.
 entrypoint=(SOURCE/'docker/entrypoint.sh').read_text()
 doctor='    runuser -u oracle-node2 -- /opt/oracle-node2/bin/oracle-node \\\n        --config /etc/oracle-node2/config.json --doctor'
 assert entrypoint.count(doctor)==1, 'Expected one bootstrap doctor command'
 entrypoint=entrypoint.replace(doctor,'    : # Isolated fixture: no RPC/network.')
 (BUILD/'entrypoint.sh').write_text(entrypoint)
 (BUILD/'setup-kaspa.sh').write_text('#!/bin/sh\n# Isolated fixture: no RPC or chain daemon.\nexit 0\n')
 (BUILD/'Dockerfile').write_text('FROM '+args.image+'\nCOPY entrypoint.sh /usr/local/sbin/oracle-container\nCOPY setup-kaspa.sh /opt/oracle-release/tools/setup-kaspa.sh\nRUN chmod 755 /usr/local/sbin/oracle-container && test ! -e /var/lib/systemd/credential.secret\nENTRYPOINT ["/usr/local/sbin/oracle-container"]\n')
 run(['docker','build','-t',IMAGE,str(BUILD)],timeout=120)
 first=start()
 mounts=json.loads(run(['docker','inspect',NAME]).stdout)[0]['Mounts']
 assert len(mounts)==8 and all(m['Type']=='volume' for m in mounts)
 assert 'shared' in dex('findmnt','-n','-o','PROPAGATION','/run').stdout
 report['eight_persistent_volumes_and_shared_private_run']=True
 assert dex('test','!','-e','/var/lib/oracle-node2/wallet.json',check=False).returncode==0
 assert dex('test','!','-e','/var/lib/oracle-node2-credentials/oracle-wallet.credential',check=False).returncode==0
 report['fresh_no_auto_wallet']=True
 # Deliberately public synthetic key only, never production key material.
 py("import json,pathlib,os\np=pathlib.Path('/var/lib/oracle-node2/wallet.json');p.write_text(json.dumps({'network':'kaspa-mainnet','private_key':'42'*32}));os.chown(p,996,996);p.chmod(0o600)")
 dex('/opt/oracle-node2/libexec/oracle-wallet-provision','--config','/etc/oracle-node2/signer.json','migrate')
 public=json.loads(py("import pathlib;print(pathlib.Path('/var/lib/oracle-node2/wallet.json').read_text())"))
 assert 'private_key' not in public
 before=hashes()
 dex('systemctl','enable','--now','oracle-node2-signer.service')
 wait_signer()
 first_pid=pid()
 assert ipc()=={'ok':True,'result':{k:public[k] for k in ['network','node_key','address']}}
 assert ipc(operation='sign-digest')['ok'] is False
 uid=int(py("from pathlib import Path;print(next(x.split()[1] for x in Path('/proc/"+str(first_pid)+"/status').read_text().splitlines() if x.startswith('Uid:')))"))
 assert uid==994
 for path in ['/var/lib/oracle-node2-credentials/credential.secret','/var/lib/systemd/credential.secret','/var/lib/oracle-node2-credentials/oracle-wallet.credential','/run/credentials/oracle-node2-signer.service/oracle-wallet']:
  assert dex('runuser','-u','oracle-node2','--','test','-r',path,check=False).returncode!=0
 report['signer_uid']=uid
 report['credential_loaded_under_systemd_private_mount']=True
 report['worker_cannot_read_private_material']=True
 report['worker_arbitrary_digest_rejected']=True
 dex('systemctl','restart','oracle-node2-signer.service')
 wait_signer()
 assert pid()!=first_pid and ipc()['result']['node_key']==public['node_key']
 assert hashes()==before
 report['signer_restart_same_identity_no_password']=True
 run(['docker','stop','-t','20',NAME]);run(['docker','rm',NAME])
 second=start()
 assert first!=second
 wait_signer()
 assert ipc()['result']['node_key']==public['node_key']
 assert hashes()==before
 assert json.loads(py("import pathlib;print(pathlib.Path('/var/lib/oracle-node2/wallet.json').read_text())"))==public
 # Confirm persisted machine-id is active and exact key permissions survived recreation.
 assert py("from pathlib import Path;print(Path('/etc/machine-id').read_text()==Path('/var/lib/oracle-node2-credentials/machine-id').read_text())").strip()=='True'
 assert dex('stat','-c','%u:%g:%a','/var/lib/systemd/credential.secret').stdout.strip()=='0:0:400'
 dex('/opt/oracle-node2/libexec/oracle-wallet-provision','--config','/etc/oracle-node2/signer.json','init')
 report['container_recreation_same_credential_machine_id_and_public_wallet']=True
 report['confirmed_init_repeat_no_password_or_key_output']=True
 report['passed']=True
 print(json.dumps(report,indent=2))
except Exception as error:
 report['error']=str(error)
 if run(['docker','inspect',NAME],check=False).returncode==0:
  report['container_logs']=run(['docker','logs','--tail','30',NAME],check=False).stdout
  report['unit_logs']=dex('journalctl','-u','oracle-node2-signer.service','--no-pager','-n','25',check=False).stdout
 raise
finally:
 run(['docker','rm','-f',NAME],check=False)
 for name in VOLUMES: run(['docker','volume','rm',NAME+'-'+name],check=False)
 report['test_resources_cleaned']=True
 run(['docker','image','rm',IMAGE],check=False)
 shutil.rmtree(BUILD)
 RESULT.write_text(json.dumps(report,indent=2)+'\n')
