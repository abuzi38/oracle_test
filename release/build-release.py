#!/usr/bin/env python3
"""Build locked service binaries and a signed, allowlisted Docker release archive."""

import argparse
import gzip
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
REQUIRED = {
    "images.tar",
    "bin/orakel-final",
    "bin/orakel-final-wallet",
    "lib/orakel_final.py",
    "deploy/credential-handoff",
    "deploy/indexer.yaml",
    "deploy/main.yaml",
    "deploy/signer.yaml",
}
OPTIONAL = {"README.md", "docs/OPERATIONS.md", "docs/RELEASE.md"}
MAX_ARCHIVE_BYTES = 2 * 1024 * 1024 * 1024
MAX_IMAGE_BYTES = 1536 * 1024 * 1024
MAX_FILE_BYTES = 100 * 1024 * 1024
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?\Z")
BINARIES = {
    "indexer": ("Indexer", "oracle-job-indexer", "target/release/oracle-job-indexer"),
    "main": ("Main", "oracle-main", "target/release/oracle-main"),
    "signer": ("Signer", "oracle-wallet-signer", "dist/oracle-wallet-signer"),
}


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(command, **kwargs):
    subprocess.run(command, check=True, **kwargs)


def staged_payload(stage):
    if not stage.is_dir() or stage.is_symlink():
        raise ValueError("stage must be a real directory")
    files = set()
    total_size = 0
    for path in stage.rglob("*"):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError(f"non-regular staged path: {path}")
        if path.is_file():
            name = path.relative_to(stage).as_posix()
            size = path.stat().st_size
            if size > (MAX_IMAGE_BYTES if name == "images.tar" else MAX_FILE_BYTES):
                raise ValueError(f"oversized staged file: {name}")
            total_size += size
            if total_size > MAX_ARCHIVE_BYTES:
                raise ValueError("staged release exceeds size limit")
            files.add(name)
    if not REQUIRED.issubset(files) or files - (REQUIRED | OPTIONAL):
        raise ValueError(
            f"invalid release payload: missing={sorted(REQUIRED - files)}, "
            f"unexpected={sorted(files - (REQUIRED | OPTIONAL))}"
        )
    return {name: sha256_file(stage / name) for name in sorted(files)}


def tar_member(name, source=None, data=None):
    info = tarfile.TarInfo(name)
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.mtime = 0
    info.mode = 0o755 if name.startswith("bin/") or name == "deploy/credential-handoff" else 0o644
    if source is not None:
        info.size = source.stat().st_size
    else:
        info.size = len(data)
    return info


