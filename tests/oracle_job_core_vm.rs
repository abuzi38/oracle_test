//! Offline native-VM proof for the bounded typed OracleJob prototype.
//! Uses genuine pinned stake/token programs and synthetic native UTXOs/context.
//! No RPC, broadcasting, real funds, DAG or live-chain acceptance claims.
#[path = "support/job_governance/mod.rs"]
mod fixture;
#[path = "support/oracle_job_core_lab.rs"]
mod lab;

use anyhow::{Context, Result};
use argent_runtime::{ArtifactValue, CovenantOutput, EntryCall, TxContext, args, state};
use fixture::{KAS, execute_at_daa, key, p2pk, public, signature};
use kaspa_consensus_core::tx::{CovenantBinding, Transaction, TransactionOutpoint, UtxoEntry};
use kaspa_txscript::{deserialize_i64, script_builder::ScriptBuilder, serialize_i64};
use lab::{
    ATOMS, BIRTH, FEE, FUND, Lab, STAKE, StakeCell, State, TOKEN, TOKEN_ACTOR, WAIT, successor,
    token_state,
};

const JOB: &str = "oracle_job::Job";
const CONSUMER: &str = "oracle_consumer::Consumer";
const PLEDGE: &str = "job_pledge::Pledge";
const NETWORK: [u8; 32] = [9; 32];
const MANIFEST: &[u8] =
    br#"{"name":"offline typed fixture","sources":["https://example.test/price"]}"#;
fn manifest_hash() -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(MANIFEST).to_vec()
}
const REFUND: i64 = 2_000_000_000_000;

fn integer_bytes(value: i64) -> Result<Vec<u8>> {
    Ok(serialize_i64(value, Some(8))?.to_vec())
}
fn bytes(st: &State, field: &str) -> Vec<u8> {
    match &st[field] {
        ArtifactValue::Bytes(v) => v.clone(),
        _ => panic!("bytes field {field}"),
    }
}
fn set_int(st: &mut State, field: &str, value: i64) {
    st.insert(field.into(), ArtifactValue::Int(value));
}
fn payload(job: [u8; 32], node: u8, kind: i64, scale: i64, value: i64) -> Result<Vec<u8>> {
    let mut payload = b"ORAKEL-JOB-ANSWER\0v2\0".to_vec();
    payload.extend(NETWORK);
    payload.extend(job);
    payload.extend(public(&key(node)));
    payload.extend([0u8; 8]);
    payload.extend(b"TYPED1");
    payload.push(kind as u8);
    payload.push(scale as u8);
    payload.extend(integer_bytes(value)?);
    Ok(payload)
}

#[test]
fn typed_fixed_width_script_numbers_are_canonical_and_not_twos_complement() -> Result<()> {
    for value in [
        0,
        1,
        -1,
        127,
        -127,
        128,
        -128,
        60_493_000_000i64,
        -60_493_000_000,
        i64::MAX,
        -i64::MAX,
    ] {
        let encoded = integer_bytes(value)?;
        assert_eq!(encoded.len(), 8);
        assert_eq!(deserialize_i64(&encoded, false)?, value);
    }
    assert_eq!(integer_bytes(-1)?, vec![1, 0, 0, 0, 0, 0, 0, 128]);
    assert_ne!(integer_bytes(-1)?, (-1i64).to_le_bytes());
    assert!(integer_bytes(i64::MIN).is_err());
    Ok(())
}

struct Core {
    state: State,
    cell: CovenantOutput,
    pledge_state: State,
    pledge: CovenantOutput,
    pledge_tokens: State,
    pledge_token: CovenantOutput,
    author: TransactionOutpoint,
    consumer_state: State,
    consumer: CovenantOutput,
}

