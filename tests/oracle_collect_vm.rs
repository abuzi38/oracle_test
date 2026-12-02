//! Offline native-VM proof for collection-only OracleCollect and full records.
//! Uses genuine pinned stake/token programs and synthetic native UTXOs/context.
//! No RPC, broadcasting, real funds, DAG or live-chain acceptance claims.
#[path = "support/job_governance/mod.rs"]
mod fixture;
#[path = "support/oracle_collect_lab.rs"]
mod lab;

use anyhow::{Context, Result};
use argent_runtime::{ArtifactValue, CovenantOutput, EntryCall, TxContext, args, state};
use fixture::{KAS, execute_at_daa, key, p2pk, public, signature};
use kaspa_consensus_core::tx::{CovenantBinding, Transaction, TransactionOutpoint, UtxoEntry};
use kaspa_txscript::{deserialize_i64, script_builder::ScriptBuilder, serialize_i64};
use lab::{
    ATOMS, BIRTH, FEE, FUND, Lab, STAKE, StakeCell, State, TOKEN, TOKEN_ACTOR, WAIT, node_key,
    successor, tagged_point, token_state,
};

const JOB: &str = "oracle_collect::Job";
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
fn payload(job: [u8; 32], node: u16, kind: i64, scale: i64, value: i64) -> Result<Vec<u8>> {
    let mut payload = b"ORAKEL-JOB-ANSWER\0v2\0".to_vec();
    payload.extend(NETWORK);
    payload.extend(job);
    payload.extend(public(&lab::node_key(node)));
    payload.extend([0u8; 8]);
    payload.extend(b"TYPED1");
    payload.push(kind as u8);
    payload.push(scale as u8);
    payload.extend(integer_bytes(value)?);
    Ok(payload)
}

