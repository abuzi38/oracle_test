# Install and update Orakel Final 2.0

Use a trusted copy of `bin/orakel-final` and a release public key obtained
independently of the archive being installed. The release manager verifies the
archive and its Ed25519 signature before loading images or changing services.
Run the commands as root on Linux x86-64 with systemd, Docker Compose, OpenSSL,
and a synchronized local Kaspa mainnet node at `127.0.0.1:16110`.

The examples use a downloaded GitHub Release archive. A public HTTPS URL for
the archive can also be passed directly. For a private release, download the
asset separately with `gh` and pass its local path to the installer; the
installer does not forward an access token across redirects. Never place a
wallet key in an argument, environment variable, release archive, or shell
history.

## First installation on a new server

```sh
sudo ./bin/orakel-final install \
  --release /path/to/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz \
  --public-key /path/to/trusted-release-key.pem
sudo ./bin/orakel-final status
```

If the existing Oracle wallet's encrypted credential is already present and
decrypts on this host, installation adopts it without changing its identity.
On a new host, import the existing wallet from an inherited file descriptor:

```sh
./bin/orakel-final install \
  --release /path/to/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz \
  --public-key /path/to/trusted-release-key.pem \
  --wallet-import-fd 3 3< /root/protected-oracle-wallet.json
```

Run the import example from a root shell. The input may be the protected wallet
JSON or its 64-character private key. The installer hands the descriptor to
the Signer wallet helper, encrypts the credential for the host, and pins its
public identity. If no credential or import is present, it creates a new wallet
and displays the recovery key once in the terminal. Type `BACKED UP` only
after securing an offline copy. Installing or updating never replaces an
existing wallet.

The Indexer and Signer start after setup. Main starts only after a funded,
accepted StakeV5 descriptor has been supplied as raw descriptor JSON. The
Signer resolves that descriptor against the live accepted chain and checks its
wallet identity before Main starts:

```sh
sudo ./bin/orakel-final activate --descriptor /root/accepted-stake-v5.json
sudo ./bin/orakel-final status
```

Stake funding and creation are explicit wallet operations; the installer does
not spend funds on its own. Keep the accepted descriptor and public wallet
identity with operational records, never in the release archive.

## Set a minimum reward for new jobs

Each node compares the gross reward per accepted answer with its own floor.
An offer equal to the floor qualifies. A lower offer is skipped before source
collection or receipt creation. This rule does not estimate profit or deduct
network fees. The fee ceiling remains separate.

Existing configurations without `min_reward_sompi` default to 1 KAS
(100000000 sompi). Updates retain the Main configuration. For a new node,
the optional `activate --min-reward-kas` flag sets the floor at activation.
On an existing node, use the matching release manager. To require
1.25 KAS, wait until active jobs finish and run

```sh
sudo /opt/orakel-final/current/bin/orakel-final set-min-reward --kas 1.25
sudo systemctl restart orakel-final-main.service
sudo /opt/orakel-final/current/bin/orakel-final status
```

The setter accepts a positive KAS amount with up to eight decimal places.
Status reports the configured value. Main reads it on startup. A confirmed
receipt may still be completed for its original answer after a change.
Use `--kas 1` to restore the default and restart Main.

Fifty4 currently funds rewards from 1 to 2 KAS. Fifty2 and Fifty3 pay 2 KAS.
A floor above 2 KAS skips all new jobs under those profiles. A lower floor
does not authorize an offer outside the job contract's rules.

## Explicit wallet operations

For an administrative operation, prepare a JSON request using the Signer's
documented local IPC format, then submit it from the live host as root:

```sh
sudo ./bin/orakel-final wallet-call --request /root/wallet-operation.json
```

This command sends the request to the local Signer Unix socket and prints its
response. Supported administrative operations include receiving addresses,
balances, KAS and token sends, and StakeV5 deposit, top-up, withdrawal, and
reclaim. The Signer checks inputs and submits a prepared transaction once;
its success response includes accepted BlockDAG evidence. If communication
fails after submission, keep the transaction ID and reconcile its outcome
before considering a separate new operation. The release manager does not
repeat the request automatically. `wallet-call` is unavailable with a
disposable `--root` fixture. It refuses the worker-only `submit_oracle`
operation; Main alone prepares Oracle job transactions for that path.

## Adopt the current three-service installation

Use `adopt` on the existing Oracle host. It checks the current encrypted
credential and Main wallet identity, then stops the old Oracle Indexer, Signer,
and Main deployment and starts their release-managed equivalents. It preserves
the Indexer SQLite state and Main journal, including open `send_started`
intents. The Casvio website indexer is a separate service and is not part of
this operation.