fn job_state(kind: i64, scale: i64, consumer: &CovenantOutput) -> State {
    state! {
        data: vec![0u8;539], network: NETWORK.to_vec(), manifestHash: manifest_hash(),
        queryAt: 1_800_000_000_000i64, sourceCount: 1i64, typeKind: kind,
        decimalScale: scale, minValue: if kind==3 {0i64}else{-1_000_000_000_000i64}, maxValue: if kind==3 {1i64}else{1_000_000_000_000i64},
        decisionRule: if kind==3 {1i64}else{2i64}, minimumNodes:3i64,minimumWeight:if kind==3{5i64}else{6i64},
        creator:public(&key(7)),consumerId:consumer.covenant_id.as_bytes().to_vec(),refundAfter:REFUND
    }
}
fn pledge_state() -> Result<State> {
    Ok(
        state! {owner:public(&key(7)),refundAfter:REFUND,tokenId:hex::decode(TOKEN)?,
        tokenTemplateHash:hex::decode(lab::TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,
        tokenExtension:vec![0u8;32],tokenDecimals:8i64,boundJobId:vec![0u8;32]},
    )
}

impl Core {
    fn from_consumer(
        lab: &Lab,
        kind: i64,
        scale: i64,
        consumer_state: State,
        consumer: CovenantOutput,
        initial_data: Option<Vec<u8>>,
    ) -> Result<Self> {
        let builder = lab.builder()?;
        let owner = key(7);
        let author = TransactionOutpoint::new("ee".repeat(32).parse()?, 0);
        let mut state = job_state(kind, scale, &consumer);
        if let Some(data) = initial_data {
            state.insert("data".into(), ArtifactValue::Bytes(data));
        }
        let pledge_state = pledge_state()?;
        let gate = builder.genesis_output(PLEDGE, pledge_state.clone(), KAS)?;
        let tokens = token_state(
            210_000_000_000,
            gate.script_public_key.script()[2..34].to_vec(),
            3,
        );
        let initial = token_state(210_000_000_000, public(&owner), 0);
        let entries = vec![
            UtxoEntry::new(400 * KAS, p2pk(&public(&owner)), BIRTH - 1, false, None),
            builder.covenant_utxo(
                TOKEN_ACTOR,
                initial.clone(),
                KAS,
                BIRTH - 1,
                false,
                Some(TOKEN.parse()?),
            )?,
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            let mut witness = vec![0u8];
            witness.extend(sig);
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .input(author, entries[0].clone(), vec![], 0)
                    .actor_input(
                        TOKEN_ACTOR,
                        initial.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], witness]),
                        TransactionOutpoint::new("ef".repeat(32).parse()?, 0),
                        entries[1].clone(),
                        0,
                    )
                    .actor_genesis_output(0, "launch::job", JOB, state.clone(), 301 * KAS)
                    .actor_genesis_output(0, "launch::pledge", PLEDGE, pledge_state.clone(), KAS)
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        KAS,
                    )
                    .output(p2pk(&public(&owner)), None, 98 * KAS - FEE),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut tx = make(signature(&unsigned, &entries, 1, &owner))?;
        tx.inputs[0].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 0, &owner))?
            .drain();
        let (fee, mass) =
            execute_at_daa(&mut tx, &entries, BIRTH + 10).context("job+pledge native genesis")?;
        println!("job genesis mass={mass} fee_sompi={fee}");
        Ok(Self {
            state,
            cell: successor(&tx, 0, BIRTH + 10)?,
            pledge_state,
            pledge: successor(&tx, 1, BIRTH + 10)?,
            pledge_tokens: tokens,
            pledge_token: successor(&tx, 2, BIRTH + 10)?,
            author,
            consumer_state,
            consumer,
        })
    }
}

impl Core {
    fn new(lab: &Lab, kind: i64, scale: i64) -> Result<Self> {
        let mut core = Self::new_unactivated(lab, kind, scale, false)?;
        core.activate(lab)?;
        Ok(core)
    }
    fn new_unactivated(lab: &Lab, kind: i64, scale: i64, forged: bool) -> Result<Self> {
        let builder = lab.builder()?;
        let owner = key(7);
        let st = state! {owner:public(&owner),nonce:vec![11u8;32],boundJobId:vec![0u8;32],manifestHash:manifest_hash(),finalValue:0i64,finalStatus:0i64};
        let entries = vec![UtxoEntry::new(
            FUND,
            p2pk(&public(&owner)),
            BIRTH - 1,
            false,
            None,
        )];
        let mut tx = builder.build_unsigned(
            &TxContext::new()
                .input(
                    TransactionOutpoint::new("ed".repeat(32).parse()?, 0),
                    entries[0].clone(),
                    vec![],
                    0,
                )
                .actor_genesis_output(0, "launch::consumer", CONSUMER, st.clone(), KAS)
                .output(p2pk(&public(&owner)), None, FUND - KAS - FEE),
        )?;
        tx.inputs[0].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 0, &owner))?
            .drain();
        execute_at_daa(&mut tx, &entries, BIRTH)?;
        let consumer = successor(&tx, 0, BIRTH)?;
        let initial_data = if forged {
            let mut d = vec![0u8; 539];
            d[0] = 1;
            d[10..18].copy_from_slice(&integer_bytes(BIRTH as i64 + 10)?);
            Some(d)
        } else {
            None
        };
        Self::from_consumer(lab, kind, scale, st, consumer, initial_data)
    }
    fn activate(&mut self, lab: &Lab) -> Result<()> {
        let builder = lab.builder()?;
        let owner = key(7);
        let mut next = self.state.clone();
        let mut data = bytes(&next, "data");
        data[0] = 1;
        data[10..18].copy_from_slice(&integer_bytes(BIRTH as i64 + 10)?);
        data[18..50].copy_from_slice(&self.pledge.covenant_id.as_bytes());
        next.insert("data".into(), ArtifactValue::Bytes(data));
        let mut pledge = self.pledge_state.clone();
        pledge.insert(
            "boundJobId".into(),
            ArtifactValue::Bytes(self.cell.covenant_id.as_bytes().to_vec()),
        );
        let pledge_spk = builder
            .genesis_output(PLEDGE, pledge.clone(), KAS)?
            .script_public_key;
        let next_hash = pledge_spk.script()[2..34].to_vec();
        let tokens = token_state(210_000_000_000, next_hash.clone(), 3);
        let entries = vec![
            self.cell.utxo.clone(),
            self.pledge.utxo.clone(),
            self.pledge_token.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
        ];
        let mut tx = builder.build_unsigned(
            &TxContext::new()
                .actor_input(
                    JOB,
                    self.state.clone(),
                    EntryCall::new("activate").args(args![
                        self.author.transaction_id.as_bytes().to_vec(),
                        self.author.index as i64,
                        self.pledge.covenant_id.as_bytes().to_vec()
                    ]),
                    self.cell.outpoint,
                    entries[0].clone(),
                    0,
                )
                .actor_input(
                    PLEDGE,
                    self.pledge_state.clone(),
                    EntryCall::new("activate")
                        .args(args![self.cell.covenant_id.as_bytes().to_vec(), next_hash]),
                    self.pledge.outpoint,
                    entries[1].clone(),
                    0,
                )
                .actor_input(
                    TOKEN_ACTOR,
                    self.pledge_tokens.clone(),
                    EntryCall::new("transfer").args(args![vec![tokens.clone()], vec![0u8, 1]]),
                    self.pledge_token.outpoint,
                    entries[2].clone(),
                    0,
                )
                .input(
                    TransactionOutpoint::new("ec".repeat(32).parse()?, 0),
                    entries[3].clone(),
                    vec![],
                    0,
                )
                .actor_output(
                    JOB,
                    next.clone(),
                    CovenantBinding::new(0, self.cell.covenant_id),
                    self.cell.utxo.amount,
                )
                .actor_output(
                    PLEDGE,
                    pledge.clone(),
                    CovenantBinding::new(1, self.pledge.covenant_id),
                    KAS,
                )
                .actor_output(
                    TOKEN_ACTOR,
                    tokens.clone(),
                    CovenantBinding::new(2, TOKEN.parse()?),
                    KAS,
                )
                .output(p2pk(&public(&owner)), None, FUND - FEE)
                .lock_time(1_800_000_000_000)
                .payload(MANIFEST.to_vec()),
        )?;
        tx.inputs[3].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 3, &owner))?
            .drain();
        let (fee, mass) =
            execute_at_daa(&mut tx, &entries, BIRTH + 11).context("activate real job pledge")?;
        println!("activation mass={mass} fee_sompi={fee}");
        self.state = next;
        self.pledge_state = pledge;
        self.pledge_tokens = tokens;
        self.cell = successor(&tx, 0, BIRTH + 11)?;
        self.pledge = successor(&tx, 1, BIRTH + 11)?;
        self.pledge_token = successor(&tx, 2, BIRTH + 11)?;
        Ok(())
    }
}

