"""Release installation with immutable images and durable external state."""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
import platform
import re
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from pathlib import Path, PurePosixPath

VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?\Z")
SHA = re.compile(r"[0-9a-f]{64}\Z")
SERVICES = ("indexer", "signer", "main")
STATE = "/etc/orakel-final/state.json"
ENV = "/etc/orakel-final/runtime.env"
CURRENT = "/opt/orakel-final/current"
RELEASES = "/opt/orakel-final/releases"
INDEXER_DATA = "/var/orakel/persistent/oracle-job-indexer"
MAIN_DATA = "/var/orakel/persistent/oracle-main"
CREDENTIAL = "/var/lib/oracle-node2-credentials/oracle-wallet.credential"
SIGNER_CONFIG = "/etc/oracle-wallet-signer/config.json"
INDEXER_CONFIG = "/etc/orakel-final/indexer.json"
MAIN_CONFIG = "/var/orakel/persistent/oracle-main/config.json"
SOCKET = "/run/oracle-wallet/signer.sock"
MAX_ARCHIVE_BYTES = 8 * 1024**3
MAX_IMAGE_BYTES = 8 * 1024**3
MAX_SMALL_BYTES = 4 * 1024**2
PAYLOAD = {"images.tar", "bin/orakel-final", "bin/orakel-final-wallet", "lib/orakel_final.py",
           "deploy/credential-handoff", "deploy/indexer.yaml", "deploy/main.yaml", "deploy/signer.yaml"}
OPTIONAL_PAYLOAD = {"README.md", "docs/OPERATIONS.md", "docs/RELEASE.md"}
ORACLE_CONTAINERS = {"oracle-main-main-1", "oracle-wallet-signer-signer-1", "oracle-job-indexer-indexer-1"}


class InstallError(Exception):
    pass


def at(root: Path, absolute: str) -> Path:
    return root / absolute.lstrip("/")


def run(*command: str, check: bool = True, **kwargs):
    return subprocess.run(command, check=check, text=True, **kwargs)


