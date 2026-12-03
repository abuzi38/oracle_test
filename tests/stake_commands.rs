//! Direct stake commands exercise real synthetic builders and mock consensus.
//! No public indexers, sockets, service commands or real wallet funds are used.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{
        Chain,
        contracts::{TOKEN_ID, address, spk, token_program},
        rpc::{Rpc, to_native_transaction},
    },
    cli::{Arguments, Command},
    config::Config,
    storage::Store,
    wallet::{
        Wallet,
        operator::{attach_input_proofs, validate_prepared},
        stake,
        token_index::{Reader, Snapshot, Source},
    },
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
const SCALE: u64 = 100_000_000;
#[derive(Clone, Copy)]
enum Outcome {
    Accept,
    Unknown,
}
struct Consensus {
    cells: Mutex<Vec<Value>>,
    sends: Mutex<Vec<Value>>,
    outcome: Outcome,
}
impl Rpc for Consensus {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","pastMedianTime":oracle_node::config::now()*1000,"virtualDaaScore":"1000"})
            }
            "getFeeEstimate" => json!({"estimate":{"priorityBucket":{"feerate":100}}}),
            "getMempoolEntry" => bail!("synthetic missing mempool entry"),
            "getUtxosByAddresses" => {
                let cells = self.cells.lock().unwrap();
                let selected: Vec<_> = cells
                    .iter()
                    .filter(|r| {
                        let bytes = hex::decode(
                            r["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                                .as_str()
                                .unwrap(),
                        )
                        .unwrap();
                        address(&bytes)
                            .is_ok_and(|a| p["addresses"].as_array().unwrap().contains(&json!(a)))
                    })
                    .cloned()
                    .collect();
                json!({"entries":selected})
            }
            "submitTransaction" => {
                let tx = &p["transaction"];
                self.sends.lock().unwrap().push(tx.clone());
                let native: kaspa_consensus_core::tx::Transaction =
                    to_native_transaction(tx)?.try_into()?;
                if matches!(self.outcome, Outcome::Unknown) {
                    bail!("synthetic timeout after send");
                }
                let mut cells = self.cells.lock().unwrap();
                cells.retain(|r| {
                    !tx["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|i| i["previousOutpoint"] == r["outpoint"])
                });
                for (index, out) in tx["outputs"].as_array().unwrap().iter().enumerate() {
                    cells.push(json!({"outpoint":{"transactionId":native.id().to_string(),"index":index},"utxoEntry":{"amount":out["amount"],"blockDaaScore":"500","isCoinbase":false,"covenantId":out["covenant"]["covenantId"],"scriptPublicKey":out["scriptPublicKey"]}}));
                }
                json!({"transactionId":native.id().to_string()})
            }
            _ => bail!("unexpected synthetic RPC {method}"),
        })
    }
}
struct Index {
    tokens: Vec<Value>,
    calls: Mutex<usize>,
}
impl Reader for Index {
    fn read(&self, source: Source, _: &str, _: &Value) -> Result<Snapshot> {
        assert_eq!(source, Source::Kasvio);
        *self.calls.lock().unwrap() += 1;
        Ok(Snapshot {
            total: self
                .tokens
                .iter()
                .map(|x| x["amount_raw"].as_str().unwrap().parse::<u128>().unwrap())
                .sum(),
            cells: self.tokens.clone(),
        })
    }
}
struct Setup {
    _root: tempfile::TempDir,
    wallet: Wallet,
    config: Config,
    store: Store,
    chain: Chain,
    rpc: Arc<Consensus>,
    index: Index,
    funding: Value,
}
fn setup(amounts: &[u64], outcome: Outcome) -> Result<Setup> {
    let root = tempfile::tempdir()?;
    let wallet = Wallet::new(&root.path().join("synthetic-wallet.json"));
    std::fs::write(
        &wallet.path,
        serde_json::to_vec(&json!({"network":"kaspa-mainnet","private_key":"31".repeat(32)}))?,
    )?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wallet.path, std::fs::Permissions::from_mode(0o600))?;
    }
    let info = wallet.info()?;
    let key = info["node_key"].as_str().unwrap();
    let tokens=amounts.iter().enumerate().map(|(n,whole)|json!({"asset":"soluni504e","amount_raw":(whole*SCALE).to_string(),"outpoint":{"transactionId":format!("{:02x}",n+30).repeat(32),"index":0},"utxoEntry":{"amount":"100000000","blockDaaScore":"100","isCoinbase":false,"covenantId":TOKEN_ID,"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token_program(whole*SCALE,&hex::decode(key).unwrap(),0).unwrap()))}}})).collect::<Vec<_>>();
    let funding = json!({"asset":"kas","outpoint":{"transactionId":"11".repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","blockDaaScore":"100","isCoinbase":false,"covenantId":null,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")}}});
    let mut cells = tokens.clone();
    cells.push(funding.clone());
    let rpc = Arc::new(Consensus {
        cells: Mutex::new(cells),
        sends: Mutex::new(vec![]),
        outcome,
    });
    let config = Config::from_value(
        &json!({"database":root.path().join("state.sqlite3"),"wallet":wallet.path,"compiler":PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc")),"max_fee_sompi":100000000}),
        root.path(),
    )?;
    let store = Store::open(&config.database, None)?;
    let chain = Chain::new(rpc.clone(), &config.compiler);
    Ok(Setup {
        _root: root,
        wallet,
        config,
        store,
        chain,
        rpc,
        index: Index {
            tokens,
            calls: Mutex::new(0),
        },
        funding,
    })
}
fn deposit(s: &Setup, amount: u64) -> Result<Value> {
    stake::deposit_with_reader(
        &s.chain,
        &s.store,
        &s.wallet,
        &s.config,
        amount * SCALE,
        &s.index,
    )
}
#[test]
fn direct_deposit_uses_three_token_inputs_and_sends_only_once() -> Result<()> {
    let s = setup(&[3000, 2500, 1500], Outcome::Accept)?;
    let result = deposit(&s, 7000)?;
    assert_eq!(result["status"], "accepted");
    assert_eq!(result["automatic_retry"], false);
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    let row = &s.store.wallet_transactions(None)?[0];
    assert_eq!(row["payload"]["stake_state"]["amount_raw"], "700000000000");
    assert_eq!(row["payload"]["inputs"].as_array().unwrap().len(), 4);
    validate_prepared(&row["payload"])?;
    Ok(())
}
#[test]
fn direct_deposit_refuses_four_required_token_inputs_without_sending() -> Result<()> {
    let s = setup(&[2000, 2000, 2000, 2000], Outcome::Accept)?;
    assert!(deposit(&s, 7000).is_err());
    assert!(s.rpc.sends.lock().unwrap().is_empty());
    assert!(s.store.wallet_transactions(None)?.is_empty());
    Ok(())
}
#[test]
fn unknown_deposit_reuses_exact_inputs_on_explicit_retry_and_blocks_other_amount() -> Result<()> {
    let s = setup(&[14000], Outcome::Unknown)?;
    let first = deposit(&s, 7000)?;
    assert_eq!(first["status"], "unknown");
    let held = s.store.reserved_inputs()?;
    assert!(deposit(&s, 14000).is_err());
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    let second = deposit(&s, 7000)?;
    assert_eq!(second["txid"], first["txid"]);
    assert_eq!(s.store.reserved_inputs()?, held);
    let sends = s.rpc.sends.lock().unwrap();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0], sends[1]);
    assert_eq!(*s.index.calls.lock().unwrap(), 1);
    Ok(())
}
#[test]
fn confirmed_active_deposit_blocks_another_deposit() -> Result<()> {
    let s = setup(&[14000], Outcome::Accept)?;
    deposit(&s, 7000)?;
    assert!(deposit(&s, 7000).is_err());
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    Ok(())
}
#[test]
fn direct_withdraw_returns_the_exact_live_stake_without_another_registration() -> Result<()> {
    let s = setup(&[14000], Outcome::Accept)?;
    deposit(&s, 14000)?;
    let result = stake::withdraw(&s.chain, &s.store, &s.wallet, &s.config)?;
    assert_eq!(result["status"], "accepted");
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 2);
    let sends = s.rpc.sends.lock().unwrap();
    let out = &sends[1]["outputs"][0];
    let key = s.wallet.info()?["node_key"].as_str().unwrap().to_owned();
    assert_eq!(out["covenant"]["covenantId"], TOKEN_ID);
    assert_eq!(
        out["scriptPublicKey"]["scriptPublicKey"],
        hex::encode(spk(&token_program(14000 * SCALE, &hex::decode(key)?, 0)?))
    );
    Ok(())
}
#[test]
fn reserved_live_stake_cannot_be_used_by_a_second_withdraw_intent() -> Result<()> {
    let s = setup(&[14000], Outcome::Accept)?;
    deposit(&s, 14000)?;
    let rows = s.store.wallet_transactions(None)?;
    let gate = &rows[0]["payload"]["stake_state"]["gate"]["outpoint"];
    s.store.save_wallet_transaction(&json!({"txid":"99".repeat(32),"inputs":[{"txid":gate["transactionId"],"index":gate["index"]}]}),"prepared")?;
    assert!(stake::withdraw(&s.chain, &s.store, &s.wallet, &s.config).is_err());
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    Ok(())
}
#[test]
fn rejected_deposit_is_manually_repriced_with_the_same_complete_input_set() -> Result<()> {
    let s = setup(&[7000], Outcome::Unknown)?;
    let identity = s.wallet.info()?;
    let request = json!({"node_key":identity["node_key"],"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"amount_raw":"700000000000","token_utxos":s.index.tokens,"funding_utxos":[s.funding],"fee_rate_milli":"1000","minimum_relay_fee_rate_milli":"1000","max_fee_sompi":"100000000"});
    let mut old = s.wallet.call("stake-v5-register", request.clone())?;
    attach_input_proofs(&mut old, &request)?;
    validate_prepared(&old)?;
    s.store.save_wallet_transaction(&old, "prepared")?;
    s.store
        .begin_wallet_submission(old["txid"].as_str().unwrap())?;
    s.store.record_wallet_delivery(
        old["txid"].as_str().unwrap(),
        "rejected",
        Some("synthetic relay rejection"),
    )?;
    // A durably identified manual submission is never retried by the daemon.
    let mut daemon = oracle_node::daemon::Daemon::new(
        s.config.clone(),
        Chain::new(s.chain.rpc.clone(), &s.config.compiler),
        false,
    )?;
    daemon.reconcile(oracle_node::config::now())?;
    assert!(s.rpc.sends.lock().unwrap().is_empty());
    assert_eq!(
        s.store
            .wallet_delivery(old["txid"].as_str().unwrap())?
            .unwrap()["status"],
        "rejected"
    );
    daemon.shutdown(std::time::Duration::from_secs(1));
    let result = deposit(&s, 7000)?;
    assert_eq!(result["status"], "unknown");
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    let rows = s.store.wallet_transactions(None)?;
    assert_eq!(rows.len(), 2);
    let newer = rows.iter().find(|r| r["txid"] != old["txid"]).unwrap();
    assert_eq!(newer["payload"]["inputs"], old["inputs"]);
    assert_eq!(newer["payload"]["input_utxos"], old["input_utxos"]);
    assert!(
        newer["payload"]["fee_sompi"]
            .as_str()
            .unwrap()
            .parse::<u64>()?
            > old["fee_sompi"].as_str().unwrap().parse::<u64>()?
    );
    assert_eq!(
        s.store
            .prepared_transaction(old["txid"].as_str().unwrap())?,
        Some(old.clone())
    );
    assert_eq!(
        s.store
            .wallet_delivery(old["txid"].as_str().unwrap())?
            .unwrap()["status"],
        "replaced"
    );
    Ok(())
}
#[test]
fn direct_cli_syntax_and_decimal_stake_amounts_are_explicit() -> Result<()> {
    assert_eq!(
        Arguments::parse(
            ["--stake-profile", "v5", "--stake-topup", "0.00000001"].map(str::to_owned)
        )?
        .stake_profile,
        5
    );
    assert!(Arguments::parse(["--stake-topup", "1"].map(str::to_owned)).is_ok());
    assert!(
        Arguments::parse(["--stake-profile", "v4", "--stake-withdraw"].map(str::to_owned))
            .unwrap_err()
            .to_string()
            .contains("unsupported")
    );
    assert_eq!(stake::positive_token_amount("0.00000001")?, 1);
    assert!(stake::positive_token_amount("0").is_err());
    assert!(stake::positive_token_amount("92233720368.54775808").is_err());
    assert_eq!(
        Arguments::parse(["--receipt-balance"].map(str::to_owned))?.command,
        Command::ReceiptBalance
    );
    assert_eq!(
        Arguments::parse(["--receipt-reclaim", "abc:2"].map(str::to_owned))?.command,
        Command::ReceiptReclaim("abc:2".into())
    );
    assert!(Arguments::parse(["--receipt-reclaim"].map(str::to_owned)).is_err());
    assert_eq!(
        Arguments::parse(["--stake-deposit", "7000"].map(str::to_owned))?.command,
        Command::StakeDeposit("7000".into())
    );
    assert_eq!(
        Arguments::parse(["--stake-withdraw"].map(str::to_owned))?.command,
        Command::StakeWithdraw
    );
    assert_eq!(stake::positive_token_amount("7000")?, 7000 * SCALE);
    assert_eq!(
        stake::positive_token_amount("7000.00000001")?,
        7000 * SCALE + 1
    );
    for invalid in [
        "-7000",
        "7000.",
        "7000.000000001",
        "7e3",
        "NaN",
        "18446744073709551615",
    ] {
        assert!(stake::positive_token_amount(invalid).is_err(), "{invalid}");
    }
    assert!(Arguments::parse(["--stake-deposit"].map(str::to_owned)).is_err());
    assert!(
        Arguments::parse(["--stake-deposit", "7000", "--stake-withdraw"].map(str::to_owned))
            .is_err()
    );
    Ok(())
}

#[test]
fn explicit_v5_installments_and_partial_full_withdrawals_use_canonical_live_pairs() -> Result<()> {
    let s = setup(&[14000], Outcome::Accept)?;
    let run = |op, amount, reader: &dyn Reader| {
        oracle_node::wallet::stake_v5::execute_with_reader(
            &s.chain, &s.store, &s.wallet, &s.config, op, amount, reader,
        )
    };
    assert_eq!(
        run("stake-v5-register", Some(3000 * SCALE), &s.index)?["status"],
        "accepted"
    );
    let node = s.wallet.info()?["node_key"].as_str().unwrap().to_owned();
    let live = oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["amount_raw"], "300000000000");
    let initial_branch = s.rpc.cells.lock().unwrap().clone();
    let change_script = hex::encode(spk(&token_program(11000 * SCALE, &hex::decode(&node)?, 0)?));
    let mut token = s
        .rpc
        .cells
        .lock()
        .unwrap()
        .iter()
        .find(|r| r["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] == change_script)
        .unwrap()
        .clone();
    token["asset"] = json!("soluni504e");
    token["amount_raw"] = json!((11000 * SCALE).to_string());
    let index = Index {
        tokens: vec![token],
        calls: Mutex::new(0),
    };
    assert_eq!(
        run("stake-v5-topup", Some(4000 * SCALE), &index)?["status"],
        "accepted"
    );
    let live = oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["amount_raw"], "700000000000");
    assert_eq!(live[0]["genesis_atoms"], "300000000000");
    let topup_branch = s.rpc.cells.lock().unwrap().clone();
    // Same conservative demotion used by reorg recovery when scanner anchors
    // are absent: a consumed ancestor is re-proved by its live descendant.
    let db = rusqlite::Connection::open(&s.config.database)?;
    db.execute("UPDATE wallet_transactions SET status='submitted'", [])?;
    assert_eq!(
        run("stake-v5-withdraw-partial", Some(6999 * SCALE), &index)?["status"],
        "accepted"
    );
    let live = oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?;
    assert_eq!(live[0]["amount_raw"], "100000000");
    let current_branch = s.rpc.cells.lock().unwrap().clone();
    *s.rpc.cells.lock().unwrap() = initial_branch.clone();
    db.execute("UPDATE wallet_transactions SET status='submitted'", [])?;
    let count = s.rpc.sends.lock().unwrap().len();
    assert!(
        run("stake-v5-withdraw", None, &index).is_err(),
        "lost branch cannot authorize a different withdrawal"
    );
    assert_eq!(s.rpc.sends.lock().unwrap().len(), count);
    *s.rpc.cells.lock().unwrap() = current_branch;
    assert_eq!(
        run("stake-v5-withdraw", None, &index)?["status"],
        "accepted"
    );
    assert!(
        oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?
            .is_empty()
    );
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 4);
    let remaining = s.store.wallet_transactions(Some(&["submitted"]))?;
    for row in remaining {
        oracle_node::wallet::submission::submit_once(
            &s.chain,
            &s.store,
            &row["payload"],
            s.config.max_fee_sompi,
        )?;
    }
    s.store.prune_expired(oracle_node::config::now() as i64)?;
    assert!(
        s.store.wallet_transactions(None)?.is_empty(),
        "final wallet rows actually pruned"
    );
    let final_branch = s.rpc.cells.lock().unwrap().clone();
    *s.rpc.cells.lock().unwrap() = initial_branch;
    assert_eq!(
        oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?[0]["amount_raw"],
        "300000000000",
        "old amount survives GC for reorg discovery"
    );
    *s.rpc.cells.lock().unwrap() = topup_branch;
    assert_eq!(
        oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?[0]["amount_raw"],
        "700000000000",
        "topup amount survives GC"
    );
    *s.rpc.cells.lock().unwrap() = final_branch;
    assert!(
        oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?
            .is_empty()
    );
    Ok(())
}
#[test]
fn explicit_v5_one_atom_is_refundable_and_zero_does_not_send() -> Result<()> {
    let s = setup(&[7000], Outcome::Accept)?;
    assert!(
        oracle_node::wallet::stake_v5::execute_with_reader(
            &s.chain,
            &s.store,
            &s.wallet,
            &s.config,
            "stake-v5-register",
            Some(0),
            &s.index
        )
        .is_err()
    );
    assert!(s.rpc.sends.lock().unwrap().is_empty());
    assert_eq!(
        oracle_node::wallet::stake_v5::execute_with_reader(
            &s.chain,
            &s.store,
            &s.wallet,
            &s.config,
            "stake-v5-register",
            Some(1),
            &s.index
        )?["status"],
        "accepted"
    );
    assert_eq!(
        oracle_node::wallet::stake_v5::execute_with_reader(
            &s.chain,
            &s.store,
            &s.wallet,
            &s.config,
            "stake-v5-withdraw",
            None,
            &s.index
        )?["status"],
        "accepted"
    );
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 2);
    Ok(())
}

