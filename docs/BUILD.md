# Build and verification

Use Rust 1.94.0, a C/C++ toolchain, pkg-config and protoc. Dependency revisions
are pinned in Cargo.lock. A prepopulated cache permits `--offline`.

```sh
cargo +1.94.0 fmt --package oracle-node --check
sh tools/verify-compiler.sh
cargo +1.94.0 clippy --locked --all-targets --no-deps -- -D warnings
cargo +1.94.0 test --locked --no-fail-fast
cargo +1.94.0 build --locked --release --bins
python3 tests/v5-only-release.py target/release/oracle-node
sh tools/package.sh /absolute/path/release
sh tools/check-package.sh /absolute/path/release
```

The release workflow also runs installer guards, isolated encrypted-signer
provisioning, restart and container recovery. Tests use synthetic inputs and
disposable installation paths. Current executed results: [V5-ONLY-VALIDATION.md](V5-ONLY-VALIDATION.md).

Source and binary packages contain the same pinned StakeV5/Fifty2 programs,
compiler, notices and compiler-library sources. No wallet, credential or database
is shipped. Build overrides are documented in [REBUILD-LIBRARIES.md](REBUILD-LIBRARIES.md).