def digest(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def copy_archive(archive: str, work: Path) -> Path:
    if not archive.startswith("https://"):
        result = Path(archive).resolve()
        if not result.is_file():
            raise InstallError("release archive does not exist")
        if result.stat().st_size > MAX_ARCHIVE_BYTES:
            raise InstallError("release archive exceeds size limit")
        return result
    result = work / "release.tar.gz"
    request = urllib.request.Request(archive)
    with urllib.request.urlopen(request, timeout=60) as response, result.open("wb") as target:
        total = 0
        for chunk in iter(lambda: response.read(1024 * 1024), b""):
            total += len(chunk)
            if total > MAX_ARCHIVE_BYTES:
                raise InstallError("release download exceeds size limit")
            target.write(chunk)
    return result


def _safe_member(name: str) -> bool:
    path = PurePosixPath(name)
    return bool(name) and "\\" not in name and name == str(path) and not path.is_absolute() and all(part not in ("", ".", "..") for part in path.parts)


def unpack_verified(archive: Path, work: Path, public_key: Path | None, fixture: bool) -> tuple[dict, Path]:
    stage = work / "unpacked"
    stage.mkdir()
    names = set()
    total_size = 0
    allowed = PAYLOAD | OPTIONAL_PAYLOAD | {"manifest.json", "SHA256SUMS", "SHA256SUMS.sig"}
    try:
        with tarfile.open(archive, "r:gz") as tar:
            for member in tar:
                if not member.isfile() or not _safe_member(member.name) or member.name in names:
                    raise InstallError("release contains unsafe or duplicate member")
                if member.name not in allowed:
                    raise InstallError("release contains a file outside the package allowlist")
                limit = MAX_IMAGE_BYTES if member.name == "images.tar" else MAX_SMALL_BYTES
                total_size += member.size
                if member.size > limit or total_size > MAX_IMAGE_BYTES + 16 * MAX_SMALL_BYTES:
                    raise InstallError("release member exceeds size limit")
                names.add(member.name)
                target = stage / member.name
                target.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(member) as source, target.open("wb") as output:
                    shutil.copyfileobj(source, output, 1024 * 1024)
    except (OSError, tarfile.TarError) as error:
        raise InstallError(f"release archive is invalid: {error}") from error
    required = {"manifest.json", "SHA256SUMS"}
    if not required <= names:
        raise InstallError("release manifest or checksums are missing")
    manifest = json.loads((stage / "manifest.json").read_text())
    payload = manifest.get("payload")
    if not isinstance(payload, dict) or set(payload) != names - required - {"SHA256SUMS.sig"}:
        raise InstallError("release payload differs from manifest")
    if not PAYLOAD <= set(payload) or set(payload) - (PAYLOAD | OPTIONAL_PAYLOAD):
        raise InstallError("release contains a file outside the package allowlist")
    if manifest.get("format") != 1 or manifest.get("platform") != "linux/amd64":
        raise InstallError("unsupported release format or platform")
    if not isinstance(manifest.get("version"), str) or not VERSION.fullmatch(manifest["version"]):
        raise InstallError("invalid release version")
    if manifest.get("schema") != {"indexer": 1, "main": 2}:
        raise InstallError("unsupported database schema")
    images = manifest.get("images")
    if not isinstance(images, dict) or set(images) != set(SERVICES):
        raise InstallError("release image set is incomplete")
    for service, image in images.items():
        if image.get("tag") != f"orakel-final-{service}:{manifest['version']}":
            raise InstallError("release image tag is invalid")
        image_id = image.get("id", "")
        if not isinstance(image_id, str) or not image_id.startswith("sha256:") or not SHA.fullmatch(image_id[7:]):
            raise InstallError("release image ID is invalid")
    expected_lines = []
    for name in sorted(["manifest.json", *payload]):
        actual = digest(stage / name)
        if name in payload and payload[name] != actual:
            raise InstallError(f"release checksum mismatch: {name}")
        expected_lines.append(f"{actual}  {name}\n")
    if (stage / "SHA256SUMS").read_text() != "".join(expected_lines):
        raise InstallError("release checksum list is invalid")
    if not fixture:
        if public_key is None or not public_key.is_file() or "SHA256SUMS.sig" not in names:
            raise InstallError("a trusted release public key and signature are required")
        result = run("openssl", "pkeyutl", "-verify", "-pubin", "-inkey", str(public_key),
                     "-rawin", "-in", str(stage / "SHA256SUMS"), "-sigfile", str(stage / "SHA256SUMS.sig"),
                     check=False, capture_output=True)
        if result.returncode:
            raise InstallError("release signature verification failed")
    return manifest, stage


def write_atomic(path: Path, content: str, mode: int = 0o644, *,
                 owner: tuple[int, int] | None = None) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=".orakel-", dir=path.parent)
    try:
        with os.fdopen(fd, "w") as stream:
            stream.write(content)
            stream.flush()
            if owner is not None:
                os.fchown(stream.fileno(), *owner)
            os.fchmod(stream.fileno(), mode)
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def json_file(path: Path) -> dict:
    return json.loads(path.read_text())


def check_host(root: Path) -> None:
    if root != Path("/"):
        return
    if os.geteuid() != 0:
        raise InstallError("root is required")
    if platform.system() != "Linux" or platform.machine() not in ("x86_64", "amd64"):
        raise InstallError("Linux x86-64 is required")
    for command in ("docker", "systemctl", "systemd-creds", "openssl"):
        if shutil.which(command) is None:
            raise InstallError(f"required program missing: {command}")
    run("docker", "compose", "version", stdout=subprocess.DEVNULL)