#[test]
fn explicit_receipt_balance_and_reclaim_survive_independent_stake_withdrawal() -> Result<()> {
    let s = setup(&[7000], Outcome::Accept)?;
    deposit(&s, 7000)?;
    let node = s.wallet.info()?["node_key"].as_str().unwrap().to_owned();
    let mut descriptor = s.store.wallet_transactions(None)?[0]["payload"]["stake_state"].clone();
    for field in ["gate", "token"] {
        descriptor[field]["utxoEntry"]["blockDaaScore"] = json!("500");
    }
    let funding = s
        .rpc
        .cells
        .lock()
        .unwrap()
        .iter()
        .find(|r| r["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] == format!("20{node}ac"))
        .unwrap()
        .clone();
    let payload = [
        b"ORAKEL-JOB-ANSWER\0v2\0".as_slice(),
        &oracle_node::governance::network_id("kaspa-mainnet"),
        &[0x42; 32],
        hex::decode(&node)?.as_slice(),
        &[0u8; 8],
        b"synthetic fixture",
    ]
    .concat();
    let request = json!({"node_key":node,"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"stake":descriptor,"job_id":"42".repeat(32),"round":"0","payload_hex":hex::encode(payload),"funding_utxos":[funding],"fee_rate_milli":"100000","max_fee_sompi":"100000000"});
    let key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &[0x31; 32])?;
    let mut prepared = oracle_node::stake_v5::builder::build("stake-v5-attest", &request, &key)?;
    prepared["stake_operation"] = json!("stake-v5-attest");
    attach_input_proofs(&mut prepared, &request)?;
    validate_prepared(&prepared)?;
    s.store.save_wallet_transaction(&prepared, "prepared")?;
    oracle_node::wallet::submission::submit_once(
        &s.chain,
        &s.store,
        &prepared,
        s.config.max_fee_sompi,
    )?;
    let balance = oracle_node::wallet::receipts::balance(&s.chain, &s.store, &s.wallet, &s.config)?;
    assert_eq!(balance["receipt_count"], 1);
    assert_eq!(balance["receipt_carrier_sompi"], "50000000");
    assert_eq!(balance["broadcast"], false);
    oracle_node::wallet::submission::submit_once(
        &s.chain,
        &s.store,
        &prepared,
        s.config.max_fee_sompi,
    )?;
    s.store.prune_expired(oracle_node::config::now() as i64)?;
    assert!(
        !s.store
            .wallet_transactions(None)?
            .iter()
            .any(|r| r["txid"] == prepared["txid"]),
        "receipt wallet row actually pruned"
    );
    assert_eq!(
        oracle_node::wallet::receipts::balance(&s.chain, &s.store, &s.wallet, &s.config)?["receipt_count"],
        1,
        "durable receipt hint survives GC"
    );
    stake::withdraw(&s.chain, &s.store, &s.wallet, &s.config)?;
    let after = oracle_node::wallet::receipts::balance(&s.chain, &s.store, &s.wallet, &s.config)?;
    assert_eq!(
        after["receipt_count"], 1,
        "stake withdrawal does not silently reclaim answer proofs"
    );
    let id = format!("{}:2", prepared["txid"].as_str().unwrap());
    let result =
        oracle_node::wallet::receipts::reclaim(&s.chain, &s.store, &s.wallet, &s.config, &id)?;
    assert_eq!(result["status"], "accepted");
    assert!(result["fee_sompi"].as_str().unwrap().parse::<u64>()? > 0);
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 4);
    assert_eq!(
        oracle_node::wallet::receipts::balance(&s.chain, &s.store, &s.wallet, &s.config)?["receipt_count"],
        0
    );
    assert_eq!(
        oracle_node::wallet::receipts::reclaim(&s.chain, &s.store, &s.wallet, &s.config, &id)?["status"],
        "confirmed"
    );
    assert_eq!(
        s.rpc.sends.lock().unwrap().len(),
        4,
        "accepted retry cannot spend twice"
    );
    Ok(())
}

#[test]
fn wallet_stake_lock_blocks_concurrent_commands_before_any_submission() -> Result<()> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let s = setup(&[7000], Outcome::Accept)?;
    let mut path = s.wallet.path.as_os_str().to_os_string();
    path.push(".stake.lock");
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(std::path::Path::new(&path))?;
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert!(
        deposit(&s, 7000)
            .unwrap_err()
            .to_string()
            .contains("another stake command")
    );
    assert!(
        stake::withdraw(&s.chain, &s.store, &s.wallet, &s.config)
            .unwrap_err()
            .to_string()
            .contains("another stake command")
    );
    assert!(s.rpc.sends.lock().unwrap().is_empty());
    assert_eq!(*s.index.calls.lock().unwrap(), 0);
    assert!(s.store.wallet_transactions(None)?.is_empty());
    drop(lock);
    assert_eq!(deposit(&s, 7000)?["status"], "accepted");
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    Ok(())
}
#[test]
fn symlink_or_publicly_readable_stake_lock_is_rejected_without_touching_wallet_state() -> Result<()>
{
    use std::os::unix::fs::{PermissionsExt, symlink};
    for symlinked in [true, false] {
        let s = setup(&[7000], Outcome::Accept)?;
        let mut path = s.wallet.path.as_os_str().to_os_string();
        path.push(".stake.lock");
        let path = PathBuf::from(path);
        let target = s._root.path().join("sentinel");
        std::fs::write(&target, b"preserve")?;
        if symlinked {
            symlink(&target, &path)?;
        } else {
            std::fs::write(&path, b"preserve")?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
        }
        assert!(deposit(&s, 7000).is_err());
        assert!(s.rpc.sends.lock().unwrap().is_empty());
        assert_eq!(*s.index.calls.lock().unwrap(), 0);
        assert_eq!(std::fs::read(&target)?, b"preserve");
        assert!(s.store.wallet_transactions(None)?.is_empty());
    }
    Ok(())
}

#[test]
fn unsupported_pending_stake_profiles_stop_without_unlocking_or_signing() -> Result<()> {
    for payload in [
        json!({"operation":"attested-register"}),
        json!({"stake_state":{"protocol":4}}),
        json!({"stake_state":{"protocol":"5"}}),
        json!({"manifest":{"profile":"oracle-fifty-atomic/1"}}),
        json!({"fifty_origin":{}}),
    ] {
        let s = setup(&[7000], Outcome::Accept)?;
        let mut payload = payload;
        payload["txid"] = json!("99".repeat(32));
        payload["inputs"] = json!([{"txid":s.funding["outpoint"]["transactionId"],"index":0}]);
        s.store.save_wallet_transaction(&payload, "prepared")?;
        let rows = s.store.wallet_transactions(None)?;
        let reservations = s.store.reserved_inputs()?;
        let keyfile = std::fs::read(&s.wallet.path)?;
        assert!(
            deposit(&s, 7000)
                .unwrap_err()
                .to_string()
                .contains("only V5")
        );
        assert_eq!(s.store.wallet_transactions(None)?, rows);
        assert_eq!(s.store.reserved_inputs()?, reservations);
        assert_eq!(std::fs::read(&s.wallet.path)?, keyfile);
        assert!(s.rpc.sends.lock().unwrap().is_empty());
        assert_eq!(*s.index.calls.lock().unwrap(), 0);
    }
    Ok(())
}
#[test]
fn unsupported_wallet_operations_fail_before_opening_any_key_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    let wallet = Wallet::new(&root.path().join("absent-wallet.json"));
    for operation in [
        "attested-register",
        "attested-answer",
        "attested-withdraw",
        "attested-reclaim",
        "job-create",
        "job-refund",
    ] {
        assert!(
            wallet
                .call(operation, json!({}))
                .unwrap_err()
                .to_string()
                .contains("unsupported wallet operation")
        );
    }
    assert!(!wallet.path.exists());
    Ok(())
}
#[test]
fn current_v5_journal_names_do_not_imply_an_unsupported_active_stake_profile() -> Result<()> {
    let mut s = setup(&[1], Outcome::Accept)?;
    assert!(oracle_node::wallet::operator::ensure_v5_only(&s.config, &s.store).is_ok());
    s.config.governance_registration = json!({"protocol":4});
    assert!(oracle_node::wallet::operator::ensure_v5_only(&s.config, &s.store).is_err());
    s.config.governance_registration = Value::Null;
    assert_eq!(deposit(&s, 1)?["stake"]["protocol"], 5);
    Ok(())
}

#[path = "support/wallet_stake_funding.rs"]
mod wallet_funding;
