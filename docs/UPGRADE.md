# Upgrade to Oracle Node 4

Node 4 uses the atomic Fifty job profile `oracle-fifty-atomic/1`. Old paid-job
contracts are not reinterpreted as Fifty jobs. Determine the installed contract
and journal profile before replacing software; a version name or unchanged
wallet address alone does not establish compatibility.

## Compatible current v4 installation

A current v4 stake uses the same immutable stake/token programs as Node 4.
Keep its wallet identity, token amount and original birth. Do not withdraw or
redeposit a compatible stake merely to update the software.

1. Stop the worker and signer. Back up their configuration, public wallet
   descriptors, encrypted credential, matching host key and machine-id, and
   consistent worker/signer journals, including pending transactions and WAL/SHM
   files. Preserve a matching previous executable for recovery.
2. Verify the new package and both executable versions. Keep the existing
   installation layout, service identities and persistent mounts. For the
   standard managed layout these remain `/opt/oracle-node2`, `/etc/oracle-node2`,
   `/var/lib/oracle-node2`, `/var/lib/oracle-node2-signer` and
   `/var/lib/oracle-node2-credentials`.
3. Run `sudo sh install.sh --software-only` from the extracted release. This
   checks the existing profile and complete executable set before staging all
   binaries. Replacement is atomic per file; keep both services stopped for the
   entire update. Existing configuration and financial journals are retained.
4. Review the RPC endpoint and fee policy. Start the signer first, verify the
   unchanged public identity, then start the worker explicitly. Check scan
   progress, `--doctor`, `--status`, receipt confirmation and admission status.
   A successful admission contains the fixed 2 KAS node output.

The worker journal application ID is `0x4f524134`; the signer journal application
ID is `0x4f535134`. Keep complete journal history and reservations. Never restore
an earlier journal over transactions created after the update. The worker
finds compatible stakes and canonical jobs through wallet state and accepted
chain scanning; no manual chain-cell configuration is required.

## Earlier incompatible installations, including Preview12

A Preview12 stake with a different pinned stake program is incompatible, even
when it belongs to the same wallet. Legacy populated `jobs.sqlite3` and
`signer.sqlite3` databases with application ID zero are not v4 journals.
The installer rejects these profiles before replacing executables. Do not
change database application IDs, relabel old stake descriptors, remove guards,
or delete journals to force an update.

Keep the old executable, configuration, credential recovery set and complete
journals in protected recovery storage. Reconcile unresolved transactions before
any financial transition. Recovering an incompatible stake and making a new
v4 deposit are explicit operator transactions using their matching programs;
a new deposit starts a new maturity period. Software installation performs
neither transaction and does not authorize them.

It is possible to prepare a separate Node 4 observer with a fresh journal and
retain the old installation for recovery. Use `--observe`, which disables
signing, publishing and outbox retries; see [the observer guide](FIFTY-OBSERVER.md).
Fresh journals do not import old reservations, response commitments or pending
transactions. Reusing the same encrypted credential with a fresh signer journal
is not a completed financial migration and does not make an old stake eligible.

A reviewed custom legacy layout may retain the same public wallet descriptor,
credential, host key and machine-id while using separate fresh
`attested-v4.sqlite3` and `signer-attested-v4.sqlite3` journals. That requires an
explicit layout and policy review; the standard installer does not silently
adopt legacy paths. It also refuses old journal filenames beside the active
journals. Preserve the old recovery set outside the new active layout. Keep
normal worker signing disabled until reservations and contract compatibility
are resolved.

## Docker updates

Keep the exact existing volume/bind sources, container target paths and UID/GID
mapping. The supplied Compose file is a standard layout; running it against a
custom deployment can create unrelated fresh named volumes. Inventory the
existing mounts before choosing an update procedure. Never use `down -v` to
update an operator installation.

The standard entrypoint automatically resumes a previously enabled worker or
one with a retained resume marker. Record the original service enablement and
marker state, and prevent automatic worker startup during a migration review.
The encrypted credential, its host key and installation machine-id must remain
a matching set. Start the signer and verify the same public identity before
allowing the worker to sign. See [wallet and recovery details](SIGNER.md).

An isolated installation or synthetic VM test does not prove a funded mainnet
migration, actual reward confirmation or production credential recovery.