def image_preflight(manifest: dict, stage: Path, root: Path) -> None:
    if root != Path("/"):
        return
    run("docker", "load", "--input", str(stage / "images.tar"), stdout=subprocess.DEVNULL)
    for image in manifest["images"].values():
        actual = run("docker", "image", "inspect", "--format", "{{.Id}}", image["tag"],
                     capture_output=True).stdout.strip()
        if actual != image["id"]:
            raise InstallError("loaded image ID differs from release manifest")
    # An older Main can reject newer policy fields during rollback. Check the
    # candidate on a disposable journal before stopping any working service.
    config_path = at(root, MAIN_CONFIG)
    if config_path.is_file():
        preflight_main(root, json_file(config_path), image=manifest["images"]["main"]["id"])
    with tempfile.TemporaryDirectory(prefix="orakel-indexer-check-") as temp:
        config = Path(temp) / "config.json"
        config.write_text(json.dumps({"rpc_endpoint": "127.0.0.1:16110", "database": "/data/jobs.sqlite3", "poll_ms": 1000}))
        os.chmod(config, 0o644)
        run("docker", "run", "--rm", "--network", "host", "--mount",
            f"type=bind,src={config},dst=/etc/oracle-job-indexer/config.json,readonly",
            manifest["images"]["indexer"]["tag"], "check")


def unit(service: str, docker_path: str | None = None) -> str:
    docker_path = docker_path or shutil.which("docker") or "/usr/bin/docker"
    image = service
    dependencies = "Requires=orakel-final-indexer.service orakel-final-signer.service\nAfter=orakel-final-indexer.service orakel-final-signer.service\n" if service == "main" else ""
    credential = "" if service != "signer" else (
        "LoadCredentialEncrypted=oracle-wallet:/var/lib/oracle-node2-credentials/oracle-wallet.credential\n"
        "RuntimeDirectory=oracle-wallet-signer\nRuntimeDirectoryMode=0700\n"
        "ExecStartPre=/usr/local/libexec/orakel-final-credential prepare %d/oracle-wallet /run/oracle-wallet-signer /run/oracle-wallet 10002 10003\n"
        "ExecStopPost=/usr/local/libexec/orakel-final-credential cleanup /run/oracle-wallet-signer /run/oracle-wallet\n"
    )
    condition = {"main": MAIN_CONFIG, "signer": CREDENTIAL, "indexer": INDEXER_CONFIG}[service]
    return (f"[Unit]\nDescription=Orakel Final {service}\nRequires=docker.service\nAfter=docker.service network-online.target\nWants=network-online.target\n{dependencies}ConditionPathExists={condition}\n"
            f"[Service]\nType=exec\nEnvironmentFile={ENV}\n{credential}ExecStart={docker_path} compose -f {CURRENT}/deploy/{image}.yaml up --no-build --pull never --exit-code-from {service}\n"
            f"ExecStop={docker_path} compose -f {CURRENT}/deploy/{image}.yaml down\nRestart=on-failure\nRestartSec=2\nTimeoutStopSec=180\nUMask=0077\nLimitCORE=0\nNoNewPrivileges=yes\n"
            "[Install]\nWantedBy=multi-user.target\n")


def runtime_env(manifest: dict) -> str:
    image = manifest["images"]
    values = {
        "ORAKEL_INDEXER_IMAGE": image["indexer"]["tag"],
        "ORAKEL_MAIN_IMAGE": image["main"]["tag"],
        "ORAKEL_SIGNER_IMAGE": image["signer"]["tag"],
        "ORAKEL_INDEXER_DATA": INDEXER_DATA,
        "ORAKEL_MAIN_DATA": MAIN_DATA,
        "ORAKEL_INDEXER_CONFIG": INDEXER_CONFIG,
        "ORAKEL_MAIN_CONFIG": MAIN_CONFIG,
        "ORAKEL_SIGNER_CONFIG": SIGNER_CONFIG,
    }
    return "".join(f"{key}={value}\n" for key, value in values.items())


def stopped_old_services() -> None:
    # Exact legacy projects only. The site indexer is a separate project.
    for config in ("/var/orakel/Orakel 2.0/Main/docker/compose.yaml",
                   "/var/orakel/Orakel 2.0/Indexer/docker/compose.yaml"):
        if Path(config).exists():
            run("docker", "compose", "-f", config, "down")
    run("systemctl", "stop", "oracle-wallet-signer.service", check=False)
    assert_oracle_containers_stopped()