struct Admission {
    tx: Transaction,
    entries: Vec<UtxoEntry>,
    state: State,
}
impl Core {
    fn prepare_admission(
        &self,
        lab: &Lab,
        stake: &StakeCell,
        value: i64,
        mode: &str,
    ) -> Result<Admission> {
        let builder = lab.builder()?;
        let node = key(stake.node);
        let sponsor = key(2);
        let (receipt_state, receipt) = stake.receipt.as_ref().expect("published receipt");
        let atoms = match stake.state["lockedAtoms"] {
            ArtifactValue::Int(v) => v,
            _ => unreachable!(),
        };
        let mut next = self.state.clone();
        let mut data = bytes(&next, "data");
        let count = data[1] as usize;
        let total = deserialize_i64(&data[2..10], false)?;
        let weight = atoms / ATOMS;
        let mut record = public(&node);
        record.extend(stake.gate.covenant_id.as_bytes());
        record.extend(integer_bytes(atoms)?);
        record.extend(integer_bytes(weight)?);
        record.extend(integer_bytes(value)?);
        record.extend(bytes(receipt_state, "answerHash"));
        data[1] = (count + 1) as u8;
        data[2..10].copy_from_slice(&integer_bytes(total + weight)?);
        if count < 4 {
            data[50 + 120 * count..50 + 120 * (count + 1)].copy_from_slice(&record);
        }
        if mode == "rewrite-old" {
            data[130] ^= 1;
        }
        if mode == "weight" {
            data[50 + 120 * count + 72] ^= 1;
        }
        next.insert("data".into(), ArtifactValue::Bytes(data));
        if mode == "policy" {
            set_int(&mut next, "decimalScale", 1);
        }
        let entries = vec![
            stake.gate.utxo.clone(),
            stake.token.utxo.clone(),
            self.cell.utxo.clone(),
            receipt.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH - 1, false, None),
        ];
        let data_value = match self.state["typeKind"] {
            ArtifactValue::Int(v) => v,
            _ => unreachable!(),
        };
        let scale = match self.state["decimalScale"] {
            ArtifactValue::Int(v) => v,
            _ => unreachable!(),
        };
        let maturity =
            u64::from_le_bytes(bytes(&stake.state, "birthDaa").try_into().unwrap()) + WAIT;
        let payload = payload(
            self.cell.covenant_id.as_bytes(),
            stake.node,
            data_value,
            scale,
            if mode == "wrong-payload" {
                value + 1
            } else {
                value
            },
        )?;
        let make = |stake_sig: Vec<u8>, job_sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        STAKE,
                        stake.state.clone(),
                        EntryCall::new("advance").args(args![
                            stake_sig,
                            stake.author.transaction_id.as_bytes().to_vec(),
                            stake.author.index as i64
                        ]),
                        stake.gate.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        stake.tokens.clone(),
                        EntryCall::new("transfer")
                            .args(args![vec![stake.tokens.clone()], vec![0u8, 0]]),
                        stake.token.outpoint,
                        entries[1].clone(),
                        0,
                    )
                    .actor_input(
                        JOB,
                        self.state.clone(),
                        EntryCall::new("admit").args(args![
                            if mode == "fake-origin" {
                                vec![1u8; 32]
                            } else {
                                self.author.transaction_id.as_bytes().to_vec()
                            },
                            self.author.index as i64,
                            stake.gate.covenant_id.as_bytes().to_vec(),
                            public(&node),
                            job_sig,
                            value,
                            vec![0u8; 8]
                        ]),
                        self.cell.outpoint,
                        entries[2].clone(),
                        0,
                    )
                    .actor_input(
                        STAKE,
                        receipt_state.clone(),
                        EntryCall::new("consume").args(args![
                            stake.author.transaction_id.as_bytes().to_vec(),
                            stake.author.index as i64,
                            public(&node),
                            NETWORK.to_vec(),
                            self.cell.covenant_id.as_bytes().to_vec(),
                            bytes(receipt_state, "answerHash"),
                            vec![0u8; 8],
                            bytes(receipt_state, "birthDaa"),
                            atoms,
                            3i64
                        ]),
                        receipt.outpoint,
                        entries[3].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new(
                            format!("{:02x}", stake.node + 150).repeat(32).parse()?,
                            0,
                        ),
                        entries[4].clone(),
                        vec![],
                        0,
                    )
                    .actor_output(
                        STAKE,
                        stake.state.clone(),
                        CovenantBinding::new(0, stake.gate.covenant_id),
                        if mode == "gate-carrier" { KAS - 1 } else { KAS },
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        stake.tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        if mode == "token-carrier" {
                            KAS - 1
                        } else {
                            KAS
                        },
                    )
                    .actor_output(
                        JOB,
                        next.clone(),
                        CovenantBinding::new(2, self.cell.covenant_id),
                        self.cell.utxo.amount - KAS - if mode == "job-carrier" { 1 } else { 0 },
                    )
                    .actor_output(
                        STAKE,
                        receipt_state.clone(),
                        CovenantBinding::new(3, receipt.covenant_id),
                        if mode == "receipt-carrier" {
                            KAS / 2 - 1
                        } else {
                            KAS / 2
                        },
                    )
                    .output(
                        p2pk(&public(&node)),
                        None,
                        if mode == "reward" { KAS - 1 } else { KAS },
                    )
                    .output(
                        p2pk(&public(&sponsor)),
                        None,
                        FUND - FEE
                            + if matches!(
                                mode,
                                "reward"
                                    | "gate-carrier"
                                    | "token-carrier"
                                    | "job-carrier"
                                    | "receipt-carrier"
                            ) {
                                1
                            } else {
                                0
                            },
                    )
                    .payload(payload.clone())
                    .lock_time(if mode == "immature" {
                        BIRTH + WAIT - 1
                    } else {
                        maturity
                    }),
            )?)
        };
        let unsigned = make(vec![0; 65], vec![0; 65])?;
        let mut tx = make(
            signature(&unsigned, &entries, 0, &node),
            signature(&unsigned, &entries, 2, &node),
        )?;
        tx.inputs[4].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 4, &sponsor))?
            .drain();
        Ok(Admission {
            tx,
            entries,
            state: next,
        })
    }
}

