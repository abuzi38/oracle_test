#!/usr/bin/env python3
"""Generate node Cargo license inventory from filtered cargo metadata JSON.

Usage: cargo metadata --locked --offline --filter-platform x86_64-unknown-linux-gnu
       --format-version 1 > /tmp/node-metadata.json
       python3 third_party/generate_inventory.py /tmp/node-metadata.json

Only metadata input paths are read; generated records use portable source IDs.
"""
from pathlib import Path
import hashlib
import json
import os
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "third_party"
metadata = json.loads(Path(sys.argv[1]).read_text())
resolved = {n["id"] for n in metadata["resolve"]["nodes"]}
root_id = metadata["resolve"]["root"]
license_pattern = re.compile(r"^(?:licen[cs]e|copying|notice|copyright|unlicense)(?:$|[-_. ])", re.I)
records = []
texts = {}
supplement = json.loads((DEST / "supplemental-provenance.json").read_text())
for item in supplement["upstream_files"] + supplement["standard_texts"]:
    data=(DEST/item["text"]).read_bytes()
    assert hashlib.sha256(data).hexdigest()==item["sha256"]
    texts[item["sha256"]]=data
for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"], p.get("source") or "")):
    if package["id"] not in resolved or package["id"] == root_id:
        continue
    manifest = Path(package["manifest_path"])
    package_dir = manifest.parent
    source = package.get("source")
    if source is None:
        source = "path:" + package_dir.relative_to(ROOT).as_posix()
    boundary = package_dir
    if source.startswith("git+"):
        for ancestor in (package_dir, *package_dir.parents):
            if (ancestor / ".git").exists():
                boundary = ancestor
                break
    candidates = set()
    for path in package_dir.rglob("*"):
        relative = path.relative_to(package_dir)
        if any(part in {"target", ".git"} for part in relative.parts):
            continue
        if path.is_file() and license_pattern.match(path.name):
            candidates.add(path)
    for ancestor in (package_dir, *package_dir.parents):
        for path in ancestor.iterdir():
            if path.is_file() and license_pattern.match(path.name):
                candidates.add(path)
        if ancestor == boundary:
            break
    if package.get("license_file"):
        explicit = Path(package["license_file"])
        candidates.add(explicit if explicit.is_absolute() else package_dir / explicit)
    files = []
    for path in sorted(candidates):
        if not path.is_file():
            continue
        data = path.read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        texts[digest] = data
        files.append({"original_path": os.path.relpath(path, package_dir).replace(os.sep, "/"),
                      "sha256": digest, "text": "licenses/" + digest + ".txt"})
    record = {"name": package["name"], "version": package["version"], "source": source,
              "declared_license": package.get("license"), "license_files": files}
    if package["name"] == "argent-runtime" and not record["declared_license"]:
        record["license_note"] = "Cargo package metadata omits a license expression; the retained authentic LICENSE file states ISC and names Argent-lang developers."
    external = [item for item in supplement["upstream_files"] if item["name"]==package["name"] and item["version"]==package["version"]]
    if external:
        record["upstream_license_files"] = external
    if not files:
        excerpts=[]
        for source_file in sorted(package_dir.rglob("*")):
            if not source_file.is_file() or source_file.suffix not in {".rs", ".c", ".h", ".md", ".toml"}:
                continue
            relative=source_file.relative_to(package_dir)
            if any(part in {"target", ".git"} for part in relative.parts):
                continue
            lines=source_file.read_text(errors="replace").splitlines()
            selected=[f"{i}: {line}" for i,line in enumerate(lines,1) if re.search(r"copyright|SPDX-License|\blicen[cs]ed?\b|\blicen[cs]ing\b",line,re.I)]
            if selected:
                excerpts.append(str(relative)+"\n"+"\n".join(selected))
        data=("Generated source-notice excerpts; original lines and relative source paths.\n\n"+"\n\n".join(excerpts)+"\n").encode()
        h=hashlib.sha256(data).hexdigest();texts[h]=data
        record["source_notices"]={"sha256":h,"text":"licenses/"+h+".txt","kind":"generated-excerpts-not-a-standalone-upstream-license"}
    records.append(record)
license_dir = DEST / "licenses"
license_dir.mkdir(exist_ok=True)
for old in license_dir.glob("*.txt"):
    if old.stem not in texts:
        old.unlink()
for digest, data in texts.items():
    (license_dir / (digest + ".txt")).write_bytes(data)
inventory = {"format": "oracle-node-cargo-license-inventory/1", "platform": "x86_64-unknown-linux-gnu",
             "scope": "Resolved Cargo dependency packages for the Linux node, including build/dev dependencies; own root package is excluded.",
             "cargo_lock_sha256": hashlib.sha256((ROOT / "Cargo.lock").read_bytes()).hexdigest(),
             "package_count": len(records), "unique_license_text_count": len(texts), "standard_license_texts": supplement["standard_texts"], "packages": records}
(DEST / "cargo-inventory.json").write_text(json.dumps(inventory, indent=2, ensure_ascii=False) + "\n")
print(json.dumps({"packages": len(records), "unique_texts": len(texts),
                  "missing_license_files": [r["name"] + "@" + r["version"] for r in records if not r["license_files"]],
                  "missing_declared_license": [r["name"] + "@" + r["version"] for r in records if not r["declared_license"]]}, indent=2))