def assert_oracle_containers_stopped() -> None:
    active = set(run("docker", "ps", "--format", "{{.Names}}", capture_output=True).stdout.splitlines())
    remaining = sorted(active & ORACLE_CONTAINERS)
    if remaining:
        raise InstallError(f"Oracle containers are still running: {', '.join(remaining)}")


def restart_old_services() -> None:
    config = "/var/orakel/Orakel 2.0/Indexer/docker/compose.yaml"
    if Path(config).exists():
        run("docker", "compose", "-f", config, "up", "-d", "--no-build", check=False)
    run("systemctl", "start", "oracle-wallet-signer.service", check=False)
    config = "/var/orakel/Orakel 2.0/Main/docker/compose.yaml"
    if Path(config).exists():
        run("docker", "compose", "-f", config, "up", "-d", "--no-build", check=False)
    deadline = time.monotonic() + 30
    while True:
        unit = run("systemctl", "is-active", "oracle-wallet-signer.service",
                   check=False, capture_output=True)
        container = run("docker", "inspect", "--format", "{{.Name}} {{.State.Running}}",
                        "oracle-wallet-signer-signer-1", check=False, capture_output=True)
        if (unit.returncode == 0 and container.returncode == 0
                and container.stdout.strip() == "/oracle-wallet-signer-signer-1 true"
                and signer_socket_ready()):
            return
        if time.monotonic() >= deadline:
            raise InstallError("previous Oracle signer did not become ready after rollback")
        time.sleep(0.5)


def stop_new_services() -> None:
    for name in ("main", "signer", "indexer"):
        run("systemctl", "stop", f"orakel-final-{name}.service", check=False)
    assert_oracle_containers_stopped()


def signer_socket_ready() -> bool:
    if not Path(SOCKET).is_socket():
        return False
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
            connection.settimeout(0.5)
            connection.connect(SOCKET)
        return True
    except OSError:
        return False


def disable_new_services() -> None:
    for name in SERVICES:
        run("systemctl", "disable", f"orakel-final-{name}.service", check=False)


def start_new_services(has_main: bool) -> None:
    images = json_file(Path(CURRENT) / "manifest.json")["images"]
    containers = {"indexer": "oracle-job-indexer-indexer-1",
                  "signer": "oracle-wallet-signer-signer-1",
                  "main": "oracle-main-main-1"}
    for name in ("indexer", "signer") + (("main",) if has_main else ()):
        run("systemctl", "enable", "--now", f"orakel-final-{name}.service")
        deadline = time.monotonic() + 30
        while True:
            result = run("systemctl", "is-active", f"orakel-final-{name}.service", check=False, capture_output=True)
            container = run("docker", "inspect", "--format", "{{.Name}} {{.Image}} {{.State.Running}}",
                            containers[name], check=False, capture_output=True)
            expected = f"/{containers[name]} {images[name]['id']} true"
            if (result.returncode == 0 and container.returncode == 0
                    and container.stdout.strip() == expected
                    and (name != "signer" or signer_socket_ready())):
                break
            if time.monotonic() >= deadline:
                raise InstallError(f"{name} service did not become ready")
            time.sleep(0.5)