impl Core {
    fn admit(&mut self, lab: &Lab, stake: &StakeCell, value: i64) -> Result<u64> {
        let mut a = self.prepare_admission(lab, stake, value, "valid")?;
        let (fee, mass) =
            execute_at_daa(&mut a.tx, &a.entries, BIRTH + WAIT + 100).context("typed admission")?;
        assert_eq!(a.tx.outputs[4].value, KAS);
        assert_eq!(
            a.tx.outputs[4].script_public_key,
            p2pk(&public(&key(stake.node)))
        );
        self.state = a.state;
        self.cell = successor(&a.tx, 2, BIRTH + WAIT + 100)?;
        println!(
            "admission node={} weight={} mass={mass} fee_sompi={fee} witness_bytes={}",
            stake.node,
            match stake.state["lockedAtoms"] {
                ArtifactValue::Int(v) => v / ATOMS,
                _ => 0,
            },
            a.tx.inputs
                .iter()
                .map(|i| i.signature_script.len())
                .sum::<usize>()
        );
        Ok(mass)
    }
    fn prepare_finalize(
        &self,
        lab: &Lab,
        value: i64,
        status: i64,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>, State, State)> {
        let builder = lab.builder()?;
        let owner = key(7);
        let mut next = self.state.clone();
        let mut data = bytes(&next, "data");
        data[0] = 2;
        data[530] = status as u8;
        data[531..539].copy_from_slice(&integer_bytes(value)?);
        if mode == "rewrite-ledger" {
            data[130] ^= 1;
        }
        next.insert("data".into(), ArtifactValue::Bytes(data));
        let mut consumed = self.consumer_state.clone();
        consumed.insert(
            "boundJobId".into(),
            ArtifactValue::Bytes(self.cell.covenant_id.as_bytes().to_vec()),
        );
        set_int(
            &mut consumed,
            "finalValue",
            if mode == "consumer-value" {
                value + 1
            } else {
                value
            },
        );
        set_int(&mut consumed, "finalStatus", status);
        let entries = vec![
            self.cell.utxo.clone(),
            self.consumer.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        JOB,
                        self.state.clone(),
                        EntryCall::new("finalize").args(args![
                            self.author.transaction_id.as_bytes().to_vec(),
                            self.author.index as i64,
                            value,
                            status
                        ]),
                        self.cell.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .actor_input(
                        CONSUMER,
                        self.consumer_state.clone(),
                        EntryCall::new("use").args(args![
                            self.cell.covenant_id.as_bytes().to_vec(),
                            value,
                            status,
                            sig
                        ]),
                        self.consumer.outpoint,
                        entries[1].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("eb".repeat(32).parse()?, 0),
                        entries[2].clone(),
                        vec![],
                        0,
                    )
                    .actor_output(
                        JOB,
                        next.clone(),
                        CovenantBinding::new(0, self.cell.covenant_id),
                        self.cell.utxo.amount,
                    )
                    .actor_output(
                        CONSUMER,
                        consumed.clone(),
                        CovenantBinding::new(1, self.consumer.covenant_id),
                        KAS,
                    )
                    .output(p2pk(&public(&owner)), None, FUND - FEE),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let signing_owner = if mode == "wrong-owner" { key(8) } else { owner };
        let mut tx = make(signature(&unsigned, &entries, 1, &signing_owner))?;
        tx.inputs[2].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 2, &owner))?
            .drain();
        Ok((tx, entries, next, consumed))
    }
    fn finalize(&mut self, lab: &Lab, value: i64, status: i64) -> Result<u64> {
        let (mut tx, entries, next, consumed) =
            self.prepare_finalize(lab, value, status, "valid")?;
        let (fee, mass) = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 101)
            .context("atomic consumer finalization")?;
        self.state = next;
        self.consumer_state = consumed;
        self.cell = successor(&tx, 0, BIRTH + WAIT + 101)?;
        self.consumer = successor(&tx, 1, BIRTH + WAIT + 101)?;
        println!(
            "finalization mass={mass} fee_sompi={fee} witness_bytes={}",
            tx.inputs
                .iter()
                .map(|i| i.signature_script.len())
                .sum::<usize>()
        );
        Ok(mass)
    }
}