struct Core {
    state: State,
    cell: CovenantOutput,
    pledge_state: State,
    pledge: CovenantOutput,
    pledge_tokens: State,
    pledge_token: CovenantOutput,
    author: TransactionOutpoint,
    tree: NodeTree,
    records: Vec<Vec<u8>>,
}
fn job_state(kind: i64, scale: i64) -> State {
    state! {data:initial_data(),network:NETWORK.to_vec(),manifestHash:manifest_hash(),queryAt:1_800_000_000_000i64,
    sourceCount:1i64,typeKind:kind,decimalScale:scale,minValue:if kind==3{0i64}else{-1_000_000_000_000i64},
    maxValue:if kind==3{1i64}else{1_000_000_000_000i64},creator:public(&key(7)),refundAfter:REFUND}
}
fn pledge_state() -> Result<State> {
    Ok(
        state! {owner:public(&key(7)),refundAfter:REFUND,tokenId:hex::decode(TOKEN)?,
        tokenTemplateHash:hex::decode(lab::TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,
        tokenExtension:vec![0u8;32],tokenDecimals:8i64,boundJobId:vec![0u8;32]},
    )
}
struct Admission {
    tx: Transaction,
    entries: Vec<UtxoEntry>,
    state: State,
    record: Vec<u8>,
    tree: NodeTree,
}

impl Core {
    fn create(lab: &Lab, kind: i64, scale: i64, initial_data: Option<Vec<u8>>) -> Result<Self> {
        let builder = lab.builder()?;
        let owner = key(7);
        let author = TransactionOutpoint::new("ee".repeat(32).parse()?, 0);
        let mut state = job_state(kind, scale);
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
            tree: NodeTree::new(),
            records: Vec::new(),
        })
    }
    fn new(lab: &Lab, kind: i64, scale: i64) -> Result<Self> {
        let mut core = Self::create(lab, kind, scale, None)?;
        core.activate(lab)?;
        Ok(core)
    }
    fn activate(&mut self, lab: &Lab) -> Result<()> {
        let builder = lab.builder()?;
        let owner = key(7);
        let mut next = self.state.clone();
        let mut data = bytes(&next, "data");
        data[0] = 1;
        data[9..41].copy_from_slice(&self.tree.root());
        data[41..49].copy_from_slice(&integer_bytes(BIRTH as i64 + 10)?);
        data[49..81].copy_from_slice(&self.pledge.covenant_id.as_bytes());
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
    fn prepare_admission(
        &self,
        lab: &Lab,
        stake: &StakeCell,
        value: i64,
        mode: &str,
    ) -> Result<Admission> {
        let builder = lab.builder()?;
        let node = node_key(stake.node);
        let sponsor = key(2);
        let (receipt_state, receipt) = stake.receipt.as_ref().expect("published receipt");
        let atoms = match stake.state["lockedAtoms"] {
            ArtifactValue::Int(v) => v,
            _ => unreachable!(),
        };
        let count = read_count(&self.state)?;
        let weight = atoms / ATOMS;
        let mut record = integer_bytes(count)?;
        record.extend(public(&node));
        record.extend(stake.gate.covenant_id.as_bytes());
        record.extend(integer_bytes(atoms)?);
        record.extend(integer_bytes(if mode == "weight" {
            weight + 1
        } else {
            weight
        })?);
        record.extend(integer_bytes(value)?);
        record.extend(bytes(receipt_state, "answerHash"));
        record.extend(bytes(&stake.state, "birthDaa"));
        assert_eq!(record.len(), 136);
        let leaf = record_leaf(&self.context()?, &record);
        let node_bytes: [u8; 32] = public(&node).try_into().unwrap();
        let mut proof = self.tree.proof(node_bytes);
        if mode == "proof" {
            proof[0] ^= 1;
        }
        let mut tree = self.tree.clone();
        tree.insert(node_bytes, leaf);
        let mut next = self.state.clone();
        let mut data = bytes(&next, "data");
        data[1..9].copy_from_slice(&integer_bytes(count + 1)?);
        data[9..41].copy_from_slice(&tree.root());
        if mode == "rewrite-old" {
            data[9] ^= 1;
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
                            if mode == "stake-origin" {
                                vec![1u8; 32]
                            } else {
                                stake.author.transaction_id.as_bytes().to_vec()
                            },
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
                            vec![0u8; 8],
                            proof.clone(),
                            {
                                let mut published = record.clone();
                                if mode == "fake-record" {
                                    published[135] ^= 1;
                                }
                                published
                            }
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
                        tagged_point(stake.node, 150, 0),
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
            signature(
                &unsigned,
                &entries,
                2,
                if mode == "wrong-node-signature" {
                    &sponsor
                } else {
                    &node
                },
            ),
        )?;
        tx.inputs[4].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 4, &sponsor))?
            .drain();
        Ok(Admission {
            tx,
            entries,
            state: next,
            record,
            tree,
        })
    }
    fn admit(&mut self, lab: &Lab, stake: &StakeCell, value: i64) -> Result<u64> {
        let mut a = self.prepare_admission(lab, stake, value, "valid")?;
        let (fee, mass) =
            execute_at_daa(&mut a.tx, &a.entries, BIRTH + WAIT + 100).context("typed admission")?;
        assert_eq!(a.tx.outputs[4].value, KAS);
        assert_eq!(
            a.tx.outputs[4].script_public_key,
            p2pk(&public(&node_key(stake.node)))
        );
        self.tree = a.tree;
        self.records.push(a.record);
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
                        EntryCall::new("refund").args(args![
                            pledge_sig,
                            0i64,
                            if mode == "alias" { 3i64 } else { 1i64 }
                        ]),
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
                    .output(
                        p2pk(&public(&owner)),
                        None,
                        if mode == "alias" { 0 } else { KAS },
                    )
                    .output(
                        p2pk(&public(&owner)),
                        None,
                        FUND - FEE + if mode == "alias" { KAS } else { 0 },
                    )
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
            signature(
                &unsigned,
                &entries,
                0,
                &if mode == "wrong-owner" { key(8) } else { owner },
            ),
            signature(&unsigned, &entries, 1, &owner),
        )?;
        tx.inputs[3].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 3, &owner))?
            .drain();
        Ok((tx, entries))
    }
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
fn published(lab: &Lab, core: &Core, node: u16, weight: i64, value: i64) -> Result<StakeCell> {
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

use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
fn hash(data: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(data).into()
}
fn branch(left: [u8; 32], right: [u8; 32]) -> [u8; 32] {
    let mut b = vec![2];
    b.extend(left);
    b.extend(right);
    hash(b)
}
fn record_leaf(context: &[u8; 32], record: &[u8]) -> [u8; 32] {
    let mut b = vec![1];
    b.extend(context);
    b.extend(record);
    hash(b)
}
#[derive(Clone)]
struct NodeTree {
    nodes: HashMap<(usize, [u8; 32]), [u8; 32]>,
    empty: Vec<[u8; 32]>,
}
impl NodeTree {
    fn new() -> Self {
        let mut empty = vec![hash([0])];
        for i in 0..256 {
            empty.push(branch(empty[i], empty[i]));
        }
        Self {
            nodes: HashMap::new(),
            empty,
        }
    }
    fn root(&self) -> [u8; 32] {
        *self
            .nodes
            .get(&(256, [0u8; 32]))
            .unwrap_or(&self.empty[256])
    }
    fn proof(&self, key: [u8; 32]) -> Vec<u8> {
        let mut pos = key;
        let mut proof = Vec::with_capacity(8192);
        for level in 0..256 {
            let byte = 31 - level / 8;
            let mask = 1u8 << (level % 8);
            let mut sibling = pos;
            sibling[byte] ^= mask;
            proof.extend(
                self.nodes
                    .get(&(level, sibling))
                    .unwrap_or(&self.empty[level]),
            );
            pos[byte] &= !mask;
        }
        proof
    }
    fn insert(&mut self, key: [u8; 32], leaf: [u8; 32]) {
        let proof = self.proof(key);
        let mut pos = key;
        let mut current = leaf;
        self.nodes.insert((0, pos), current);
        for level in 0..256 {
            let sibling = proof[level * 32..(level + 1) * 32].try_into().unwrap();
            let byte = 31 - level / 8;
            let mask = 1u8 << (level % 8);
            current = if pos[byte] & mask == 0 {
                branch(current, sibling)
            } else {
                branch(sibling, current)
            };
            pos[byte] &= !mask;
            self.nodes.insert((level + 1, pos), current);
        }
    }
}
fn verify_record(root: [u8; 32], key: [u8; 32], leaf: [u8; 32], proof: &[u8]) -> bool {
    if proof.len() != 8192 {
        return false;
    }
    let mut current = leaf;
    for level in 0..256 {
        let sibling = proof[level * 32..(level + 1) * 32].try_into().unwrap();
        current = if (key[31 - level / 8] >> (level % 8)) & 1 == 0 {
            branch(current, sibling)
        } else {
            branch(sibling, current)
        };
    }
    current == root
}
fn read_count(st: &State) -> Result<i64> {
    Ok(deserialize_i64(&bytes(st, "data")[1..9], false)?)
}
impl Core {
    fn context(&self) -> Result<[u8; 32]> {
        let mut b = b"ORAKEL-COLLECT-CONTEXT".to_vec();
        b.extend(NETWORK);
        b.extend(self.cell.covenant_id.as_bytes());
        b.extend(manifest_hash());
        for field in ["typeKind", "decimalScale"] {
            b.push(match self.state[field] {
                ArtifactValue::Int(v) => v as u8,
                _ => unreachable!(),
            });
        }
        b.extend([0u8; 8]);
        Ok(hash(b))
    }
    fn check_archive(&self, records: &[Vec<u8>]) -> Result<NodeTree> {
        anyhow::ensure!(
            records.len() == read_count(&self.state)? as usize,
            "missing record/count"
        );
        let context = self.context()?;
        let mut tree = NodeTree::new();
        let mut seen = HashSet::new();
        for (index, record) in records.iter().enumerate() {
            anyhow::ensure!(record.len() == 136, "record width");
            anyhow::ensure!(
                deserialize_i64(&record[0..8], false)? == index as i64,
                "sequence gap"
            );
            let node: [u8; 32] = record[8..40].try_into().unwrap();
            anyhow::ensure!(seen.insert(node), "duplicate record");
            tree.insert(node, record_leaf(&context, record));
        }
        anyhow::ensure!(
            tree.root() == bytes(&self.state, "data")[9..41],
            "record root mismatch"
        );
        Ok(tree)
    }
}

#[test]
fn more_than_four_real_nodes_records_restore_and_all_inclusion_proofs_verify() -> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 2, 2)?;
    for node in 1u16..=10 {
        let weight = 1 + (node as i64 % 3);
        let value = if node % 2 == 0 { -250 } else { 125 };
        let stake = published(&lab, &core, node, weight, value)?;
        core.admit(&lab, &stake, value)?;
    }
    assert_eq!(read_count(&core.state)?, 10);
    core.export_fixture()?;
    let restored = core.check_archive(&core.records)?;
    for record in &core.records {
        let node = record[8..40].try_into().unwrap();
        let leaf = record_leaf(&core.context()?, record);
        assert!(verify_record(
            restored.root(),
            node,
            leaf,
            &restored.proof(node)
        ));
    }
    let mut tampered = core.records.clone();
    tampered[4][88] ^= 1;
    assert!(core.check_archive(&tampered).is_err());
    let mut missing = core.records.clone();
    missing.remove(4);
    assert!(core.check_archive(&missing).is_err());
    let mut changed_weight = core.records.clone();
    changed_weight[1][80] ^= 1;
    assert!(core.check_archive(&changed_weight).is_err());
    let mut reordered = core.records.clone();
    reordered.swap(2, 3);
    assert!(core.check_archive(&reordered).is_err());
    Ok(())
}

