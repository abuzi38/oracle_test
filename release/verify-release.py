#!/usr/bin/env python3
"""Verify an Orakel Final release without extracting or loading its images."""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path, PurePosixPath


VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?\Z")
HEX = re.compile(r"[0-9a-f]{64}\Z")
SERVICES = ("indexer", "main", "signer")
REQUIRED_PAYLOAD = {
    "images.tar", "bin/orakel-final", "bin/orakel-final-wallet",
    "lib/orakel_final.py", "deploy/credential-handoff", "deploy/indexer.yaml",
    "deploy/main.yaml", "deploy/signer.yaml",
}
OPTIONAL_PAYLOAD = {"README.md", "docs/OPERATIONS.md", "docs/RELEASE.md"}
MAX_ARCHIVE_BYTES = 2 * 1024 * 1024 * 1024
MAX_IMAGE_BYTES = 1536 * 1024 * 1024
MAX_FILE_BYTES = 100 * 1024 * 1024


def fail(message):
    raise ValueError(message)


def safe_path(name):
    path = PurePosixPath(name)
    if not name or name.startswith("/") or "\\" in name or any(
        part in ("", ".", "..") for part in name.split("/")
    ) or str(path) != name:
        fail(f"unsafe archive path: {name!r}")


def read_small(archive, member, limit):
    if member.size > limit:
        fail(f"oversized metadata: {member.name}")
    stream = archive.extractfile(member)
    if stream is None:
        fail(f"unreadable member: {member.name}")
    with stream:
        return stream.read(limit + 1)


def hash_member(archive, member):
    digest = hashlib.sha256()
    stream = archive.extractfile(member)
    if stream is None:
        fail(f"unreadable member: {member.name}")
    with stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_sums(data):
    try:
        lines = data.decode("ascii").splitlines(keepends=True)
    except UnicodeDecodeError as error:
        fail(f"invalid SHA256SUMS encoding: {error}")
    if not lines or any(not line.endswith("\n") for line in lines):
        fail("SHA256SUMS needs newline-terminated entries")
    entries = {}
    for line in lines:
        if not re.fullmatch(r"[0-9a-f]{64}  [^\n]+\n", line):
            fail("malformed SHA256SUMS entry")
        digest, name = line[:-1].split("  ", 1)
        safe_path(name)
        if name in entries:
            fail(f"duplicate SHA256SUMS entry: {name}")
        entries[name] = digest
    if list(entries) != sorted(entries):
        fail("SHA256SUMS entries must be sorted")
    return entries


def validate_manifest(manifest):
    if not isinstance(manifest, dict) or set(manifest) != {
        "format", "version", "platform", "schema", "images", "payload"
    }:
        fail("invalid manifest fields")
    version = manifest["version"]
    if manifest["format"] != 1 or not isinstance(version, str) or not VERSION.fullmatch(version):
        fail("unsupported release format or version")
    if manifest["platform"] != "linux/amd64":
        fail("unsupported platform")
    if manifest["schema"] != {"indexer": 1, "main": 2}:
        fail("unsupported database schema declaration")
    images = manifest["images"]
    if not isinstance(images, dict) or set(images) != set(SERVICES):
        fail("exactly three service images are required")
    for service in SERVICES:
        image = images[service]
        if not isinstance(image, dict) or set(image) != {"tag", "id"}:
            fail(f"invalid {service} image metadata")
        if image["tag"] != f"orakel-final-{service}:{version}" or not isinstance(
            image["id"], str
        ) or not image["id"].startswith("sha256:") or not HEX.fullmatch(image["id"][7:]):
            fail(f"invalid {service} image reference")
    payload = manifest["payload"]
    if not isinstance(payload, dict) or not REQUIRED_PAYLOAD.issubset(payload) or set(
        payload
    ) - (REQUIRED_PAYLOAD | OPTIONAL_PAYLOAD):
        fail("release payload differs from the allowlist")
    for name, digest in payload.items():
        safe_path(name)
        if name in ("manifest.json", "SHA256SUMS", "SHA256SUMS.sig"):
            fail(f"reserved payload path: {name}")
        if not isinstance(digest, str) or not HEX.fullmatch(digest):
            fail(f"invalid digest for {name}")
    return payload


def verify_signature(sums, signature, public_key):
    with tempfile.TemporaryDirectory(prefix="orakel-verify-") as temp:
        base = Path(temp)
        (base / "SHA256SUMS").write_bytes(sums)
        (base / "SHA256SUMS.sig").write_bytes(signature)
        result = subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey",
             str(public_key), "-sigfile", str(base / "SHA256SUMS.sig"),
             "-in", str(base / "SHA256SUMS")],
            capture_output=True, text=True, check=False,
        )
        if result.returncode:
            fail(f"release signature verification failed: {result.stderr.strip()}")


def verify(archive_path, public_key=None, allow_unsigned=False):
    if Path(archive_path).stat().st_size > MAX_ARCHIVE_BYTES:
        fail("release archive exceeds size limit")
    with tarfile.open(archive_path, "r:gz") as archive:
        members = {}
        total_size = 0
        for member in archive:
            safe_path(member.name)
            if not member.isfile() or member.name in members:
                fail(f"non-regular or duplicate archive member: {member.name}")
            limit = MAX_IMAGE_BYTES if member.name == "images.tar" else MAX_FILE_BYTES
            if member.size > limit:
                fail(f"oversized archive member: {member.name}")
            total_size += member.size
            if total_size > MAX_ARCHIVE_BYTES:
                fail("release payload exceeds size limit")
            members[member.name] = member
        if "manifest.json" not in members or "SHA256SUMS" not in members:
            fail("release metadata is missing")
        sums_data = read_small(archive, members["SHA256SUMS"], 2 * 1024 * 1024)
        try:
            manifest = json.loads(read_small(archive, members["manifest.json"], 1024 * 1024))
        except (ValueError, UnicodeDecodeError) as error:
            fail(f"invalid manifest JSON: {error}")
        payload = validate_manifest(manifest)
        expected = set(payload) | {"manifest.json", "SHA256SUMS"}
        if "SHA256SUMS.sig" in members:
            expected.add("SHA256SUMS.sig")
        if set(members) != expected:
            fail(f"unlisted or missing archive members: {sorted(set(members) ^ expected)}")
        checksums = parse_sums(sums_data)
        if set(checksums) != set(payload) | {"manifest.json"}:
            fail("SHA256SUMS inventory differs from manifest")
        for name, declared in checksums.items():
            if name in payload and payload[name] != declared:
                fail(f"manifest checksum mismatch: {name}")
            if hash_member(archive, members[name]) != declared:
                fail(f"archive checksum mismatch: {name}")
        if public_key is not None:
            if "SHA256SUMS.sig" not in members:
                fail("signed release required")
            verify_signature(sums_data, read_small(archive, members["SHA256SUMS.sig"], 4096), public_key)
        elif not allow_unsigned:
            fail("trusted release public key is required")
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    trust = parser.add_mutually_exclusive_group(required=True)
    trust.add_argument("--public-key", type=Path)
    trust.add_argument("--allow-unsigned", action="store_true", help="local fixture testing only")
    args = parser.parse_args()
    try:
        manifest = verify(args.archive, args.public_key, args.allow_unsigned)
    except (ValueError, OSError, tarfile.TarError) as error:
        print(f"release verification failed: {error}", file=sys.stderr)
        return 1
    print(f"verified Orakel Final {manifest['version']} ({manifest['platform']})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