fn published(lab: &Lab, core: &Core, node: u8, weight: i64, value: i64) -> Result<StakeCell> {
    let mut stake = lab.register_full(node, false, 7, ATOMS * weight, 8, 0)?;
    stake.job = core.cell.covenant_id.as_bytes();
    let kind = match core.state["typeKind"] {
        ArtifactValue::Int(v) => v,
        _ => unreachable!(),
    };
    let scale = match core.state["decimalScale"] {
        ArtifactValue::Int(v) => v,
        _ => unreachable!(),
    };
    let body = payload(stake.job, node, kind, scale, value)?;
    lab.publish(&mut stake, body)?;
    Ok(stake)
}

#[test]
fn real_stake_three_nodes_preserve_ledger_pay_once_and_finalize_negative_decimal() -> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 2, 2)?;
    let a = published(&lab, &core, 11, 1, -125)?;
    let b = published(&lab, &core, 12, 2, -250)?;
    let c = published(&lab, &core, 13, 3, -250)?;
    core.admit(&lab, &a, -125)?;
    for mode in [
        "rewrite-old",
        "weight",
        "policy",
        "reward",
        "wrong-payload",
        "fake-origin",
        "immature",
        "gate-carrier",
        "token-carrier",
        "job-carrier",
        "receipt-carrier",
    ] {
        let mut invalid = core.prepare_admission(&lab, &b, -250, mode)?;
        assert!(
            execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100).is_err(),
            "accepted admission attack {mode}"
        );
    }
    let mut duplicate = core.prepare_admission(&lab, &a, -125, "valid")?;
    assert!(
        execute_at_daa(&mut duplicate.tx, &duplicate.entries, BIRTH + WAIT + 100).is_err(),
        "duplicate node+family accepted"
    );
    core.admit(&lab, &b, -250)?;
    core.admit(&lab, &c, -250)?;
    let data = bytes(&core.state, "data");
    assert_eq!(data[1], 3);
    assert_eq!(deserialize_i64(&data[2..10], false)?, 6);
    assert_eq!(deserialize_i64(&data[130..138], false)?, -125);
    assert_eq!(deserialize_i64(&data[250..258], false)?, -250);
    for (value, status, mode) in [
        (-125, 1, "valid"),
        (0, 2, "valid"),
        (-250, 1, "consumer-value"),
        (-250, 1, "wrong-owner"),
        (-250, 1, "rewrite-ledger"),
    ] {
        let (mut tx, entries, _, _) = core.prepare_finalize(&lab, value, status, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 101).is_err(),
            "accepted invalid finalization {value}/{status}/{mode}"
        );
    }
    core.finalize(&lab, -250, 1)?;
    assert_eq!(core.consumer_state["finalValue"], ArtifactValue::Int(-250));
    let mut late = core.prepare_admission(&lab, &b, -250, "valid")?;
    assert!(
        execute_at_daa(&mut late.tx, &late.entries, BIRTH + WAIT + 102).is_err(),
        "admission after close accepted"
    );
    Ok(())
}