def install(args: argparse.Namespace) -> None:
    root = Path(args.root).resolve()
    fixture = root != Path("/")
    check_host(root)
    with tempfile.TemporaryDirectory(prefix="orakel-release-") as temp:
        work = Path(temp)
        archive = copy_archive(args.release, work)
        key = Path(args.public_key) if args.public_key else None
        if not fixture and args.command in ("update", "rollback") and key is None:
            key = at(root, "/etc/orakel-final/release-public-key.pem")
        manifest, stage = unpack_verified(archive, work, key, fixture)
        state_path = at(root, STATE)
        old = json_file(state_path) if state_path.exists() else None
        if args.command in ("update", "rollback") and old is None:
            raise InstallError("installation state is missing")
        if args.command in ("install", "adopt") and old is not None:
            raise InstallError("already installed; use update")
        if old is not None and old.get("schema") != manifest["schema"]:
            raise InstallError("database schema is incompatible with this release")
        if old is not None:
            old_number = tuple(int(part) for part in old["version"].split("-")[0].split("."))
            new_number = tuple(int(part) for part in manifest["version"].split("-")[0].split("."))
            if args.command == "update" and new_number <= old_number:
                raise InstallError("update version must be newer")
            if args.command == "rollback" and new_number >= old_number:
                raise InstallError("rollback version must be older")
            pinned = at(root, "/etc/orakel-final/release-public-key.pem")
            if not fixture and key is not None and pinned.is_file() and key.read_bytes() != pinned.read_bytes():
                raise InstallError("update public key differs from the pinned key")
        if args.command == "adopt" and not fixture and not at(root, CREDENTIAL).is_file():
            raise InstallError("existing encrypted Oracle wallet is missing")
        if not fixture and args.command == "install" and old is None:
            active = run("docker", "ps", "--format", "{{.Names}}", capture_output=True).stdout.splitlines()
            if set(active) & {"oracle-main-main-1", "oracle-wallet-signer-signer-1", "oracle-job-indexer-indexer-1"}:
                raise InstallError("legacy services are running; use adopt")
        if args.wallet_import_fd is not None and (args.command != "install" or at(root, CREDENTIAL).exists()):
            raise InstallError("wallet import is only allowed during fresh installation without a wallet")
        image_preflight(manifest, stage, root)
        destination = at(root, f"{RELEASES}/{manifest['version']}")
        if destination.exists():
            if not (destination / "manifest.json").is_file() or digest(destination / "manifest.json") != digest(stage / "manifest.json"):
                raise InstallError("release version is already staged with different content")
            for member, expected in manifest["payload"].items():
                if member == "images.tar":
                    continue
                target = destination / member
                if not target.is_file() or digest(target) != expected:
                    raise InstallError(f"staged release payload is missing or damaged: {member}")
        else:
            destination.mkdir(parents=True)
            for member in manifest["payload"]:
                if member == "images.tar":
                    continue
                target = destination / member
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(stage / member, target)
                if member.startswith("bin/") or member == "deploy/credential-handoff":
                    target.chmod(0o755)
            shutil.copyfile(stage / "manifest.json", destination / "manifest.json")
        if fixture:
            _activate_fixture(root, manifest, old)
            return
        _activate_host(root, manifest, old, destination, key, args.command, args.wallet_import_fd)


def _switch_current(root: Path, version: str) -> None:
    current = at(root, CURRENT)
    current.parent.mkdir(parents=True, exist_ok=True)
    temporary = current.with_name(".current-next")
    temporary.unlink(missing_ok=True)
    temporary.symlink_to(f"releases/{version}")
    os.replace(temporary, current)


def _activate_fixture(root: Path, manifest: dict, old: dict | None) -> None:
    _switch_current(root, manifest["version"])
    write_atomic(at(root, ENV), runtime_env(manifest))
    state = {"version": manifest["version"], "schema": manifest["schema"],
             "wallet_setup_required": not at(root, CREDENTIAL).exists(),
             "main_enabled": at(root, MAIN_CONFIG).exists()}
    write_atomic(at(root, STATE), json.dumps(state, sort_keys=True) + "\n", 0o600)


