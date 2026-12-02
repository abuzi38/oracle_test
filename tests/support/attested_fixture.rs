//! Synthetic wallet-backed V4 fixture. Never connects to a chain or sends funds.
#![allow(dead_code)]
use anyhow::Result;
use argent_runtime::{TxContext, state};
use kaspa_consensus_core::tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry};
use oracle_node::{
    attested,
    governance::{self, PaymentState, Tree},
    wallet::Wallet,
};
use serde_json::{Value, json};
pub const BIRTH: u64 = 500_000_001;
pub fn proof(prepared: &Value, index: usize, daa: u64) -> Value {
    let output = &prepared["transaction"]["outputs"][index];
    json!({"outpoint":{"transactionId":prepared["txid"],"index":index},"utxoEntry":{"amount":output["amount"],"scriptPublicKey":output["scriptPublicKey"],"blockDaaScore":daa.to_string(),"isCoinbase":false,"covenantId":output["covenant"]["covenantId"]}})
}
pub fn descriptor(prepared: &Value, daa: u64) -> Value {
    let mut stake = prepared["stake_state"].clone();
    stake["gate"] = proof(prepared, 0, daa);
    stake["token"] = proof(prepared, 1, daa);
    stake
}
pub struct Fixture {
    pub directory: tempfile::TempDir,
    pub wallet: Wallet,
    pub key: String,
    pub node: [u8; 32],
    pub network: [u8; 32],
    pub registered: Value,
    pub publication: Value,
    pub payment_head: Value,
}
impl Fixture {
    pub fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let wallet = Wallet::new(&directory.path().join("synthetic-wallet.json"));
        let identity = wallet.init()?;
        let key = identity["node_key"].as_str().unwrap().to_owned();
        let node = hex::decode(&key)?.try_into().unwrap();
        let network = governance::network_id("kaspa-mainnet");
        let artifacts = attested::artifacts()?;
        let builder = artifacts.builder()?;
        let token=builder.covenant_utxo(attested::TOKEN_ACTOR,state!{amount:attested::MIN_STAKE as i64,owner:node,owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]},attested::CARRIER,BIRTH-1,false,Some(oracle_node::chain::contracts::TOKEN_ID.parse()?))?;
        let token = json!({"amount_raw":attested::MIN_STAKE.to_string(),"outpoint":{"transactionId":"77".repeat(32),"index":0},"utxoEntry":{"amount":token.amount.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(token.script_public_key.script())},"blockDaaScore":(BIRTH-1).to_string(),"isCoinbase":false,"covenantId":oracle_node::chain::contracts::TOKEN_ID}});
        let base = |tag: u8| json!({"node_key":key,"network_id":hex::encode(network),"fee_rate_milli":"100000","max_fee_sompi":"100000000","funding_utxos":[funding(&key,tag)]});
        let mut r = base(1);
        r["token_utxos"] = json!([token]);
        r["amount_raw"] = json!(attested::MIN_STAKE.to_string());
        let registered = wallet.call("attested-register", r)?;
        let payment = PaymentState::new(
            network,
            [5; 32],
            node,
            2_000_000_000_000,
            300 * attested::CARRIER,
            attested::CARRIER,
        )?;
        let genesis = builder.build_unsigned(
            &TxContext::new()
                .input(
                    TransactionOutpoint::new("88".repeat(32).parse()?, 0),
                    UtxoEntry::new(
                        400 * attested::CARRIER,
                        ScriptPublicKey::new(0, hex::decode(format!("20{key}ac"))?.into()),
                        BIRTH - 1,
                        false,
                        None,
                    ),
                    vec![],
                    0,
                )
                .actor_genesis_output(
                    0,
                    "launch::payment",
                    "attested_payment::Payment",
                    payment.to_state()?,
                    payment.value()?,
                ),
        )?;
        let o = &genesis.outputs[0];
        let utxo = json!({"outpoint":{"transactionId":genesis.id().to_string(),"index":0},"utxoEntry":{"amount":o.value.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(o.script_public_key.script())},"blockDaaScore":BIRTH.to_string(),"isCoinbase":false,"covenantId":o.covenant.unwrap().covenant_id.to_string()}});
        let payment_head = json!({"payment_id":o.covenant.unwrap().covenant_id.to_string(),"job_txid":genesis.id().to_string(),"paid_keys":[],"closed":false,"state":payment,"utxo":utxo});
        let mut r = base(2);
        r["stake"] = descriptor(&registered, BIRTH);
        r["job_id"] = payment_head["job_txid"].clone();
        r["answer"] = json!({"round":0,"observed_at":2000000000,"values":[{"status":"ok","source_index":0,"value_json":"52.5235"}]});
        let publication = wallet.call("attested-answer", r)?;
        Ok(Self {
            directory,
            wallet,
            key,
            node,
            network,
            registered,
            publication,
            payment_head,
        })
    }
    pub fn request(&self, tag: u8) -> Value {
        json!({"node_key":self.key,"network_id":hex::encode(self.network),"fee_rate_milli":"100000","max_fee_sompi":"100000000","funding_utxos":[funding(&self.key,tag)]})
    }
    pub fn claim(&self) -> Result<Value> {
        let tree = Tree::new();
        let state: PaymentState = serde_json::from_value(self.payment_head["state"].clone())?;
        let key = governance::claim_key(&state.network, &state.job_id, &self.node);
        let mut request = self.request(3);
        request["stake"] = descriptor(&self.publication, BIRTH + 1);
        request["payment"] = json!({"state":state,"utxo":self.payment_head["utxo"]});
        request["receipt"] = json!({"envelope":self.publication["envelope"],"utxo":proof(&self.publication,2,BIRTH+1)});
        request["answer_hex"] = self.publication["transaction"]["payload"].clone();
        request["proof_hex"] = json!(hex::encode(tree.proof(key)));
        request["observed_daa_score"] = json!((BIRTH + attested::MATURITY_DAA + 1).to_string());
        self.wallet.call("attested-claim", request)
    }
}
pub fn funding(key: &str, tag: u8) -> Value {
    json!({"outpoint":{"transactionId":format!("{tag:02x}").repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","blockDaaScore":(BIRTH-1).to_string(),"isCoinbase":false,"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")}}})
}
