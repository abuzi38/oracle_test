# Upgrade to Oracle Node 4.1.0-preview.1

This release contains two separate immutable contract profiles:

- Existing v4 stake and `oracle-fifty-atomic/1` jobs remain supported.
- New installment-capable v5 stake belongs to `oracle-fifty-atomic/2` (Fifty2).
  Its amount changes reset the entire remaining stake's age. A v4 stake cannot
  be used as v5 proof, and a software update cannot transform its deployed code.

The wallet identity and journal storage format remain compatible. Keep the
current wallet, credentials, complete journals and contract descriptors. Updating
software does not deposit, top up, withdraw, migrate a stake or reclaim carriers.

## Compatible current v4 or v5 installation

An existing compatible v4 stake keeps its owner, amount, original birth and v4
job eligibility. An existing v5 stake keeps its canonical origin, current amount
and native age. Do not withdraw or redeposit either solely to update software.
Profile selection remains explicit; the default stake CLI remains v4.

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
4. Review the RPC endpoint and both independent fee limits as described below.
   Start the signer first, verify the unchanged public identity, then start the
   worker explicitly. Check scan progress, `--doctor`, `--status`, receipt
   confirmation and admission status. A successful admission contains the fixed
   2 KAS node output; an accepted receipt alone does not establish payment.

The worker journal application ID is `0x4f524134`; the signer journal application
ID is `0x4f535134`. Keep complete journal history and reservations. Never restore
an earlier journal over transactions created after the update. The worker
finds compatible stakes and canonical jobs through wallet state and accepted
chain scanning; no manual chain-cell configuration is required.

## Fee limits: fresh template versus retained operator policy

Fresh example configurations specify `max_fee_sompi: 50000000` (0.5 KAS per
transaction). The historical fallback when the setting is absent remains
25,000,000 sompi (0.25 KAS). An existing explicit configuration and root-owned
signer policy are retained; updates do not silently increase either limit.
The ceiling is a maximum, not a flat fee. Final native mass and relay policy
calculate the actual fee separately for every transaction.

Fifty2 can require more than the historical 0.25 KAS ceiling: the synthetic
executor fixture measured 0.251416 KAS at the pinned relay rate. A retained lower
budget therefore fails safely and can prevent participation. Funding can also
require several ordinary same-owner KAS inputs. Protected gate, token and
receipt carriers do not pay these fees.

To intentionally adopt the new 0.5 KAS ceiling on a standard managed installation,
review the `max_fee_sompi` value in **both** `/etc/oracle-node2/config.json` and
`/etc/oracle-node2/signer.json` while both services are stopped. Use the same
approved value and preserve root ownership and existing permissions. Do this
before running the installer. A differing existing signer policy is rejected
before executable staging; the guard does not rewrite either policy for you.
Executable replacement remains atomic per file, so keep both services stopped
until configuration, signer policy and installed executable versions have been
checked together. No wallet reinitialization,
credential regeneration, journal reset or financial transaction is involved.
Keeping the previous lower budget is also an explicit operator choice.

## Explicit v5 operations and receipt recovery

These are financial administrative commands using the **same existing wallet**.
Managed installations require root-authorized signer access. They are separate
from the software update and are not executed by the installer:

```sh
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-profile v5 --stake-deposit 3000
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-profile v5 --stake-topup 4000
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-profile v5 --stake-withdraw-amount 6999
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-profile v5 --stake-withdraw
```

The example describes alternative owner actions, not an unattended installation
script. A positive v5 initial amount can be as small as one atom. Participation
requires at least 7,000 SOLUNI, a stake predating the job genesis and strictly more
than 864,000 DAA maturity. Every top-up or partial withdrawal resets the entire
remaining stake's age; full withdrawal does not wait for reward maturity. The
first v5 deposit creates a separate v5 stake and does not merge an existing v4
stake. Existing v4 owner withdrawal uses `--stake-withdraw` without the v5 option.

Receipt carriers are independent of stake withdrawal:

```sh
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --receipt-balance
# Explicitly select a paid/no-longer-needed proof before reclaiming it:
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --receipt-reclaim TXID:INDEX
```

The complete 0.5 KAS receipt carrier returns to its owner; separate ordinary KAS
funding pays the displayed transaction fee. Reclaim spends the answer-proof UTXO
and can prevent an unpaid reward. `--receipt-balance` verifies locally retained
public evidence against current RPC; it is not a complete scan of an imported
wallet's external history. Preserve the evidence journal and archived variants
through backup and update even after delivery-row garbage collection.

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