def _activate_host(root: Path, manifest: dict, old: dict | None, destination: Path,
                   key: Path | None, command: str, wallet_import_fd: int | None) -> None:
    if old is None:
        for path, uid, gid in ((INDEXER_DATA, 10001, 10001), (MAIN_DATA, 10001, 10003)):
            directory = at(root, path)
            if not directory.exists():
                directory.mkdir(parents=True, mode=0o750)
                os.chown(directory, uid, gid)
        indexer_config = at(root, INDEXER_CONFIG)
        if not indexer_config.exists():
            write_atomic(indexer_config, json.dumps({"rpc_endpoint": "127.0.0.1:16110", "database": "/data/jobs.sqlite3", "poll_ms": 1000}) + "\n")
        if not at(root, CREDENTIAL).exists() and at(root, MAIN_CONFIG).exists() and wallet_import_fd is None:
            raise InstallError("Main has a wallet identity but its credential is missing; import the existing wallet")
        command_line = [str(destination / "bin/orakel-final-wallet"), "provision", "--root", "/",
                        "--mode", "auto", "--image", manifest["images"]["signer"]["tag"]]
        if wallet_import_fd is not None:
            command_line += ["--import-fd", str(wallet_import_fd)]
        run(*command_line, pass_fds=(wallet_import_fd,) if wallet_import_fd is not None else ())
        if not at(root, SIGNER_CONFIG).is_file():
            raise InstallError("wallet exists but signer identity configuration is missing")
        if key is not None:
            write_atomic(at(root, "/etc/orakel-final/release-public-key.pem"), key.read_text(), 0o644)
    has_main = at(root, MAIN_CONFIG).is_file()
    if has_main:
        signer_key = json_file(at(root, SIGNER_CONFIG)).get("expected_public_key_hex")
        main_key = json_file(at(root, MAIN_CONFIG)).get("node_key")
        if signer_key != main_key:
            raise InstallError("Main configuration belongs to a different wallet")
    old_version = old["version"] if old else None
    old_env = at(root, ENV).read_text() if at(root, ENV).exists() else None
    old_signer_enabled = False
    if old:
        stop_new_services()
    elif command == "adopt":
        old_signer_enabled = run("systemctl", "is-enabled", "oracle-wallet-signer.service",
                                 check=False, capture_output=True).returncode == 0
    try:
        if command == "adopt":
            stopped_old_services()
            run("systemctl", "disable", "oracle-wallet-signer.service")
        _switch_current(root, manifest["version"])
        write_atomic(at(root, ENV), runtime_env(manifest))
        for name in SERVICES:
            write_atomic(at(root, f"/etc/systemd/system/orakel-final-{name}.service"), unit(name))
        helper = at(root, "/usr/local/libexec/orakel-final-credential")
        helper.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(destination / "deploy/credential-handoff", helper)
        helper.chmod(0o755)
        run("systemctl", "daemon-reload")
        start_new_services(has_main)
    except Exception:
        try:
            stop_new_services()
        except InstallError as stop_error:
            disable_new_services()
            raise InstallError("new Oracle containers could not be stopped; refusing to restart the previous release") from stop_error
        if old is None:
            disable_new_services()
        if old_version:
            _switch_current(root, old_version)
            if old_env is not None:
                write_atomic(at(root, ENV), old_env)
            run("systemctl", "daemon-reload", check=False)
            start_new_services(bool(old.get("main_enabled")))
        elif command == "adopt":
            if old_signer_enabled:
                run("systemctl", "enable", "oracle-wallet-signer.service", check=False)
            restart_old_services()
        raise
    state = {"version": manifest["version"], "schema": manifest["schema"],
             "wallet_setup_required": False, "main_enabled": has_main}
    write_atomic(at(root, STATE), json.dumps(state, sort_keys=True) + "\n", 0o600)


def status(args: argparse.Namespace) -> None:
    root = Path(args.root).resolve()
    path = at(root, STATE)
    if not path.exists():
        raise InstallError("installation state is missing")
    state = json_file(path)
    config = at(root, MAIN_CONFIG)
    if config.is_file():
        state.update(reward_status(json_file(config).get("min_reward_sompi", SOMPI_PER_KAS)))
    if root == Path("/"):
        state["services"] = {}
        for service in SERVICES:
            result = run("systemctl", "is-active", f"orakel-final-{service}.service",
                         check=False, capture_output=True)
            state["services"][service] = result.stdout.strip()
    print(json.dumps(state, sort_keys=True))


def signer_request(request: dict) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(120)
        conn.connect(SOCKET)
        conn.sendall(json.dumps(request, separators=(",", ":")).encode() + b"\n")
        response = b""
        while not response.endswith(b"\n"):
            chunk = conn.recv(65536)
            if not chunk:
                raise InstallError("signer closed the connection")
            response += chunk
            if len(response) > 4_194_304:
                raise InstallError("signer response exceeds limit")
    result = json.loads(response)
    if result.get("ok") is not True:
        raise InstallError(f"signer request failed: {result.get('error')}")
    return result["result"]


