# Build a signed release

Build from the reviewed source inventory with Rust 1.94.0, Docker Compose,
`protoc`, and a protected Ed25519 release signing key. Keep the release signing
key separate from the Oracle wallet key. Build and verify from the project root:

```sh
for service in Indexer Signer Main; do
  (cd "$service" && cargo +1.94.0 check --locked --offline)
done
python3 release/build-release.py \
  --version 2.0.20 \
  --output dist \
  --protoc /path/to/protoc \
  --signing-key /protected/release-ed25519.pem
python3 release/verify-release.py \
  --archive dist/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz \
  --public-key /trusted/release.pub
python3 release/audit_release.py \
  --archive dist/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz
```

The archive contains three immutable OCI images, the release manager, wallet
helper, deployment templates, manifest, SHA256 checksums, and a detached
signature. Build inputs may contain pinned contract source; the release must
not contain wallet credentials, databases, logs, test wallets, or build caches.
Publish only after a disposable fresh installation and update test and a
review of the exact signed archive. Building the archive does not publish it
or change the live installation.

This branch contains reviewed production sources. Keep private validation files,
runtime configuration, credentials, databases, and logs out of public commits.
Prepare each future source update through the same reviewed public export process.
Tag pushes validate the locked production source without accessing signing keys.
On manual dispatch the workflow reads the release signing key from the protected
`RELEASE_SIGNING_KEY_PEM` repository secret, checks that its derived public key
matches `release/release-public-key.pem`, and publishes the signed archive and
that public key only on an explicit manual dispatch at a version tag. Operators
must obtain and pin the trusted public key independently of the archive.
