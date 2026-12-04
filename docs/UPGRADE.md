# Update an existing installation

1. Stop both writers:

   ```sh
   sudo systemctl stop oracle-node2.service oracle-node2-signer.service
   ```

2. Back up `/etc/oracle-node2`, `/var/lib/oracle-node2`,
   `/var/lib/oracle-node2-signer`, `/var/lib/oracle-node2-credentials`, and the
   matching systemd host key and machine-id. Preserve complete SQLite journals,
   including WAL/SHM files, ownership and permissions. See [SIGNER.md](SIGNER.md).
3. Verify the release checksums and install from the extracted package:

   ```sh
   sudo sh install.sh --software-only
   ```

4. Start the signer, verify the existing public identity, funds and RPC, then
   start the worker:

   ```sh
   sudo systemctl start oracle-node2-signer.service
   sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-info
   sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-balance
   sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --doctor
   sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --status
   sudo systemctl start oracle-node2.service
   ```

Do not create another wallet or delete journals during an update. Historical
`oracle-node2` paths and `attested-v4.sqlite3` / `signer-attested-v4.sqlite3`
filenames preserve existing StakeV5 state; they are not legacy contract support.
This release supports StakeV5, `oracle-fifty-atomic/2` and `oracle-fifty-atomic/3` and does not migrate
on-chain funds or contracts.

Keep worker and protected signer RPC endpoints and fee ceilings consistent.
Existing explicit policy is preserved; changing it requires a coordinated review
while both services are stopped. New installations cap each transaction at
50,000,000 sompi (0.5 KAS); actual fees depend on transaction mass.

For Docker, retain the exact Compose project name, all volumes, target paths and
UID/GIDs. Never use `docker compose down -v` to update. Restore the credential,
host key and machine-id together. Verify the public identity in isolation before
allowing the worker to resume. Build the image from the extracted binary package
with `docker compose -f docker/compose.yaml build`; the container runs systemd
and requires the permissions specified in the Compose file.

Aggregate storage budgets are now opt-in. Existing configured values are preserved.
To remove a previous count/size budget, set that `storage.max_*` value to `0` or
remove it. Keep the positive per-record `storage.max_report_bytes` bound.

The worker now requests the signer with `Wants` and startup ordering, allowing
chain discovery to continue if the signer stops. Signing still requires the
protected signer. `--software-only` preserves existing service files; an explicit
normal `sudo sh install.sh` updates an exact known previous worker unit without
starting the worker. Custom units require operator review.

New jobs default to Fifty3 and trusted server-clock scheduling. Existing Fifty2
jobs retain their median-time rule and remain supported through closure and
refund. Updating binaries does not rewrite deployed contracts or wallet state.