def wallet_call(args: argparse.Namespace) -> None:
    root = Path(args.root).resolve()
    if root != Path("/"):
        raise InstallError("wallet-call requires the live root")
    check_host(root)
    request_path = Path(args.request)
    if request_path.stat().st_size > MAX_SMALL_BYTES:
        raise InstallError("wallet request exceeds size limit")
    request = json_file(request_path)
    allowed = {"identity", "receive_address", "balances", "send_kas", "send_token",
               "stake_deposit", "stake_topup", "stake_withdraw_partial", "stake_withdraw",
               "stake_reclaim", "stake_descriptor"}
    if not isinstance(request, dict) or request.get("operation") not in allowed:
        raise InstallError("unsupported wallet operation")
    print(json.dumps(signer_request(request), sort_keys=True))


SOMPI_PER_KAS = 100_000_000
MAX_REWARD_SOMPI = 2_900_000_000_000_000_000
REWARD_HELP = "Minimum reward in KAS (0.00000001 to 29000000000, up to 8 decimal places)"


def parse_reward(text: str) -> int:
    if not re.fullmatch(r"[0-9]{1,11}(?:[.][0-9]{1,8})?", text):
        raise InstallError(REWARD_HELP)
    whole, _, fraction = text.partition(".")
    amount = int(whole) * SOMPI_PER_KAS + int(fraction.ljust(8, "0"))
    if not 1 <= amount <= MAX_REWARD_SOMPI:
        raise InstallError(REWARD_HELP)
    return amount


def reward_status(amount: int) -> dict:
    if type(amount) is not int or not 1 <= amount <= MAX_REWARD_SOMPI:
        raise InstallError("invalid configured min_reward_sompi")
    whole, fraction = divmod(amount, SOMPI_PER_KAS)
    return {"min_reward_sompi": amount, "min_reward_kas": f"{whole}.{fraction:08d}"}


def preflight_main(root: Path, config: dict, *, image: str | None = None) -> None:
    if root == Path("/"):
        with tempfile.TemporaryDirectory(prefix="orakel-main-config-") as temp:
            path = Path(temp) / "config.json"
            path.write_text(json.dumps(config))
            os.chown(path, 10001, 10003)
            path.chmod(0o600)
            os.chown(temp, 10001, 10003)
            if image is None:
                # Private updates may pin the running Main tag independently of the manifest.
                settings = at(root, ENV).read_text().splitlines()
                tags = [line.split("=", 1)[1] for line in settings if line.startswith("ORAKEL_MAIN_IMAGE=")]
                if len(tags) != 1 or not tags[0] or tags[0].startswith("-"):
                    raise InstallError("missing or ambiguous Main image")
                image = tags[0]
            run("docker", "run", "--rm", "--pull", "never", "--network", "none", "--mount",
                f"type=bind,src={path},dst=/etc/oracle-main/config.json,readonly",
                "--mount", f"type=bind,src={temp},dst=/data",
                image, "status", stdout=subprocess.DEVNULL)


def set_min_reward(args: argparse.Namespace) -> None:
    amount = parse_reward(args.kas)
    root = Path(args.root).resolve()
    check_host(root)
    target = at(root, MAIN_CONFIG)
    directory = os.open(target.parent, os.O_DIRECTORY | os.O_RDONLY)
    try:
        # Keep concurrent setters serialized across atomic inode replacement.
        fcntl.flock(directory, fcntl.LOCK_EX)
        info = target.lstat()
        if not stat.S_ISREG(info.st_mode):
            raise InstallError("expected a regular Main configuration file")
        config = json_file(target)
        if not isinstance(config, dict):
            raise InstallError("invalid Main configuration")
        config["min_reward_sompi"] = amount
        preflight_main(root, config)
        current = target.lstat()
        if not os.path.samestat(info, current) or current.st_ctime_ns != info.st_ctime_ns:
            raise InstallError("Main configuration changed during validation")
        write_atomic(target, json.dumps(config, indent=2, allow_nan=False) + "\n",
                     stat.S_IMODE(info.st_mode), owner=(info.st_uid, info.st_gid))
        os.fsync(directory)
    finally:
        os.close(directory)
    print(json.dumps(dict(reward_status(amount), next_step=(
        "After active jobs finish, run systemctl restart orakel-final-main.service "
        "to apply the configured minimum.")), sort_keys=True))


