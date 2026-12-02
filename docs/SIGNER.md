# Local wallet and signer

Managed installations use a separate local signer. Oracle reads a public wallet
descriptor and sends transaction requests over a Unix socket. The signer owns
the signing key and its journal. Kaspa and Oracle do not receive the private key.
A portable plaintext wallet does not provide this process isolation.

## First wallet creation

Install the software, then run `oracle-node --config /etc/oracle-node2/config.json
--wallet-init` as root from an interactive terminal. Installation itself does
not create a wallet. The setup encrypts the newly generated key, displays it once
through the controlling terminal and asks the customer to confirm the offline
backup. Private material is never written to command output, service logs or
the public descriptor. Do not record or share this terminal session.

The display is recorded before writing to the terminal. If setup is interrupted,
it retains the encrypted key and does not generate another wallet or repeat the
display. An unconfirmed setup must be completed before the worker starts. On
updates and ordinary restarts there is no key display and no password prompt.

## Existing wallet

Stop the Oracle writer and make a consistent backup of its configuration and
SQLite journal. The root-only installed provisioning helper migrates the old
wallet:

```sh
sudo /opt/oracle-node2/libexec/oracle-wallet-provision --config /etc/oracle-node2/signer.json migrate
```

This command is for a reviewed plaintext-wallet migration into the standard
managed layout. It encrypts the existing key, verifies its public identity and
replaces the worker's wallet file with a public descriptor. It does not display
a key or move funds. An already encrypted managed wallet does not need another
key migration or `--wallet-init` during an update.

Wallet encryption and on-chain contract compatibility are separate questions.
A compatible current v4 stake remains valid with its original birth. Earlier
incompatible programs, including Preview12, require a separately planned
financial transition; changing software or retaining the same wallet address
does not upgrade a deployed covenant. Follow [UPGRADE.md](UPGRADE.md).

Enable the local signer and worker after verifying their configuration and
unchanged identity. Explicit operator transfers and stake changes require root;
the normal Oracle user is authorized only for automatic job operations.

## Unattended operation

The installer creates a high-entropy local systemd host key once. The signing key
is stored as an authenticated encrypted credential. `LoadCredentialEncrypted`
delivers it to the signer at each start; no password is supplied in arguments,
environment variables or application configuration. Missing or incorrect
existing secrets stop startup rather than initialize a replacement wallet.

For Docker, the encrypted credential, host key and the installation machine-id
must be persistent. Validate the matching machine-id before invoking
`systemd-creds`; systemd may discard a host key belonging to another machine-id.
The entrypoint binds the exact protected host-key file before starting systemd
and prepares container-local `/run` mount propagation for credential delivery.
Do not broaden propagation to host mount trees. Never include these keys in
Docker images, GitHub archives or source control.

The signer checks the caller UID, allowed operation, fixed wallet identity,
contracts, live input proofs, fees and signed transaction before returning any
signature. Its journal retains frozen responses and guards against conflicting
answers to the same job round. Existing Oracle outboxes continue to manage
submission and chain reconciliation; the signer does not submit transactions.

The fifty-node worker uses the same protected IPC and encrypted wallet for
`fifty-activate`, `fifty-receipt` and `fifty-admit`. The signer reconstructs every
transaction from the bundled artifacts, checks that the stake and fee inputs
belong to its own public key, and fixes the change destination to that key.
Public activation verifies the committed manifest and original job genesis.
Receipt publication verifies that genesis identity before using wallet funding.
The signer checks the current job against live RPC, the network and scheduled
query time against its own RPC, and refuses a future DAA coordinate.

Before returning signatures it executes a clone of the completed transaction
and verifies that the budgets committed before SIGALL cover the measured work.
Signed budgets and storage mass are never changed after signing. The signer
checks live input proofs, measured inclusion/relay fees and the local fee
ceiling, then commits the exact signed response to its private journal. If the
initial proposed fee is too low, it rebuilds and signs within that same ceiling
before releasing a result. Conflicting values for one job and node are rejected
even when the job head changes. The worker receives signed transactions and
public successor states; it never receives unrestricted digest signing.

If a reorganization changes the accepted DAA coordinate of the first,
uninitialized stake deposit, the signer can rebuild the pending receipt using
the same ordered stake, token and fee inputs. It preserves the committed job
value and original covenant identities, checks replacement metadata through its
own RPC, and retains signed variants. A substituted fee input, changed amount
or initialized stake cannot use this first-birth repair path. Public wallet-job
activation has a corresponding repair for a changed genesis DAA; its four
ordered inputs, states, manifest and original authority remain fixed. Returning
to an earlier DAA coordinate recovers the earlier frozen transaction. The worker
retains variant history and input reservations throughout these repairs.

Reward admission spends the job head and pays the fixed 2 KAS reward in the same
transaction. The separately published authenticated receipt must be confirmed
first. The installer and wallet setup do not submit transactions. Starting or
automatically resuming an enabled worker permits its configured job operations
and fee spending; it does not withdraw or replace the stake.

## Backup and recovery

Recovery requires the encrypted credential, matching systemd host key and
machine-id, public identity, signer policy, readiness/provisioning records and
consistent worker and signer journals, including pending variants and WAL/SHM
files. A ciphertext-only backup cannot be restored without its matching host
key and machine-id. Protect backup access: the complete credential recovery set
permits decryption. Stop all journal writers before taking a filesystem backup.
Test recovery in isolation without broadcasting before retiring old copies.
A fresh journal does not restore old reservations or response commitments.

Historical plaintext wallets, stopped containers and provider snapshots remain
separate recovery and confidentiality concerns. Encrypting the active wallet
does not retroactively erase them. Never delete the only working recovery copy.

The executed Node 4 tests are documented in
[FIFTY-VALIDATION.md](FIFTY-VALIDATION.md). Synthetic credential/installer checks
do not prove recovery with a production credential or a funded mainnet wallet
workflow.

This is a software-only solution on one server. It separates the worker from the
key and avoids operator key handling. A host root or Docker administrator can
still obtain the host key or inspect an unlocked signer; no claim of protection
against complete server takeover is made.