def make_archive(stage_dir, output, manifest, signing_key=None, allow_unsigned=False):
    """Make a deterministic archive from a strictly allowlisted staging directory."""
    stage = Path(stage_dir)
    output = Path(output)
    if output.exists():
        raise ValueError(f"release archive already exists: {output}")
    if signing_key is None and not allow_unsigned:
        raise ValueError("a release signing key is required")
    if not isinstance(manifest, dict) or set(manifest) != {
        "format", "version", "platform", "schema", "images"
    } or manifest["format"] != 1 or manifest["platform"] != "linux/amd64" or not isinstance(
        manifest["version"], str
    ) or not VERSION.fullmatch(manifest["version"]):
        raise ValueError("invalid release manifest skeleton")
    payload = staged_payload(stage)
    complete = {**manifest, "payload": payload}
    manifest_data = (json.dumps(complete, sort_keys=True, indent=2) + "\n").encode()
    checksum_map = {**payload, "manifest.json": hashlib.sha256(manifest_data).hexdigest()}
    sums_data = "".join(
        f"{checksum_map[name]}  {name}\n" for name in sorted(checksum_map)
    ).encode("ascii")
    signature = None
    if signing_key is not None:
        with tempfile.TemporaryDirectory(prefix="orakel-sign-") as temp:
            sums_path = Path(temp) / "SHA256SUMS"
            sig_path = Path(temp) / "SHA256SUMS.sig"
            sums_path.write_bytes(sums_data)
            run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey",
                 str(signing_key), "-in", str(sums_path), "-out", str(sig_path)])
            signature = sig_path.read_bytes()
    output.parent.mkdir(parents=True, exist_ok=True)
    temporary = output.with_name(output.name + f".partial-{os.getpid()}")
    try:
        with temporary.open("wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as zipped:
                with tarfile.open(fileobj=zipped, mode="w") as archive:
                    for name in sorted(payload):
                        source = stage / name
                        with source.open("rb") as stream:
                            archive.addfile(tar_member(name, source=source), stream)
                    archive.addfile(tar_member("manifest.json", data=manifest_data),
                                    io_bytes(manifest_data))
                    archive.addfile(tar_member("SHA256SUMS", data=sums_data),
                                    io_bytes(sums_data))
                    if signature is not None:
                        archive.addfile(tar_member("SHA256SUMS.sig", data=signature),
                                        io_bytes(signature))
        if temporary.stat().st_size > MAX_ARCHIVE_BYTES:
            raise ValueError("compressed release exceeds size limit")
        os.replace(temporary, output)
    finally:
        temporary.unlink(missing_ok=True)
    return complete


def io_bytes(data):
    from io import BytesIO
    return BytesIO(data)


def build_binary(service, protoc):
    source_name, binary, _ = BINARIES[service]
    source = ROOT / source_name
    environment = os.environ.copy()
    if protoc:
        environment["PROTOC"] = str(protoc)
    run(["cargo", "+1.94.0", "build", "--locked", "--offline", "--release",
         "--bin", binary], cwd=source, env=environment)
    built = source / "target" / "release" / binary
    if not built.is_file():
        raise RuntimeError(f"missing built binary: {built}")
    return built


def build_images(stage, version, protoc):
    tags = []
    images = {}
    for service in BINARIES:
        source_name, binary_name, context_binary = BINARIES[service]
        binary = build_binary(service, protoc)
        tag = f"orakel-final-{service}:{version}"
        with tempfile.TemporaryDirectory(prefix=f"orakel-{service}-context-") as temp:
            context = Path(temp)
            destination = context / context_binary
            destination.parent.mkdir(parents=True)
            shutil.copyfile(binary, destination)
            shutil.copyfile(ROOT / source_name / "docker" / "Dockerfile",
                            context / "Dockerfile")
            run(["docker", "build", "--network", "none", "--tag", tag, "--file", str(context / "Dockerfile"),
                 str(context)])
        image_id = subprocess.check_output(
            ["docker", "image", "inspect", "--format", "{{.Id}}", tag], text=True
        ).strip()
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", image_id):
            raise RuntimeError(f"invalid image ID for {tag}: {image_id}")
        images[service] = {"tag": tag, "id": image_id}
        tags.append(tag)
    run(["docker", "save", "--output", str(stage / "images.tar"), *tags])
    return images


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--output", required=True, type=Path, help="output directory")
    parser.add_argument("--protoc", type=Path, help="protobuf compiler path")
    trust = parser.add_mutually_exclusive_group(required=True)
    trust.add_argument("--signing-key", type=Path, help="offline Ed25519 PEM key")
    trust.add_argument("--allow-unsigned", action="store_true", help="local testing only")
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() not in ("x86_64", "amd64"):
        parser.error("release builds require Linux x86-64")
    if not VERSION.fullmatch(args.version):
        parser.error("version must be SemVer without build metadata")
    protoc = args.protoc or os.environ.get("PROTOC") or shutil.which("protoc")
    if not protoc or not Path(protoc).is_file() or not os.access(protoc, os.X_OK):
        parser.error("protoc is required; install protobuf-compiler or pass --protoc")
    output = args.output.resolve() / f"orakel-final-2.0-v{args.version}-linux-x86_64.tar.gz"
    with tempfile.TemporaryDirectory(prefix="orakel-release-stage-") as temp:
        stage = Path(temp)
        files = REQUIRED - {"images.tar"}
        files |= {name for name in OPTIONAL if (ROOT / name).is_file()}
        for name in sorted(files):
            source = ROOT / name
            if not source.is_file() or source.is_symlink():
                parser.error(f"missing safe release file: {source}")
            destination = stage / name
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, destination)
        images = build_images(stage, args.version, protoc)
        manifest = {"format": 1, "version": args.version, "platform": "linux/amd64",
                    "schema": {"indexer": 1, "main": 2}, "images": images}
        make_archive(stage, output, manifest, args.signing_key, args.allow_unsigned)
        verification = [sys.executable, str(ROOT / "release" / "verify-release.py"),
                        "--archive", str(output)]
        if args.signing_key:
            public = Path(temp) / "release.pub"
            with public.open("wb") as stream:
                subprocess.run(["openssl", "pkey", "-in", str(args.signing_key), "-pubout"],
                               stdout=stream, check=True)
            verification.extend(["--public-key", str(public)])
        else:
            verification.append("--allow-unsigned")
        run(verification)
    print(output)
    return 0


if __name__ == "__main__":
    sys.exit(main())