#[test]
fn boolean_weighted_majority_and_false_are_valid_results() -> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 3, 0)?;
    for (node, weight, value) in [(21, 1, 1), (22, 2, 0), (23, 3, 0)] {
        let stake = published(&lab, &core, node, weight, value)?;
        core.admit(&lab, &stake, value)?;
    }
    core.finalize(&lab, 0, 1)?;
    assert_eq!(core.consumer_state["finalValue"], ArtifactValue::Int(0));
    assert_eq!(core.consumer_state["finalStatus"], ArtifactValue::Int(1));
    Ok(())
}

#[test]
fn numeric_median_interval_and_missing_quorum_cannot_be_forged_as_valid() -> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 1, 0)?;
    let a = published(&lab, &core, 31, 1, 90)?;
    core.admit(&lab, &a, 90)?;
    let (mut tx, entries, _, _) = core.prepare_finalize(&lab, 90, 1, "valid")?;
    assert!(
        execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).is_err(),
        "one node satisfied min3"
    );
    for (node, weight, value) in [(32, 2, 100), (33, 3, 110)] {
        let stake = published(&lab, &core, node, weight, value)?;
        core.admit(&lab, &stake, value)?;
    }
    for value in [100, 105, 110] {
        let (mut tx, entries, _, _) = core.prepare_finalize(&lab, value, 1, "valid")?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 101).is_err(),
            "median interval forged as {value}"
        );
    }
    core.finalize(&lab, 0, 2)?;
    assert_eq!(core.consumer_state["finalStatus"], ArtifactValue::Int(2));
    Ok(())
}

impl Core {
    fn prepare_refund(&self, lab: &Lab, mode: &str) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = lab.builder()?;
        let owner = key(7);
        let tokens = token_state(210_000_000_000, public(&owner), 0);
        let entries = vec![
            self.cell.utxo.clone(),
            self.pledge.utxo.clone(),
            self.pledge_token.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
        ];
        let make = |root_sig: Vec<u8>, pledge_sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        JOB,
                        self.state.clone(),
                        EntryCall::new("refund").args(args![
                            self.author.transaction_id.as_bytes().to_vec(),
                            self.author.index as i64,
                            root_sig,
                            self.pledge.covenant_id.as_bytes().to_vec()
                        ]),
                        self.cell.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .actor_input(
                        PLEDGE,
                        self.pledge_state.clone(),
                        EntryCall::new("refund").args(args![pledge_sig, 0i64, 1i64]),
                        self.pledge.outpoint,
                        entries[1].clone(),
                        0,
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        self.pledge_tokens.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], vec![0u8, 1]]),
                        self.pledge_token.outpoint,
                        entries[2].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("e9".repeat(32).parse()?, 0),
                        entries[3].clone(),
                        vec![],
                        0,
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(2, TOKEN.parse()?),
                        KAS,
                    )
                    .output(p2pk(&public(&owner)), None, KAS)
                    .output(p2pk(&public(&owner)), None, FUND - FEE)
                    .output(
                        p2pk(&public(&if mode == "wrong-recipient" {
                            key(8)
                        } else {
                            owner
                        })),
                        None,
                        self.cell.utxo.amount,
                    )
                    .lock_time(if mode == "early" {
                        REFUND as u64 - 1
                    } else {
                        REFUND as u64
                    }),
            )?)
        };
        let unsigned = make(vec![0; 65], vec![0; 65])?;
        let mut tx = make(
            signature(&unsigned, &entries, 0, &owner),
            signature(&unsigned, &entries, 1, &owner),
        )?;
        tx.inputs[3].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 3, &owner))?
            .drain();
        Ok((tx, entries))
    }
    fn reclaim_consumer(&self, lab: &Lab, mode: &str) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = lab.builder()?;
        let owner = key(7);
        let entries = vec![
            self.consumer.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        CONSUMER,
                        self.consumer_state.clone(),
                        EntryCall::new("reclaim").args(args![sig, 0i64]),
                        self.consumer.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("e8".repeat(32).parse()?, 0),
                        entries[1].clone(),
                        vec![],
                        0,
                    )
                    .output(
                        p2pk(&public(&owner)),
                        None,
                        if mode == "short" { KAS - 1 } else { KAS },
                    )
                    .output(
                        p2pk(&public(&owner)),
                        None,
                        FUND - FEE + if mode == "short" { 1 } else { 0 },
                    ),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let signing = if mode == "wrong-owner" { key(8) } else { owner };
        let mut tx = make(signature(&unsigned, &entries, 0, &signing))?;
        tx.inputs[1].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 1, &owner))?
            .drain();
        Ok((tx, entries))
    }
}