#[test]
fn collector_checks_proofs_age_receipt_signature_carriers_and_preserves_every_old_record()
-> Result<()> {
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 1, 0)?;
    let a = published(&lab, &core, 11, 1, 7)?;
    core.admit(&lab, &a, 7)?;
    let b = published(&lab, &core, 12, 2, -9)?;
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
        "proof",
        "wrong-node-signature",
        "fake-record",
        "stake-origin",
    ] {
        let mut invalid = core.prepare_admission(&lab, &b, -9, mode)?;
        assert!(
            execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100).is_err(),
            "accepted attack {mode}"
        );
    }
    let mut duplicate = core.prepare_admission(&lab, &a, 7, "valid")?;
    let err = execute_at_daa(&mut duplicate.tx, &duplicate.entries, BIRTH + WAIT + 100)
        .expect_err("duplicate accepted");
    assert!(err.to_string().contains("input 2 script failed"), "{err:#}");
    // A second genuinely registered family cannot bypass node-key uniqueness.
    let mut second_family = lab.register_full(11, false, 8, ATOMS, 8, 0)?;
    second_family.job = core.cell.covenant_id.as_bytes();
    let body = payload(second_family.job, 11, 1, 0, 7)?;
    lab.publish(&mut second_family, body)?;
    assert_ne!(a.gate.covenant_id, second_family.gate.covenant_id);
    let mut invalid = core.prepare_admission(&lab, &second_family, 7, "valid")?;
    let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
        .expect_err("node used a second family");
    assert!(err.to_string().contains("input 2 script failed"), "{err:#}");
    // Native creation can make an apparent stake with a forged original Birth,
    // but its actual attest program must reject the noncanonical genesis.
    let mut fake = lab.register_full(15, false, 7, ATOMS, 8, BIRTH - 1)?;
    fake.job = core.cell.covenant_id.as_bytes();
    let body = payload(fake.job, 15, 1, 0, 7)?;
    let err = lab
        .publish(&mut fake, body)
        .expect_err("forged-birth stake published an authentic receipt");
    assert!(err.to_string().contains("input 0 script failed"), "{err:#}");
    core.admit(&lab, &b, -9)?;
    core.check_archive(&core.records)?;
    for (node, born_at) in [(13, BIRTH + 10), (14, BIRTH + 20)] {
        let mut stake = lab.register_at(node, false, 7, ATOMS, 8, 0, born_at)?;
        stake.job = core.cell.covenant_id.as_bytes();
        let body = payload(stake.job, node, 1, 0, 7)?;
        lab.publish(&mut stake, body)?;
        let mut invalid = core.prepare_admission(&lab, &stake, 7, "valid")?;
        let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
            .expect_err("late stake accepted");
        assert!(err.to_string().contains("input 2 script failed"), "{err:#}");
    }
    Ok(())
}

