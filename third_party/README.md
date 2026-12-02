# Third-party licenses and provenance

This directory describes the **Rust Oracle Node** dependency graph for Linux x86_64. It replaces the previous Python-node tool and wallet notice collections. It contains no independent application, indexer or job-authoring software.

Own node code is MIT-licensed. This does not relicense dependencies, contract sources or the separately supplied SilverScript compiler.

## Cargo dependency inventory

[`cargo-inventory.json`](cargo-inventory.json) records **435 dependency packages**, excluding the project's root package, from `cargo metadata --locked --offline --filter-platform x86_64-unknown-linux-gnu`. The inventory includes resolved build and development dependencies and records the corresponding `Cargo.lock` SHA-256. It is a conservative dependency-source inventory, not a claim that every package is linked into the executable.

Each package record includes its name, version, portable source identifier, declared license expression and original relative license-file paths. Original license, copyright, notice and copying files are preserved byte-for-byte in [`licenses/`](licenses/), deduplicated by SHA-256. There are **302 distinct retained texts**, including explicitly labeled supplemental material and generated source-notice excerpts. Directory names are content hashes; they do not replace the package attribution in the inventory.

Dual-license expressions remain as declared upstream. Retaining both license texts does not change an `OR` expression into a requirement to select both. Compound expressions, exceptions and copyright notices remain intact.

Twenty-seven published package source trees omit standalone license files. For twelve of these packages, retained upstream license files from previously reviewed matching-version provenance supplement the package distribution. Their original immutable URLs and hashes appear in [`supplemental-provenance.json`](supplemental-provenance.json) and the package records. For all packages without standalone files, the inventory retains clearly labeled source-notice excerpts. Fifteen packages rely on declarations/source notices and the applicable standard license texts rather than a recovered package-specific standalone file; no copyright holder or license has been invented.

`argent-runtime` omits a license expression from its package metadata. Its authentic retained `LICENSE` states ISC and identifies Argent-lang developers. The inventory records both facts rather than silently replacing the missing metadata.

The standard SPDX/GNU texts identified in `supplemental-provenance.json` are templates or complete standard license texts, not fabricated package-specific copyright notices. Generated excerpts preserve relevant original source paths and lines and are explicitly identified as excerpts.

## Copyleft and source distribution

The graph includes `malachite-base` and `malachite-nz` **0.9.2** under `LGPL-3.0-only`, and `option-ext` **0.2.0** under `MPL-2.0`. The GPL/LGPL and MPL notices remain applicable to their components. Linux executable releases are accompanied by the same-version node source archive, lockfile, build scripts and original notices. The included compiler source archive also contains the complete unmodified Malachite 0.9.2 sources used by the node. See [`docs/REBUILD-LIBRARIES.md`](../docs/REBUILD-LIBRARIES.md) for extracting, modifying and recompiling/relinking the node with those libraries. An MIT root license does not remove dependency license requirements.

The separately supplied pinned compiler has its own complete source archive and original notices, including the same Malachite versions. That compiler archive is distinct from this Cargo dependency inventory. Build instructions and the lockfile identify the source dependencies needed for the node itself.

## Contract provenance

[`kcc20/`](kcc20/) retains the existing token-contract license declaration and checked provenance. Required contract sources under `contracts/` preserve their original generated-source notices. The immutable result profile identifier `kasvio-result-covenant/2` remains for wire compatibility and does not denote an additional bundled application.

## Regenerate

From the repository root, with the locked dependency source cache available:

```sh
cargo metadata --locked --offline --filter-platform x86_64-unknown-linux-gnu \
  --format-version 1 > /tmp/oracle-node-metadata.json
python3 third_party/generate_inventory.py /tmp/oracle-node-metadata.json
```

The generator reads local metadata paths but writes only portable source identifiers and relative original paths. It preserves the reviewed supplemental provenance and deduplicates texts again. Review any changed package graph, absent license file or provenance before publication. Python is used for this maintainer inventory task; it is not a node runtime dependency.
