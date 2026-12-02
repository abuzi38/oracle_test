# Pinned compiler corresponding sources

These parts contain only the required SilverScript compiler's complete sources,
locked and vendored dependencies, original license notices and source rebuild
instructions. They contain no Kasvio application, separate indexer or job editor.
The compiler revision is `dc6eec215c735eee7f55d00b7cd1068cee7b6ed6`.

```sh
cat silverc-build-sources.tar.gz.part* > silverc-build-sources.tar.gz
sha256sum -c SHA256SUMS
mkdir sources
tar -xzf silverc-build-sources.tar.gz -C sources
cd sources
# See BUILD-SOURCE-README.md for the exact toolchain and limitations.
cargo build --offline --locked --release -p silverscript-lang --bin silverc
```

The native compiler originally used Rust1.91.0. Byte-identical rebuilding is not
claimed. The node keeps the reviewed executable's SHA256 pinned; a different
rebuild needs output/profile review before being used by the node. Source and
original LGPL/GPL/MPL notices are included so library changes can be rebuilt.
`manifest.json` records part and complete archive integrity.