#[test]
fn integer_boolean_and_negative_decimal_are_recorded_without_aggregation() -> Result<()> {
    let lab = Lab::new()?;
    for (kind, scale, values) in [
        (1, 0, [7, -9, 0]),
        (2, 2, [-125, -250, 0]),
        (3, 0, [0, 1, 0]),
    ] {
        let mut core = Core::new(&lab, kind, scale)?;
        for (index, value) in values.into_iter().enumerate() {
            let stake = published(&lab, &core, 20 + index as u16, index as i64 + 1, value)?;
            core.admit(&lab, &stake, value)?;
        }
        core.check_archive(&core.records)?;
        for (index, record) in core.records.iter().enumerate() {
            assert_eq!(deserialize_i64(&record[88..96], false)?, values[index]);
            assert_eq!(deserialize_i64(&record[80..88], false)?, index as i64 + 1);
        }
    }
    Ok(())
}

fn initial_data() -> Vec<u8> {
    let mut data = vec![0u8; 81];
    data[9..41].copy_from_slice(&NodeTree::new().root());
    data
}

impl Core {
    fn export_fixture(&self) -> Result<()> {
        if let Some(path) = std::env::var_os("ORACLE_COLLECT_EXPORT_FIXTURE") {
            let field = |name: &str| match self.state[name] {
                ArtifactValue::Int(v) => v,
                _ => unreachable!(),
            };
            let data = bytes(&self.state, "data");
            let document = serde_json::json!({"network_hex":hex::encode(NETWORK),"job_id_hex":hex::encode(self.cell.covenant_id.as_bytes()),
    "manifest_hash_hex":hex::encode(manifest_hash()),"context_hex":hex::encode(self.context()?),"type_kind":field("typeKind"),"decimal_scale":field("decimalScale"),
    "min_value":field("minValue"),"max_value":field("maxValue"),"round":0,"job_anchor_daa":deserialize_i64(&data[41..49],false)?,
    "count":read_count(&self.state)?,"root_hex":hex::encode(&data[9..41]),"records_hex":self.records.iter().map(hex::encode).collect::<Vec<_>>()});
            std::fs::write(path, serde_json::to_vec_pretty(&document)?)?;
        }
        Ok(())
    }
}