#[test]
fn terminal_refund_returns_actual_pledge_and_pool_and_consumer_carrier() -> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 1, 0)?;
    for mode in ["short", "wrong-owner"] {
        let (mut tx, entries) = core.reclaim_consumer(&lab, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).is_err(),
            "unused consumer reclaimed via {mode}"
        );
    }
    for (node, weight, value) in [(41, 1, 7), (42, 2, 7), (43, 3, 7)] {
        let stake = published(&lab, &core, node, weight, value)?;
        core.admit(&lab, &stake, value)?;
    }
    core.finalize(&lab, 7, 1)?;
    for mode in ["short", "wrong-owner"] {
        let (mut tx, entries) = core.reclaim_consumer(&lab, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 102).is_err(),
            "consumer reclaim attack {mode}"
        );
    }
    let (mut tx, entries) = core.reclaim_consumer(&lab, "valid")?;
    let (fee, mass) = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 102)?;
    println!("consumer reclaim mass={mass} fee_sompi={fee}");
    for mode in ["early", "wrong-recipient"] {
        let (mut tx, entries) = core.prepare_refund(&lab, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 103).is_err(),
            "refund attack {mode}"
        );
    }
    let (mut tx, entries) = core.prepare_refund(&lab, "valid")?;
    let (fee, mass) = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 103)
        .context("terminal job+pledge refund")?;
    assert_eq!(tx.outputs[3].value, 298 * KAS);
    assert!(
        !tx.outputs.iter().any(|o| o
            .covenant
            .is_some_and(|c| c.covenant_id == core.cell.covenant_id
                || c.covenant_id == core.pledge.covenant_id))
    );
    println!("job+pledge refund mass={mass} fee_sompi={fee}");
    Ok(())
}

impl Core {
    fn root_unactivated_refund(
        &self,
        lab: &Lab,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = lab.builder()?;
        let owner = key(7);
        let entries = vec![
            self.cell.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        JOB,
                        self.state.clone(),
                        EntryCall::new("refundUnactivated").args(args![
                            self.author.transaction_id.as_bytes().to_vec(),
                            self.author.index as i64,
                            sig,
                            0i64
                        ]),
                        self.cell.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("e7".repeat(32).parse()?, 0),
                        entries[1].clone(),
                        vec![],
                        0,
                    )
                    .output(p2pk(&public(&owner)), None, self.cell.utxo.amount)
                    .output(p2pk(&public(&owner)), None, FUND - FEE)
                    .lock_time(if mode == "early" {
                        REFUND as u64 - 1
                    } else {
                        REFUND as u64
                    }),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let signing = if mode == "wrong-owner" { key(8) } else { owner };
        let mut tx = make(signature(&unsigned, &entries, 0, &signing))?;
        tx.inputs[1].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 1, &owner))?
            .drain();
        Ok((tx, entries))
    }
    fn pledge_only_refund(&self, lab: &Lab) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = lab.builder()?;
        let owner = key(7);
        let tokens = token_state(210_000_000_000, public(&owner), 0);
        let entries = vec![
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
            self.pledge.utxo.clone(),
            self.pledge_token.utxo.clone(),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .input(
                        TransactionOutpoint::new("e6".repeat(32).parse()?, 0),
                        entries[0].clone(),
                        vec![],
                        0,
                    )
                    .actor_input(
                        PLEDGE,
                        self.pledge_state.clone(),
                        EntryCall::new("refund").args(args![sig, 0i64, 1i64]),
                        self.pledge.outpoint,
                        entries[1].clone(),
                        0,
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        self.pledge_tokens.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], vec![0u8, 1]]),
                        self.pledge_token.outpoint,
                        entries[2].clone(),
                        0,
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(2, TOKEN.parse()?),
                        KAS,
                    )
                    .output(p2pk(&public(&owner)), None, KAS)
                    .output(p2pk(&public(&owner)), None, FUND - FEE)
                    .lock_time(REFUND as u64),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut tx = make(signature(&unsigned, &entries, 1, &owner))?;
        tx.inputs[0].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 0, &owner))?
            .drain();
        Ok((tx, entries))
    }
}

#[test]
fn unactivated_and_unused_jobs_have_refund_paths_but_bound_pledge_cannot_escape() -> Result<()> {
    let lab = Lab::new()?;
    let unactivated = Core::new_unactivated(&lab, 1, 0, false)?;
    for mode in ["early", "wrong-owner"] {
        let (mut tx, entries) = unactivated.root_unactivated_refund(&lab, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).is_err(),
            "unactivated refund attack {mode}"
        );
    }
    let (mut tx, entries) = unactivated.root_unactivated_refund(&lab, "valid")?;
    let (fee, mass) = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)?;
    println!("unactivated root refund mass={mass} fee_sompi={fee}");
    let (mut tx, entries) = unactivated.pledge_only_refund(&lab)?;
    execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).context("unbound pledge refund")?;
    let core = Core::new(&lab, 1, 0)?;
    let (mut tx, entries) = core.reclaim_consumer(&lab, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)
        .context("owner cancellation of unused consumer")?;
    let (mut tx, entries) = core.pledge_only_refund(&lab)?;
    let err = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)
        .expect_err("bound pledge escaped without root");
    assert!(
        err.to_string().contains("input 1 script failed"),
        "expected pledge VM rejection: {err:#}"
    );
    let (mut tx, entries) = core.prepare_refund(&lab, "valid")?;
    let (fee, mass) = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)?;
    println!("unused activated job refund mass={mass} fee_sompi={fee}");
    Ok(())
}

