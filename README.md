![Oracle Node: external data, oracle network, staking and job rewards](assets/oracle-node-header.png)

# Oracle Node 1.0

Linux x86_64 · StakeV5 · `oracle-fifty-atomic/3` (Fifty2 compatible)

## Install

Requires Linux x86_64, systemd, Python 3 and glibc 2.39 or newer. No Rust build is required.

```sh
curl -fLO https://github.com/abuzi38/oracle_test/releases/download/v1.0.5/oracle-node-1.0.5-linux-x86_64.tar.gz
curl -fLO https://github.com/abuzi38/oracle_test/releases/download/v1.0.5/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf oracle-node-1.0.5-linux-x86_64.tar.gz
cd oracle-node-1.0.5-linux-x86_64
sudo sh install.sh --software-only
```

## Set up, in order

1. **Connect Kaspa:** use synchronized mainnet gRPC with UTXO indexing (`kaspad --utxoindex`).
   Set `rpc_server` identically in both files below; preserve other settings. Default: `127.0.0.1:16110`.

   ```sh
   sudoedit /etc/oracle-node2/config.json /etc/oracle-node2/signer.json
   sudo sh install.sh
   sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --doctor
   ```

   Installation adds service units and reuses compatible Kaspa; if the default endpoint is absent, it can install Kaspa and wait for synchronization.

2. **Create the wallet** in an interactive terminal:

   ```sh
   sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-init
   sudo systemctl enable --now oracle-node2-signer.service
   sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-info
   ```

   **The private key appears only once. Save it offline before typing `BACKUP CONFIRMED`. It cannot be displayed again.**

3. **Fund the address:** send SOLUNI504E and KAS for fees and refundable carriers.
4. **Deposit the stake:**

   ```sh
   sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-deposit 7000
   ```

   Eligibility requires **7,000 SOLUNI504E**, stake created before the job genesis, and strictly more than **864,000 DAA steps** of maturity.
   Top-ups and partial withdrawals reset maturity for the entire remaining stake.

5. **Start the worker:**

   ```sh
   sudo systemctl enable --now oracle-node2.service
   ```

## Commands

Run as root; replace `COMMAND`:

```sh
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json COMMAND
```

| Command | Purpose |
| --- | --- |
| `--status` | Show local node state. |
| `--doctor` | Check Kaspa synchronization and UTXO indexing. |
| `--wallet-info` / `--wallet-balance` | Show identity / check on-chain funds. |
| `--receipt-balance` | Show refundable receipt carriers. |
| `--kaspa-endpoint` / `--kaspa-probe` | Show RPC endpoint / check readiness. |
| `--contracts` / `--contract-source ID` | List pinned contracts / print source. |
| `--version` / `--help` | Show version / all options. |

Stop the worker before financial commands; leave the signer running. Restart afterward:

```sh
sudo systemctl stop oracle-node2.service
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json COMMAND
sudo systemctl start oracle-node2.service
```

| Command | Purpose |
| --- | --- |
| `--wallet-init` | Create the wallet once, interactively. |
| `--stake-deposit AMOUNT` / `--stake-topup AMOUNT` | Create / increase stake. |
| `--stake-withdraw-amount AMOUNT` / `--stake-withdraw` | Withdraw part / all stake. |
| `--receipt-reclaim TXID:INDEX` | Return one 0.5-KAS carrier; consumes its answer proof. |
| `--prepare-request FILE` / `--submit-prepared FILE` | Prepare / submit an operator transaction. |

Withdrawals need separate KAS fee funding. Reclaim receipts only after answer admission. `--job-builder FILE` and `--fifty-builder FILE` build or validate jobs without broadcasting.

| Service command | Purpose |
| --- | --- |
| `sudo systemctl start oracle-node2.service` | Start. |
| `sudo systemctl stop oracle-node2.service` | Stop. |
| `sudo systemctl restart oracle-node2.service` | Restart. |
| `sudo systemctl status oracle-node2.service` | Show service status. |
| `sudo systemctl disable --now oracle-node2.service` | Stop and disable automatic startup. |
| `sudo journalctl -u oracle-node2.service -f` | Follow logs. |