#[test]
fn real_collector_refunds_preserve_pledge_and_pool_and_reject_fake_genesis() -> Result<()> {
    let lab = Lab::new()?;
    let unactivated = Core::create(&lab, 1, 0, None)?;
    for mode in ["early", "wrong-owner"] {
        let (mut tx, entries) = unactivated.root_unactivated_refund(&lab, mode)?;
        assert!(execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).is_err());
    }
    let (mut tx, entries) = unactivated.root_unactivated_refund(&lab, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)?;
    let (mut tx, entries) = unactivated.pledge_only_refund(&lab)?;
    execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)?;
    let mut core = Core::new(&lab, 1, 0)?;
    let stake = published(&lab, &core, 35, 3, 7)?;
    core.admit(&lab, &stake, 7)?;
    let (mut tx, entries) = core.pledge_only_refund(&lab)?;
    let err =
        execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).expect_err("bound pledge escaped");
    assert!(err.to_string().contains("input 1 script failed"), "{err:#}");
    for mode in ["early", "wrong-owner", "wrong-recipient"] {
        let (mut tx, entries) = core.prepare_refund(&lab, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100).is_err(),
            "refund attack {mode}"
        );
    }
    let (mut tx, entries) = core.prepare_refund(&lab, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)?;
    assert_eq!(tx.outputs[3].value, 300 * KAS);
    let mut forged_data = initial_data();
    forged_data[0] = 1;
    forged_data[41..49].copy_from_slice(&integer_bytes(BIRTH as i64 + 10)?);
    let forged = Core::create(&lab, 1, 0, Some(forged_data))?;
    let stake = published(&lab, &forged, 36, 1, 7)?;
    let mut invalid = forged.prepare_admission(&lab, &stake, 7, "valid")?;
    let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
        .expect_err("initialized fake genesis accepted");
    assert!(
        err.to_string().contains("input 2 script failed"),
        "must reject in collector VM: {err:#}"
    );
    Ok(())
}

#[test]
fn three_hundred_real_admissions_cross_255_and_exhaust_only_the_reward_pool() -> Result<()> {
    let start = std::time::Instant::now();
    let lab = Lab::new()?;
    let mut core = Core::new(&lab, 2, 2)?;
    let mut masses = Vec::new();
    for node in 1u16..=300 {
        let value = if node % 2 == 0 { -250 } else { 125 };
        let stake = published(&lab, &core, 1000 + node, 1 + node as i64 % 3, value)?;
        masses.push(core.admit(&lab, &stake, value)?);
        assert_eq!(read_count(&core.state)?, node as i64);
        if [5, 10, 255, 256, 300].contains(&node) {
            core.check_archive(&core.records)?;
            println!(
                "checkpoint count={node} elapsed_ms={}",
                start.elapsed().as_millis()
            );
        }
    }
    assert_eq!(core.cell.utxo.amount, KAS);
    assert_eq!(core.records.len(), 300);
    let next = published(&lab, &core, 1301, 1, 7)?;
    let mut invalid = core.prepare_admission(&lab, &next, 7, "valid")?;
    let err = execute_at_daa(&mut invalid.tx, &invalid.entries, BIRTH + WAIT + 100)
        .expect_err("301st unpaid admission accepted");
    assert!(
        err.to_string().contains("input 2 script failed"),
        "must reject in collector VM: {err:#}"
    );
    let (mut tx, entries) = core.prepare_refund(&lab, "alias")?;
    let err = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)
        .expect_err("pool/gate carrier alias accepted");
    assert!(
        err.to_string().contains("input 0 script failed"),
        "must reject collector refund alias in VM: {err:#}"
    );
    let (mut tx, entries) = core.prepare_refund(&lab, "valid")?;
    let (fee, mass) = execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 100)?;
    assert_eq!(tx.outputs[1].value, KAS);
    assert_eq!(tx.outputs[3].value, KAS);
    println!(
        "300 admissions complete elapsed_ms={} min_mass={} max_mass={} terminal_refund_mass={mass} fee_sompi={fee}",
        start.elapsed().as_millis(),
        masses.iter().min().unwrap(),
        masses.iter().max().unwrap()
    );
    Ok(())
}