#[test]
fn authentic_initialized_fake_genesis_and_late_stakes_fail_in_job_vm() -> Result<()> {
    let lab = Lab::new()?;
    let forged = Core::new_unactivated(&lab, 1, 0, true)?;
    let stake = published(&lab, &forged, 51, 1, 7)?;
    let mut invalid = forged.prepare_admission(&lab, &stake, 7, "valid")?;
    let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
        .expect_err("initialized fake genesis admitted");
    assert!(
        err.to_string().contains("input 2 script failed"),
        "must reject in job VM: {err:#}"
    );
    let core = Core::new(&lab, 1, 0)?;
    for (node, born_at) in [(52, BIRTH + 10), (53, BIRTH + 20)] {
        let mut stake = lab.register_at(node, false, 7, ATOMS, 8, 0, born_at)?;
        stake.job = core.cell.covenant_id.as_bytes();
        let body = payload(stake.job, node, 1, 0, 7)?;
        lab.publish(&mut stake, body)?;
        let mut invalid = core.prepare_admission(&lab, &stake, 7, "valid")?;
        let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
            .expect_err("stake born at/after anchor accepted");
        assert!(
            err.to_string().contains("input 2 script failed"),
            "job must reject already mature stake at/after anchor: {err:#}"
        );
    }
    Ok(())
}

#[test]
fn four_records_are_supported_fifth_is_vm_rejected_and_same_node_cannot_change_family() -> Result<()>
{
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 1, 0)?;
    for (node, weight) in [(61, 1), (62, 1), (63, 1), (64, 3)] {
        let stake = published(&lab, &core, node, weight, 7)?;
        core.admit(&lab, &stake, 7)?;
        if node == 61 {
            let mut other = lab.register_full(61, false, 8, ATOMS, 8, 0)?;
            other.job = core.cell.covenant_id.as_bytes();
            let body = payload(other.job, 61, 1, 0, 7)?;
            lab.publish(&mut other, body)?;
            assert_ne!(other.gate.covenant_id, stake.gate.covenant_id);
            let mut invalid = core.prepare_admission(&lab, &other, 7, "valid")?;
            let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
                .expect_err("same node with different stake family accepted");
            assert!(
                err.to_string().contains("input 2 script failed"),
                "node dedupe must fail in job VM: {err:#}"
            );
        }
    }
    assert_eq!(bytes(&core.state, "data")[1], 4);
    let fifth = published(&lab, &core, 65, 1, 7)?;
    let mut invalid = core.prepare_admission(&lab, &fifth, 7, "valid")?;
    let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
        .expect_err("fifth admission accepted");
    assert!(
        err.to_string().contains("input 2 script failed"),
        "capacity must fail in job VM, not Rust: {err:#}"
    );
    core.finalize(&lab, 7, 1)?;
    Ok(())
}

#[test]
fn boolean_tie_is_no_result_not_an_arbitrary_true_or_false() -> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 3, 0)?;
    for (node, weight, value) in [(71, 3, 0), (72, 1, 1), (73, 2, 1)] {
        let stake = published(&lab, &core, node, weight, value)?;
        core.admit(&lab, &stake, value)?;
    }
    for value in [0, 1] {
        let (mut tx, entries, _, _) = core.prepare_finalize(&lab, value, 1, "valid")?;
        let err = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 101)
            .expect_err("50/50 bool accepted as valid result");
        assert!(
            err.to_string().contains("input 0 script failed"),
            "tie must reject in job VM: {err:#}"
        );
    }
    core.finalize(&lab, 0, 2)?;
    Ok(())
}

#[test]
fn three_small_true_nodes_outvote_one_weight_two_false_node_even_when_it_arrives_first()
-> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 3, 0)?;
    // This immutable fixture policy requires min3 nodes and min5 weight.
    for (node, weight, value) in [(81, 2, 0), (82, 1, 1), (83, 1, 1), (84, 1, 1)] {
        let stake = published(&lab, &core, node, weight, value)?;
        core.admit(&lab, &stake, value)?;
    }
    let (mut tx, entries, _, _) = core.prepare_finalize(&lab, 0, 1, "valid")?;
    let err =
        execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 101).expect_err("minority false won");
    assert!(
        err.to_string().contains("input 0 script failed"),
        "minority must fail in job VM: {err:#}"
    );
    core.finalize(&lab, 1, 1)?;
    assert_eq!(core.consumer_state["finalValue"], ArtifactValue::Int(1));
    Ok(())
}