```sh
sudo ./bin/orakel-final adopt \
  --release /path/to/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz \
  --public-key /path/to/trusted-release-key.pem
sudo ./bin/orakel-final status
```

Review service state and the last logs after adoption:

```sh
systemctl status orakel-final-indexer.service orakel-final-signer.service orakel-final-main.service
journalctl -u orakel-final-indexer.service -u orakel-final-signer.service -u orakel-final-main.service -n 100 --no-pager
```

## Manual update and rollback

```sh
sudo ./bin/orakel-final update --release /path/to/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz
sudo ./bin/orakel-final status
```

The trusted public key is pinned during first installation. An update checks
the signature, image IDs, platform, and declared database schemas before
switching services. It keeps wallet credentials, configuration, databases,
SQLite WAL/SHM files, and logs outside the versioned release directory. It
does not retry a `send_started` transaction; Main reconciles the recorded
transaction with the accepted DAG after restart.

Older Main versions may reject an explicit `min_reward_sompi` field, even
when set to 1 KAS. Use the installed 2.0.20 manager for rollback. Its
preflight checks the target image against your configuration before stopping
services. Keep the current version if the compatibility check fails.

For a compatible previous version, use `rollback --release` with its original
archive. Rollback switches code and images while retaining the current durable
state. Do not copy an old financial journal over the current one. A release
that changes the Indexer or Main database schema requires a separately reviewed
migration before installation.

This repository contains installation tooling and disposable tests. No live
adoption, funded transaction, or release publication is performed by building
or testing it.

## Receipt confirmation and conflict retries

Version 2.0.15 gives pending transactions and conflict checks priority over
background audits. With at least two proof workers, one stays available for
this work. A change to the virtual chain wakes pending checks. The Signer
retains a 200 ms fallback and Main retains a 250 ms idle fallback if events
are unavailable. RPC latency and changes to the selected chain still affect
confirmation times.

A discarded Signer proof triggers a new acceptance check of the same
transaction. An event alone cannot confirm a transaction or authorize
another spend. Main still requires selected-chain evidence before releasing
a reservation. A confirmed conflict can trigger a new attempt on a new job
head while the job remains eligible.

## Indexer updates during preparation

Version 2.0.16 watches for committed Indexer changes while a transaction is
pending or Main needs a replacement cursor. On Linux, a WAL notification
triggers a read of the Indexer version. A bounded timer covers missed events,
unsupported filesystems and writes that precede the commit. The Indexer
database remains read-only in Main.

If the cursor leaves the selected chain during preparation, Main stops work
on that snapshot. It cancels any unsent reservation before rechecking the
job. Main queries all distinct input addresses together for each of the two
live checks. Each check independently verifies every input against a new
response.

## Background confirmation audits

Version 2.0.17 uses a separate, persistent Kaspa RPC connection for historical
confirmation checks. Both connections share Main's configured concurrency
limit. Current receipts still require selected-chain evidence. A scan bounded
by the durable cursor skips the redundant initial tip lookup.

The Main event `oracle_main_pending_confirmed` records queue, scan, dispatch
and commit durations in microseconds for the successful pass. These timings
exclude earlier scans and the network wait for transaction acceptance.

## Admission retries

Main can build one unsigned admission in memory while it verifies a competing
spend. It uses the frozen observation and an existing receipt. The preview
does not release reservations, write an intent or contact the Signer.
A confirmed competing spend must match the old job output and the exact
successor. Main still requires a blue score difference greater than ten.
Both live input checks, the journal reservation and Signer validation apply
to every submission.

The stages `preview_started`, `preview_ready` and `preview_miss` reference
the earlier attempt. `preview_reused` identifies the new unsigned candidate
entering the standard checks. Late or invalid previews fall back to normal
preparation. A preview expires after five seconds without delaying a retry.

The optional background task can wait up to 120 ms in total for spare RPC
capacity. It always leaves a permit for live checks. Main never waits for a
preview to finish. The event `oracle_main_preview_result` records the task
duration and a fixed result category without transaction payloads.

## Receipt recovery

The update does not enable automatic spending. The dedicated administrator
command `reclaim-once` needs explicit opt-in and a persistent private proof
directory. Its first pass records an activation DAA score. Only newer receipts
with verified closure evidence qualify. The fee cap is 0.15 KAS per recovery.
Keep the proof database with your durable records. No timer is installed.