def activate(args: argparse.Namespace) -> None:
    amount = parse_reward(args.min_reward_kas)
    root = Path(args.root).resolve()
    check_host(root)
    state = json_file(at(root, STATE))
    descriptor = json_file(Path(args.descriptor))
    if root == Path("/"):
        descriptor = signer_request({"operation": "stake_descriptor", "stake_descriptor": descriptor})["stake_descriptor"]
    public_key = json_file(at(root, SIGNER_CONFIG))["expected_public_key_hex"]
    if descriptor.get("node_key") != public_key:
        raise InstallError("stake descriptor belongs to another wallet")
    if not str(descriptor.get("original_birth_daa", "")).isdigit() or int(descriptor["original_birth_daa"]) <= 0:
        raise InstallError("stake descriptor has no accepted original birth DAA")
    if at(root, MAIN_CONFIG).exists():
        raise InstallError("Main configuration already exists")
    config = {"indexer_db": "/indexer/jobs.sqlite3", "journal_db": "/data/main.sqlite",
              "signer_socket": SOCKET, "rpc_address": "127.0.0.1:16110", "node_key": public_key,
              "stake_descriptor": descriptor, "source_credentials_path": None,
              "min_reward_sompi": amount, "max_fee_sompi": 100_000_000, "poll_interval_ms": 250,
              "lanes": {"api": 8, "rpc": 4, "signer": 8, "ready": 512}}
    preflight_main(root, config)
    target = at(root, MAIN_CONFIG)
    try:
        write_atomic(target, json.dumps(config, indent=2) + "\n", 0o640)
        if root == Path("/"):
            os.chown(target, 10001, 10003)
            run("systemctl", "enable", "--now", "orakel-final-main.service")
            active = run("systemctl", "is-active", "orakel-final-main.service",
                         check=False, capture_output=True)
            if active.returncode:
                raise InstallError("Main service did not become active")
        state["main_enabled"] = True
        write_atomic(at(root, STATE), json.dumps(state, sort_keys=True) + "\n", 0o600)
    except Exception:
        if root == Path("/"):
            run("systemctl", "stop", "orakel-final-main.service", check=False)
            run("systemctl", "disable", "orakel-final-main.service", check=False)
        target.unlink(missing_ok=True)
        raise


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Orakel Final release manager")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("install", "adopt", "update", "rollback"):
        command = sub.add_parser(name)
        command.add_argument("--release", required=True, help="local archive or HTTPS GitHub Release asset URL")
        command.add_argument("--root", default="/")
        command.add_argument("--public-key", help="trusted release Ed25519 public key PEM")
        command.add_argument("--wallet-import-fd", type=int, help="existing wallet key from an open file descriptor")
        command.set_defaults(action=install)
    command = sub.add_parser("status")
    command.add_argument("--root", default="/")
    command.set_defaults(action=status)
    command = sub.add_parser("activate")
    command.add_argument("--root", default="/")
    command.add_argument("--descriptor", required=True)
    command.add_argument("--min-reward-kas", default="1", help=REWARD_HELP + " (default 1)")
    command.set_defaults(action=activate)
    command = sub.add_parser("set-min-reward", help="configure the reward floor without restarting Main",
                             description="After active jobs finish, run systemctl restart orakel-final-main.service.")
    command.add_argument("--root", default="/")
    command.add_argument("--kas", required=True, help=REWARD_HELP)
    command.set_defaults(action=set_min_reward)
    command = sub.add_parser("wallet-call", help="send one explicit root-only wallet request to the signer")
    command.add_argument("--root", default="/")
    command.add_argument("--request", required=True)
    command.set_defaults(action=wallet_call)
    args = parser.parse_args(argv)
    try:
        args.action(args)
        return 0
    except (InstallError, OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"orakel-final: {error}", file=sys.stderr)
        return 1
