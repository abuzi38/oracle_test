# Rebuild with modified libraries

The Linux executable archive is accompanied by the same-version node source
archive. Keep both archives and `SHA256SUMS`. The source archive contains node
application code, lockfile, build scripts, local Argent dependencies and original
notices. Build requirements and normal compilation are in [BUILD.md](BUILD.md).

`packages/compiler-sources/` also supplies the complete corresponding compiler
sources and vendored dependencies, including the node's unmodified
`malachite-base`/`malachite-nz` 0.9.2 libraries. To inspect or change those sources:

```sh
mkdir /absolute/path/compiler-library-sources
cat packages/compiler-sources/silverc-build-sources.tar.gz.part* > /absolute/path/compiler-sources.tar.gz
tar -xzf /absolute/path/compiler-sources.tar.gz -C /absolute/path/compiler-library-sources
```

Edit the extracted library source. In a private copy of the node source, add local
Cargo overrides (extend an existing patch section if present):

```toml
[patch.crates-io]
malachite-base = { path = "/absolute/path/compiler-library-sources/vendor/malachite-base" }
malachite-nz = { path = "/absolute/path/compiler-library-sources/vendor/malachite-nz" }
```

Run `cargo +1.94.0 build --release` to resolve the intentional local override and
recompile/relink the node; preserve the original lockfile separately. Run the
regression suite before replacing the installed `bin/oracle-node`. Normal builds
without modifications use `--locked`. Other dependencies are identified by exact
versions/revisions in the lockfile and portable inventory. The modified node does
not require a new wallet or private signing key to build.

The separately pinned compiler remains unchanged when rebuilding the node's
libraries. A changed compiler executable needs separate output/profile validation
before the node's compiler provenance pin is changed. Reverse engineering for
debugging modifications to the included LGPL components is permitted; this source
distribution imposes no additional restriction on that activity. Original notices
and complete license texts remain under `third_party/` and in the compiler source
archive.
