# Oracle Wallet Signer

This separate service is the wallet boundary for the Oracle Main worker. It
has no job database or transaction journal. It validates its pinned wallet
identity on startup and exposes a local Unix socket.

## Current implementation

- `identity` and `receive_address` return the wallet's public identity.
- `balances` reads live KAS UTXOs. Token balance reports a verified lower bound
  when token sources and current UTXOs validate; otherwise it reports
  `unavailable`.
- Administrative KAS, token and StakeV5 requests use the pinned builder,
  validate current inputs, submit once, and require accepted BlockDAG evidence.
  These paths have synthetic tests; they have not been tested with live funds.
- `submit_oracle` accepts prepared, typed Fifty2/Fifty3 activation, receipt and
  admission requests from the configured worker UID. The signer independently
  rebuilds the pinned transaction, compares the unsigned transaction, input
  UTXOs, fee, mass, signature slots and transaction ID, checks current inputs,
  signs its wallet slots and submits once. A successful response requires an
  accepting BlockDAG proof. Synthetic tests cover both contract profiles and
  all three actions, including altered requests and submission failures. This
  operation has not been tested with live funds.

## Build

Use Rust 1.94 and the pinned dependency lockfile:

```sh
cargo +1.94.0 test --locked
cargo +1.94.0 build --locked --release
mkdir -p dist
install -m 755 target/release/oracle-wallet-signer dist/oracle-wallet-signer
```

The Docker build context accepts only the release binary in `dist` and the
Dockerfile. It excludes Cargo output, source
credentials, logs, and local configuration. `dist` is ignored by Git.

## Configuration and credential handoff

Copy `config.example.json` to a protected operational configuration and replace
`expected_public_key_hex` with the existing Oracle wallet's x-only public key.
The value is an identity pin, not a private key. Set the Kaspa gRPC address to
the local node. `max_fee_sompi` is the signer's independent fee ceiling for
administrative and Oracle requests.

The existing wallet credential is encrypted by systemd and bound to the old
Docker container's preserved credential key and machine identity. The host has
a different machine identity and does not have the matching systemd credential
key. The new host systemd unit cannot decrypt the old encrypted file as-is; a
reviewed credential migration is required before live deployment.
**Do not bind-mount that encrypted file directly into Docker:** the signer needs
the decrypted credential format at `/run/secrets/oracle-wallet`. A controlled
deployment must use `LoadCredentialEncrypted` and expose its decrypted output
to the signer as a short-lived, read-only file in `/run`; clean it up when the
service stops. `ops/credential-handoff` and `ops/oracle-wallet-signer.service`
implement this pattern for a credential encrypted to the host systemd identity.
The handoff helper passed a disposable local permission test. The unit has not
been installed or successfully verified with systemd, and neither component
has been tested with the live wallet. Never
copy the decrypted credential into the repository, image, or persistent volume.

The signer runs as UID 10002 and GID 10003. Its socket directory must be owned
by UID 10002 and GID 10003 with mode 0770; the socket is created with mode
0660. The Main worker uses UID 10001 and GID 10003. Local administrator
requests use UID 0. Set `worker_uid` to `10001` in the protected Signer
configuration.

For **Compose configuration inspection only**, using test paths:

```sh
ORACLE_WALLET_DECRYPTED_CREDENTIAL_FILE=/run/path/to/decrypted-credential \
ORACLE_WALLET_CONFIG_FILE=/run/path/to/config.json \
ORACLE_WALLET_SOCKET_DIR=/run/path/to/private-socket-dir \
docker compose -f docker/compose.yaml config
```

The Compose file does not mount the job indexer database. It mounts the
configuration and credential read-only, the socket directory writable, and uses
the existing local Kaspa node through host networking. Live deployment still
requires the credential migration and an end-to-end review.

## Local API

The Unix socket accepts one newline-terminated JSON object per connection and
returns one newline-terminated JSON object. Each request needs an `operation`
field. The kernel peer UID selects the role; a JSON role field has no authority.
Requests have configured size and wall-clock limits.

The worker may request `identity`, `receive_address`, `balances`, and
`submit_oracle`. Only the administrator may request `send_kas`, `send_token`,
`stake_deposit`, `stake_topup`, `stake_withdraw_partial`, `stake_withdraw`, and
`stake_reclaim`. All other operations are rejected.

For `submit_oracle`, send `action` (`activate`, `receipt`, or `admit`), `profile`
(`oracle-fifty-atomic/2` or `oracle-fifty-atomic/3`), the typed `intent`, and a
`prepared` object containing `transaction`, `input_utxos`, `fee_sompi`, `mass`,
`signature_slots`, and `txid`. The successful response has `ok: true` and a
`result` with `txid`, `accepting_block`, and `fee_sompi`. This result reports an
accepted BlockDAG observation, not a guarantee of permanent finality.

The signer does not retry submissions. A transport or observation error after
submission is a technical error; it does not prove that the transaction was
absent from the network. The caller must retain its original request for
recovery after a lost reply or signer restart.
