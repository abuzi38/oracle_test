//! Offline synthetic transactions using generated Argent/SIL and the pinned VM.
//! Full original transaction validators run on supplied fixture UTXOs/context;
//! this is not a live-chain, DAG, mempool, or real-funds acceptance test.
#[path = "support/job_governance/mod.rs"]
mod fixture;
#[path = "support/governance_merkle.rs"]
mod merkle;

use anyhow::{Context, Result};
use argent_artifact::Artifact;
use argent_runtime::{
    ArtifactBundle, ArtifactValue, CovenantOutput, EntryCall, TxBuilder, TxContext, args, state,
};
use fixture::{KAS, execute_at_daa, key, p2pk, public, signature};
use kaspa_consensus_core::tx::{CovenantBinding, Transaction, TransactionOutpoint, UtxoEntry};
use kaspa_txscript::script_builder::ScriptBuilder;
use std::collections::BTreeMap;
type State = BTreeMap<String, ArtifactValue>;
const BIRTH: u64 = 500_000_000;
const WAIT: u64 = 864_000;
const FEE: u64 = 1_000_000;
const FUND: u64 = 20 * KAS;
const ATOMS: i64 = 700_000_000_000;
const TOKEN: &str = oracle_node::chain::contracts::TOKEN_ID;
const TEMPLATE: &str = oracle_node::chain::contracts::TEMPLATE;
const STAKE: &str = "attested_stake::Stake";
const TOKEN_ACTOR: &str = "kcc20_public_mint::KCC20";
fn artifact(path: &str) -> Result<Artifact> {
    Ok(serde_json::from_slice(&std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path),
    )?)?)
}
fn token_state(amount: i64, owner: Vec<u8>, scheme: u8) -> State {
    state! {amount: amount, owner: owner, owner_scheme: scheme, borrow_scheme: 0u8, borrow_guard: vec![0;32], extension_commitment: vec![0;32]}
}
fn int(state: &State, field: &str) -> i64 {
    match state[field] {
        ArtifactValue::Int(n) => n,
        _ => panic!("integer"),
    }
}
fn successor(tx: &Transaction, index: u32, daa: u64) -> Result<CovenantOutput> {
    let mut output = CovenantOutput::from_tx(tx, index)?;
    output.utxo.block_daa_score = daa;
    Ok(output)
}
struct Lab {
    payment: Artifact,
    stake: Artifact,
    token: Artifact,
}
impl Lab {
    fn new() -> Result<Self> {
        Ok(Self {
            payment: artifact("contracts/attested/payment-build/artifact.json")?,
            stake: artifact("contracts/attested/stake-build/artifact.json")?,
            token: artifact("contracts/vendor/kcc20/upstream-token-artifact.json")?,
        })
    }
    fn builder(&self) -> Result<TxBuilder<'_>> {
        let bundle = ArtifactBundle::new(&self.payment)?
            .with_artifact(&self.stake)?
            .with_artifact(&self.token)?;
        Ok(TxBuilder::from_bundle(&bundle)?)
    }
    fn register(&self, node: u8, born_mature: bool) -> Result<StakeCell> {
        self.register_settings(node, born_mature, 7, ATOMS, 8)
    }
    fn register_settings(
        &self,
        node: u8,
        born_mature: bool,
        author_index: u32,
        atoms: i64,
        decimals: i64,
    ) -> Result<StakeCell> {
        self.register_full(node, born_mature, author_index, atoms, decimals, 0)
    }
    fn register_full(
        &self,
        node: u8,
        born_mature: bool,
        author_index: u32,
        atoms: i64,
        decimals: i64,
        original_birth: u64,
    ) -> Result<StakeCell> {
        let builder = self.builder()?;
        let owner = key(node);
        let author =
            TransactionOutpoint::new(format!("{node:02x}").repeat(32).parse()?, author_index);
        let st = state! {receipt:born_mature,birthDaa:original_birth.to_le_bytes().to_vec(),jobId:vec![0;32],answerHash:vec![0;32],round:vec![0;8],network:vec![9;32],nodeKey:public(&owner),tokenId:hex::decode(TOKEN)?,tokenTemplateHash:hex::decode(TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,tokenExtension:vec![0;32],tokenDecimals:decimals,lockedAtoms:atoms};
        let gate = builder.genesis_output(STAKE, st.clone(), KAS)?;
        let hash = gate.script_public_key.script()[2..34].to_vec();
        let tokens = token_state(atoms, hash, 3);
        let initial = token_state(atoms, public(&owner), 0);
        let entries = vec![
            UtxoEntry::new(FUND, p2pk(&public(&owner)), BIRTH - 1, false, None),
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
            let mut witness = vec![0];
            witness.extend(sig);
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .input(author, entries[0].clone(), vec![], 0)
                    .actor_input(
                        TOKEN_ACTOR,
                        initial.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], witness]),
                        TransactionOutpoint::new("aa".repeat(32).parse()?, 0),
                        entries[1].clone(),
                        0,
                    )
                    .actor_genesis_output(0, "launch::stake", STAKE, st.clone(), KAS)
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        KAS,
                    )
                    .output(p2pk(&public(&owner)), None, FUND - KAS - FEE),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut tx = make(signature(&unsigned, &entries, 1, &owner))?;
        tx.inputs[0].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 0, &owner))?
            .drain();
        execute_at_daa(&mut tx, &entries, BIRTH)?;
        Ok(StakeCell {
            state: st,
            gate: successor(&tx, 0, BIRTH)?,
            token: successor(&tx, 1, BIRTH)?,
            tokens,
            author,
            node,
            job: [7; 32],
            receipt: None,
        })
    }

    fn attest(
        &self,
        cell: &StakeCell,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>, State, State, State)> {
        let builder = self.builder()?;
        let node = key(cell.node);
        let sponsor = key(2);
        let mut next = cell.state.clone();
        let birth = match &next["birthDaa"] {
            ArtifactValue::Bytes(v) if v == &[0; 8] => BIRTH,
            ArtifactValue::Bytes(v) => u64::from_le_bytes(v.clone().try_into().unwrap()),
            _ => panic!("birth"),
        };
        next.insert(
            "birthDaa".into(),
            ArtifactValue::Bytes(birth.to_le_bytes().to_vec()),
        );
        if mode == "reset-birth" {
            next.insert(
                "birthDaa".into(),
                ArtifactValue::Bytes((birth + 1).to_le_bytes().to_vec()),
            );
        }
        if mode == "gate-amount" {
            next.insert("lockedAtoms".into(), ArtifactValue::Int(ATOMS + 1));
        }
        if mode == "gate-owner" {
            next.insert("nodeKey".into(), ArtifactValue::Bytes(public(&sponsor)));
        }
        let spk = builder
            .genesis_output(STAKE, next.clone(), KAS)?
            .script_public_key;
        let mut tokens = token_state(ATOMS, spk.script()[2..34].to_vec(), 3);
        if mode == "token-amount" {
            tokens.insert("amount".into(), ArtifactValue::Int(ATOMS - 1));
        }
        if mode == "token-owner" {
            tokens.insert("owner".into(), ArtifactValue::Bytes(public(&sponsor)));
        }
        let mut payload = b"ORAKEL-JOB-ANSWER\0v2\0".to_vec();
        payload.extend([9; 32]);
        payload.extend(cell.job);
        payload.extend(public(&node));
        payload.extend(0u64.to_le_bytes());
        payload.extend(b"{\"value\":\"52.5235\"}");
        use sha2::{Digest, Sha256};
        let mut proof = next.clone();
        proof.insert("receipt".into(), ArtifactValue::Bool(true));
        proof.insert("jobId".into(), ArtifactValue::Bytes(cell.job.to_vec()));
        proof.insert(
            "answerHash".into(),
            ArtifactValue::Bytes(Sha256::digest(&payload).to_vec()),
        );
        if mode == "receipt-hash" {
            proof.insert("answerHash".into(), ArtifactValue::Bytes(vec![8; 32]));
        }
        if mode == "receipt-birth" {
            proof.insert(
                "birthDaa".into(),
                ArtifactValue::Bytes((birth - 1).to_le_bytes().to_vec()),
            );
        }
        if mode == "receipt-owner" {
            proof.insert("nodeKey".into(), ArtifactValue::Bytes(public(&sponsor)));
        }
        if mode == "receipt-role" {
            proof.insert("receipt".into(), ArtifactValue::Bool(false));
        }
        if mode == "payload-job" {
            payload[55] ^= 1;
        }
        let mut entries = vec![
            cell.gate.utxo.clone(),
            cell.token.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH - 1, false, None),
        ];
        if mode == "token-daa" {
            entries[1].block_daa_score += 1;
        }
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            let mut author = cell.author.transaction_id.as_bytes().to_vec();
            if mode == "origin" {
                author[0] ^= 1;
            }
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        STAKE,
                        cell.state.clone(),
                        EntryCall::new("attest").args(args![
                            sig,
                            author,
                            cell.author.index as i64,
                            cell.job.to_vec(),
                            vec![0u8; 8]
                        ]),
                        cell.gate.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        cell.tokens.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], vec![0u8, 0]]),
                        if mode == "foreign-token" {
                            TransactionOutpoint::new("bf".repeat(32).parse()?, 1)
                        } else {
                            cell.token.outpoint
                        },
                        entries[1].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("cc".repeat(32).parse()?, 0),
                        entries[2].clone(),
                        vec![],
                        0,
                    )
                    .actor_output(
                        STAKE,
                        next.clone(),
                        CovenantBinding::new(0, cell.gate.covenant_id),
                        if mode == "gate-native" { KAS - 1 } else { KAS },
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        if mode == "token-native" { KAS - 1 } else { KAS },
                    )
                    .actor_output(
                        STAKE,
                        proof.clone(),
                        CovenantBinding::new(0, cell.gate.covenant_id),
                        if mode == "receipt-native" {
                            50000000 - 1
                        } else {
                            50000000
                        },
                    )
                    .output(p2pk(&public(&sponsor)), None, FUND - 50000000 - FEE)
                    .payload(payload.clone()),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut sig = signature(
            &unsigned,
            &entries,
            0,
            if mode == "signature" { &sponsor } else { &node },
        );
        if mode == "sighash" {
            sig[64] = 2;
        }
        let mut tx = make(sig)?;
        tx.inputs[2].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 2, &sponsor))?
            .drain();
        Ok((tx, entries, next, tokens, proof))
    }
    fn consume(
        &self,
        cell: &StakeCell,
        receipt: &CovenantOutput,
        proof: &State,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = self.builder()?;
        let sponsor = key(2);
        let node = key(cell.node);
        let entries = vec![
            receipt.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH, false, None),
        ];
        let bytes = |field: &str| -> Vec<u8> {
            match &proof[field] {
                ArtifactValue::Bytes(v) => v.clone(),
                _ => panic!("bytes"),
            }
        };
        let mut birth = bytes("birthDaa");
        if mode == "birth" {
            birth[0] ^= 1;
        }
        let mut hash = bytes("answerHash");
        if mode == "hash" {
            hash[0] ^= 1;
        }
        let mut author = cell.author.transaction_id.as_bytes().to_vec();
        if mode == "origin" {
            author[0] ^= 1;
        }
        let tx = builder.build_unsigned(
            &TxContext::new()
                .actor_input(
                    STAKE,
                    proof.clone(),
                    EntryCall::new("consume").args(args![
                        author,
                        cell.author.index as i64,
                        public(if mode == "node" { &sponsor } else { &node }),
                        vec![if mode == "network" { 8u8 } else { 9 }; 32],
                        vec![if mode == "job" { 8u8 } else { 7 }; 32],
                        hash,
                        vec![if mode == "round" { 1u8 } else { 0 }; 8],
                        birth,
                        if mode == "amount" { ATOMS + 1 } else { ATOMS },
                        0i64
                    ]),
                    receipt.outpoint,
                    entries[0].clone(),
                    0,
                )
                .input(
                    TransactionOutpoint::new("de".repeat(32).parse()?, 0),
                    entries[1].clone(),
                    vec![],
                    0,
                )
                .actor_output(
                    STAKE,
                    {
                        let mut continued = proof.clone();
                        if mode == "refund-owner" {
                            continued
                                .insert("nodeKey".into(), ArtifactValue::Bytes(public(&sponsor)));
                        }
                        continued
                    },
                    CovenantBinding::new(0, receipt.covenant_id),
                    if mode == "refund-amount" {
                        50000000 - 1
                    } else {
                        50000000
                    },
                )
                .output(p2pk(&public(&sponsor)), None, FUND - FEE),
        )?;
        let mut tx = tx;
        tx.inputs[1].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 1, &sponsor))?
            .drain();
        Ok((tx, entries))
    }
    fn advance(
        &self,
        cell: &StakeCell,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>, State, State)> {
        let builder = self.builder()?;
        let (receipt_state, receipt) = cell.receipt.as_ref().expect("actual answer receipt");
        let node = key(cell.node);
        let sponsor = key(2);
        let mut next = cell.state.clone();
        if matches!(&next["birthDaa"],ArtifactValue::Bytes(v) if v==&[0;8]) {
            next.insert(
                "birthDaa".into(),
                ArtifactValue::Bytes(BIRTH.to_le_bytes().to_vec()),
            );
        }
        let spk = builder
            .genesis_output(STAKE, next.clone(), KAS)?
            .script_public_key;
        let tokens = token_state(ATOMS, spk.script()[2..34].to_vec(), 3);
        let entries = vec![
            cell.gate.utxo.clone(),
            cell.token.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH - 1, false, None),
            receipt.utxo.clone(),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        STAKE,
                        cell.state.clone(),
                        EntryCall::new("advance").args(args![
                            sig,
                            cell.author.transaction_id.as_bytes().to_vec(),
                            cell.author.index as i64
                        ]),
                        cell.gate.outpoint,
                        entries[0].clone(),
                        if mode == "final" { u64::MAX } else { 0 },
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        cell.tokens.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], vec![0u8, 0]]),
                        cell.token.outpoint,
                        entries[1].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("ad".repeat(32).parse()?, 0),
                        entries[2].clone(),
                        vec![],
                        0,
                    )
                    .actor_input(
                        STAKE,
                        receipt_state.clone(),
                        EntryCall::new("consume").args(args![
                            cell.author.transaction_id.as_bytes().to_vec(),
                            cell.author.index as i64,
                            public(&node),
                            vec![9u8; 32],
                            cell.job.to_vec(),
                            match &receipt_state["answerHash"] {
                                ArtifactValue::Bytes(v) => v.clone(),
                                _ => panic!("hash"),
                            },
                            vec![0u8; 8],
                            BIRTH.to_le_bytes().to_vec(),
                            ATOMS,
                            3i64
                        ]),
                        receipt.outpoint,
                        entries[3].clone(),
                        0,
                    )
                    .actor_output(
                        STAKE,
                        next.clone(),
                        CovenantBinding::new(0, cell.gate.covenant_id),
                        KAS,
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        KAS,
                    )
                    .output(p2pk(&public(&sponsor)), None, FUND - FEE)
                    .actor_output(
                        STAKE,
                        receipt_state.clone(),
                        CovenantBinding::new(3, receipt.covenant_id),
                        50000000,
                    )
                    .lock_time(if mode == "short" {
                        BIRTH + WAIT - 1
                    } else {
                        BIRTH + WAIT
                    }),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut tx = make(signature(&unsigned, &entries, 0, &node))?;
        tx.inputs[2].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 2, &sponsor))?
            .drain();
        Ok((tx, entries, next, tokens))
    }
    fn withdraw(&self, cell: &StakeCell, mode: &str) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = self.builder()?;
        let node = key(cell.node);
        let sponsor = key(2);
        let returned = token_state(
            if mode == "token-amount" {
                ATOMS - 1
            } else {
                ATOMS
            },
            public(if mode == "token-owner" {
                &sponsor
            } else {
                &node
            }),
            0,
        );
        let entries = vec![
            cell.gate.utxo.clone(),
            cell.token.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH, false, None),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        STAKE,
                        cell.state.clone(),
                        EntryCall::new("withdraw").args(args![
                            sig,
                            cell.author.transaction_id.as_bytes().to_vec(),
                            cell.author.index as i64
                        ]),
                        cell.gate.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        cell.tokens.clone(),
                        EntryCall::new("transfer")
                            .args(args![vec![returned.clone()], vec![0u8, 0]]),
                        if mode == "mixed-genesis" {
                            TransactionOutpoint::new("ab".repeat(32).parse()?, 1)
                        } else {
                            cell.token.outpoint
                        },
                        entries[1].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("cd".repeat(32).parse()?, 0),
                        entries[2].clone(),
                        vec![],
                        0,
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        returned.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        if mode == "token-carrier" {
                            KAS - 1
                        } else {
                            KAS
                        },
                    )
                    .output(
                        p2pk(&public(if mode == "native-owner" {
                            &sponsor
                        } else {
                            &node
                        })),
                        None,
                        if mode == "native-amount" {
                            KAS - 1
                        } else {
                            KAS
                        },
                    )
                    .output(p2pk(&public(&sponsor)), None, FUND - FEE),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut node_sig = signature(
            &unsigned,
            &entries,
            0,
            if mode == "signature" { &sponsor } else { &node },
        );
        if mode == "sighash" {
            node_sig[64] = 2;
        }
        let mut tx = make(node_sig)?;
        tx.inputs[2].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 2, &sponsor))?
            .drain();
        Ok((tx, entries))
    }

    fn reclaim(
        &self,
        cell: &StakeCell,
        receipt: &CovenantOutput,
        proof: &State,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>)> {
        let builder = self.builder()?;
        let node = key(cell.node);
        let sponsor = key(2);
        let entries = vec![
            receipt.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH, false, None),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        STAKE,
                        proof.clone(),
                        EntryCall::new("reclaim").args(args![
                            sig,
                            cell.author.transaction_id.as_bytes().to_vec(),
                            cell.author.index as i64,
                            0i64
                        ]),
                        receipt.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .input(
                        TransactionOutpoint::new("dd".repeat(32).parse()?, 0),
                        entries[1].clone(),
                        vec![],
                        0,
                    )
                    .output(
                        p2pk(&public(if mode == "recipient" { &sponsor } else { &node })),
                        None,
                        if mode == "amount" {
                            50000000 - 1
                        } else {
                            50000000
                        },
                    )
                    .output(p2pk(&public(&sponsor)), None, FUND - FEE),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut sig = signature(
            &unsigned,
            &entries,
            0,
            if mode == "signature" { &sponsor } else { &node },
        );
        if mode == "sighash" {
            sig[64] = 2;
        }
        let mut tx = make(sig)?;
        tx.inputs[1].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 1, &sponsor))?
            .drain();
        Ok((tx, entries))
    }
}
struct StakeCell {
    state: State,
    gate: CovenantOutput,
    token: CovenantOutput,
    tokens: State,
    author: TransactionOutpoint,
    node: u8,
    job: [u8; 32],
    receipt: Option<(State, CovenantOutput)>,
}
#[test]
fn attested_first_answer_and_continuation_preserve_original_birth() -> Result<()> {
    let lab = Lab::new()?;
    let mut cell = lab.register(3, false).context("registration")?;
    let (mut tx, entries, next, tokens, proof) = lab.attest(&cell, "valid")?;
    println!(
        "context={:?}",
        kaspa_consensus_core::mass::MassCalculator::new_with_consensus_params(
            &kaspa_consensus_core::config::params::MAINNET_PARAMS
        )
        .calc_contextual_masses(&kaspa_consensus_core::tx::PopulatedTransaction::new(
            &tx,
            entries.clone()
        ))
    );
    println!(
        "masses={:?}",
        kaspa_consensus_core::mass::MassCalculator::new_with_consensus_params(
            &kaspa_consensus_core::config::params::MAINNET_PARAMS
        )
        .calc_non_contextual_masses(&tx)
    );
    println!(
        "first={:?}",
        execute_at_daa(&mut tx, &entries, BIRTH + 1).context("first attestation")?
    );
    assert_eq!(
        proof["birthDaa"],
        ArtifactValue::Bytes(BIRTH.to_le_bytes().to_vec())
    );
    cell.state = next;
    cell.tokens = tokens;
    cell.gate = successor(&tx, 0, BIRTH + 1)?;
    cell.token = successor(&tx, 1, BIRTH + 1)?;
    let (mut tx, entries, _, _, proof) = lab.attest(&cell, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + 100)?;
    assert_eq!(
        proof["birthDaa"],
        ArtifactValue::Bytes(BIRTH.to_le_bytes().to_vec())
    );
    Ok(())
}
#[test]
fn attested_rejects_foreign_stake_forged_receipt_and_modified_state() -> Result<()> {
    let lab = Lab::new()?;
    let cell = lab.register(3, false)?;
    for mode in [
        "origin",
        "signature",
        "sighash",
        "foreign-token",
        "token-daa",
        "gate-native",
        "token-native",
        "receipt-native",
        "reset-birth",
        "gate-amount",
        "gate-owner",
        "token-amount",
        "token-owner",
        "receipt-hash",
        "receipt-birth",
        "receipt-owner",
        "receipt-role",
        "payload-job",
    ] {
        let rejected = match lab.attest(&cell, mode) {
            Ok((mut tx, entries, _, _, _)) => execute_at_daa(&mut tx, &entries, BIRTH + 1).is_err(),
            Err(_) => true,
        };
        assert!(rejected, "forgery accepted: {mode}");
    }
    Ok(())
}

#[test]
fn receipt_is_independently_consumable_and_binds_every_voting_field() -> Result<()> {
    let lab = Lab::new()?;
    let cell = lab.register(3, false)?;
    let (mut answer, entries, _, _, proof) = lab.attest(&cell, "valid")?;
    execute_at_daa(&mut answer, &entries, BIRTH + 1)?;
    let receipt = successor(&answer, 2, BIRTH + 1)?;
    let (mut consumer, entries) = lab.consume(&cell, &receipt, &proof, "valid")?;
    execute_at_daa(&mut consumer, &entries, BIRTH + 2)?;
    let continued = successor(&consumer, 0, BIRTH + 2)?;
    let (mut consumer_again, entries_again) = lab.consume(&cell, &continued, &proof, "valid")?;
    execute_at_daa(&mut consumer_again, &entries_again, BIRTH + 3)?;
    for mode in [
        "birth",
        "hash",
        "origin",
        "node",
        "network",
        "job",
        "round",
        "amount",
        "refund-owner",
        "refund-amount",
    ] {
        let (mut tx, entries) = lab.consume(&cell, &receipt, &proof, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + 2).is_err(),
            "receipt alteration accepted: {mode}"
        );
    }
    // A caller can create an identical-looking RECEIPT genesis; it cannot acquire the stake's canonical covenant identity.
    let builder = lab.builder()?;
    let sponsor = key(2);
    let native = UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH, false, None);
    let mut fake = builder.build_unsigned(
        &TxContext::new()
            .input(
                TransactionOutpoint::new("ee".repeat(32).parse()?, 0),
                native.clone(),
                vec![],
                0,
            )
            .actor_genesis_output(0, "launch::fake", STAKE, proof.clone(), 50000000)
            .output(p2pk(&public(&sponsor)), None, FUND - 50000000 - FEE),
    )?;
    fake.inputs[0].signature_script = ScriptBuilder::new()
        .add_data(&signature(
            &fake,
            std::slice::from_ref(&native),
            0,
            &sponsor,
        ))?
        .drain();
    execute_at_daa(&mut fake, &[native], BIRTH + 1)?;
    let receipt = successor(&fake, 0, BIRTH + 1)?;
    let (mut consumer, entries) = lab.consume(&cell, &receipt, &proof, "valid")?;
    assert!(
        execute_at_daa(&mut consumer, &entries, BIRTH + 2).is_err(),
        "forged receipt genesis"
    );
    Ok(())
}
#[test]
fn original_birth_maturity_survives_early_answers_and_withdrawal_protects_funds() -> Result<()> {
    let lab = Lab::new()?;
    let mut cell = lab.register(3, false)?;
    let (mut tx, entries, next, tokens, proof) = lab.attest(&cell, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + 1)?;
    cell.state = next;
    cell.tokens = tokens;
    cell.gate = successor(&tx, 0, BIRTH + 1)?;
    cell.token = successor(&tx, 1, BIRTH + 1)?;
    cell.receipt = Some((proof, successor(&tx, 2, BIRTH + 1)?));
    let (tx, entries, _, _) = lab.advance(&cell, "valid")?;
    let mut early = tx.clone();
    assert!(execute_at_daa(&mut early, &entries, BIRTH + WAIT - 1).is_err());
    let mut mature = tx;
    execute_at_daa(&mut mature, &entries, BIRTH + WAIT + 1)?;
    for mode in ["short", "final"] {
        let (mut tx, entries, _, _) = lab.advance(&cell, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT).is_err(),
            "maturity bypass: {mode}"
        );
    }
    let (mut tx, entries) = lab.withdraw(&cell, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + 2)?;
    for mode in [
        "signature",
        "sighash",
        "native-owner",
        "native-amount",
        "token-owner",
        "token-amount",
        "token-carrier",
        "mixed-genesis",
    ] {
        let (mut tx, entries) = lab.withdraw(&cell, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + 2).is_err(),
            "withdraw theft: {mode}"
        );
    }
    Ok(())
}

struct PaymentCell {
    state: State,
    current: CovenantOutput,
    tree: merkle::Tree,
    network: [u8; 32],
    job: [u8; 32],
}
impl Lab {
    fn payment(&self) -> Result<PaymentCell> {
        self.payment_with(300 * KAS)
    }
    fn payment_with(&self, remaining: u64) -> Result<PaymentCell> {
        self.payment_custom(remaining, "valid", b"synthetic-job")
    }
    fn payment_custom(&self, remaining: u64, profile: &str, job_tag: &[u8]) -> Result<PaymentCell> {
        let builder = self.builder()?;
        let owner = key(1);
        let tree = merkle::Tree::new();
        let network = [9u8; 32];
        let job = merkle::hash(job_tag);
        let mut state = state! {network:network,jobId:job,originalJobTxId:vec![0;32],owner:public(&owner),stakeTokenId:hex::decode(TOKEN)?,stakeTokenTemplateHash:hex::decode(TEMPLATE)?,stakeTokenPrefixLen:1i64,stakeTokenSuffixLen:3885i64,stakeTokenExtension:vec![0;32],stakeTokenDecimals:8i64,refundAfter:2_000_000_000_000i64,remaining:remaining as i64,reserve:KAS as i64,paidRoot:tree.root(),lastAnswerHash:vec![0;32]};
        match profile {
            "token-id" => {
                state.insert("stakeTokenId".into(), ArtifactValue::Bytes(vec![0x77; 32]));
            }
            "template" => {
                state.insert(
                    "stakeTokenTemplateHash".into(),
                    ArtifactValue::Bytes(vec![0x77; 32]),
                );
            }
            "prefix" => {
                state.insert("stakeTokenPrefixLen".into(), ArtifactValue::Int(0));
            }
            "suffix" => {
                state.insert("stakeTokenSuffixLen".into(), ArtifactValue::Int(3884));
            }
            "extension" => {
                state.insert(
                    "stakeTokenExtension".into(),
                    ArtifactValue::Bytes(vec![1; 32]),
                );
            }
            "decimals" => {
                state.insert("stakeTokenDecimals".into(), ArtifactValue::Int(0));
            }
            _ => {}
        }
        let entries = vec![UtxoEntry::new(
            402 * KAS,
            p2pk(&public(&owner)),
            BIRTH - 1,
            false,
            None,
        )];
        let mut tx = builder.build_unsigned(
            &TxContext::new()
                .input(
                    TransactionOutpoint::new("ee".repeat(32).parse()?, 0),
                    entries[0].clone(),
                    vec![],
                    0,
                )
                .actor_genesis_output(
                    0,
                    "launch::payment",
                    "Payment",
                    state.clone(),
                    remaining + KAS,
                )
                .output(p2pk(&public(&owner)), None, 401 * KAS - remaining - FEE),
        )?;
        tx.inputs[0].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 0, &owner))?
            .drain();
        execute_at_daa(&mut tx, &entries, BIRTH)?;
        Ok(PaymentCell {
            state,
            current: successor(&tx, 0, BIRTH)?,
            tree,
            network,
            job,
        })
    }
    fn claim(
        &self,
        payment: &PaymentCell,
        stake: &StakeCell,
        mode: &str,
    ) -> Result<(Transaction, Vec<UtxoEntry>, State)> {
        let builder = self.builder()?;
        let (receipt_state, receipt) = stake.receipt.as_ref().expect("required receipt");
        let node = key(stake.node);
        let sponsor = key(2);
        let claim_key = merkle::claim_key(&payment.network, &payment.job, &public(&node));
        let mut proof = payment.tree.proof(claim_key);
        let mut next_tree = payment.tree.clone();
        next_tree.insert(claim_key);
        let mut payload = b"ORAKEL-JOB-ANSWER\0v2\0".to_vec();
        payload.extend(payment.network);
        let source_job = match &payment.state["originalJobTxId"] {
            ArtifactValue::Bytes(v) if v == &[0; 32] => {
                payment.current.outpoint.transaction_id.as_bytes().to_vec()
            }
            ArtifactValue::Bytes(v) => v.clone(),
            _ => panic!("jobtx"),
        };
        payload.extend(&source_job);
        payload.extend(public(&node));
        payload.extend(0u64.to_le_bytes());
        match mode {
            "wrong-network" => payload[21] ^= 1,
            "wrong-job" => payload[53] ^= 1,
            "wrong-answer-node" => payload[85] ^= 1,
            _ => {}
        }
        if mode != "empty-answer" {
            payload.extend_from_slice(b"{\"value\":\"52.5235\"}");
        }
        if mode == "missing-answer" {
            payload.clear();
        }
        if mode == "oversize-answer" {
            payload.resize(21 + 96 + 49153, 1);
        }
        if mode == "max-answer" {
            payload.resize(21 + 96 + 49152, 1);
        }
        let mut next = payment.state.clone();
        next.insert("originalJobTxId".into(), ArtifactValue::Bytes(source_job));
        next.insert(
            "remaining".into(),
            ArtifactValue::Int(int(&payment.state, "remaining") - KAS as i64),
        );
        next.insert(
            "paidRoot".into(),
            ArtifactValue::Bytes(next_tree.root().to_vec()),
        );
        next.insert(
            "lastAnswerHash".into(),
            ArtifactValue::Bytes(merkle::hash(&payload).to_vec()),
        );
        match mode {
            "root-reset" => {
                next.insert(
                    "paidRoot".into(),
                    ArtifactValue::Bytes(merkle::Tree::new().root().to_vec()),
                );
            }
            "remaining" => {
                next.insert("remaining".into(), payment.state["remaining"].clone());
            }
            "reserve" => {
                next.insert("reserve".into(), ArtifactValue::Int(0));
            }
            "owner" => {
                next.insert("owner".into(), ArtifactValue::Bytes(public(&sponsor)));
            }
            "job-state" => {
                next.insert("jobId".into(), ArtifactValue::Bytes(vec![1; 32]));
            }
            "network-state" => {
                next.insert("network".into(), ArtifactValue::Bytes(vec![1; 32]));
            }
            "deadline" => {
                next.insert("refundAfter".into(), ArtifactValue::Int(0));
            }
            "profile" => {
                next.insert("stakeTokenDecimals".into(), ArtifactValue::Int(0));
            }
            "answer-hash" => {
                next.insert("lastAnswerHash".into(), ArtifactValue::Bytes(vec![0; 32]));
            }
            "proof-bit" => proof[0] ^= 1,
            "proof-short" => {
                proof.pop();
            }
            "proof-long" => proof.push(0),
            _ => {}
        }
        let entries = vec![
            stake.gate.utxo.clone(),
            stake.token.utxo.clone(),
            payment.current.utxo.clone(),
            receipt.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH - 1, false, None),
        ];
        let make = |stake_sig: Vec<u8>, pay_sig: Vec<u8>| -> Result<Transaction> {
            let mut context = TxContext::new()
                .lock_time(BIRTH + WAIT)
                .payload(payload.clone())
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
                    "Payment",
                    payment.state.clone(),
                    EntryCall::new("claim").args(args![
                        public(&node),
                        pay_sig,
                        stake.gate.covenant_id,
                        proof.clone()
                    ]),
                    payment.current.outpoint,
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
                        vec![9u8; 32],
                        stake.job.to_vec(),
                        match &receipt_state["answerHash"] {
                            ArtifactValue::Bytes(v) => v.clone(),
                            _ => panic!("hash"),
                        },
                        vec![0u8; 8],
                        BIRTH.to_le_bytes().to_vec(),
                        ATOMS,
                        4i64
                    ]),
                    receipt.outpoint,
                    entries[3].clone(),
                    0,
                )
                .input(
                    TransactionOutpoint::new("ff".repeat(32).parse()?, 0),
                    entries[4].clone(),
                    vec![],
                    0,
                )
                .actor_output(
                    STAKE,
                    stake.state.clone(),
                    CovenantBinding::new(0, stake.gate.covenant_id),
                    KAS,
                )
                .actor_output(
                    TOKEN_ACTOR,
                    stake.tokens.clone(),
                    CovenantBinding::new(1, TOKEN.parse()?),
                    KAS,
                );
            if mode != "termination" {
                context = context.actor_output(
                    "Payment",
                    next.clone(),
                    CovenantBinding::new(
                        if mode == "binding" { 3 } else { 2 },
                        payment.current.covenant_id,
                    ),
                    payment.current.utxo.amount
                        - if matches!(mode, "reserve-burn" | "reserve-theft") {
                            2 * KAS
                        } else {
                            KAS
                        },
                );
            }
            context = context
                .output(
                    p2pk(&public(if mode == "recipient" { &sponsor } else { &node })),
                    None,
                    if mode == "five-kas" { 5 * KAS } else { KAS },
                )
                .actor_output(
                    STAKE,
                    receipt_state.clone(),
                    CovenantBinding::new(3, receipt.covenant_id),
                    50000000,
                )
                .output(
                    p2pk(&public(&sponsor)),
                    None,
                    FUND - FEE - if mode == "five-kas" { 4 * KAS } else { 0 }
                        + if mode == "reserve-theft" { KAS } else { 0 },
                );
            if mode == "missing-receipt" {
                context.inputs.remove(3);
                context.outputs.remove(4);
            }
            Ok(builder.build_unsigned(&context)?)
        };
        let unsigned = make(vec![0; 65], vec![0; 65])?;
        let mut signing_entries = entries.clone();
        if mode == "missing-receipt" {
            signing_entries.remove(3);
        }
        let stake_sig = signature(&unsigned, &signing_entries, 0, &node);
        let mut pay_sig = signature(
            &unsigned,
            &signing_entries,
            2,
            if mode == "signature" { &sponsor } else { &node },
        );
        if mode == "sighash" {
            pay_sig[64] = 2;
        }
        let mut tx = make(stake_sig, pay_sig)?;
        let sponsor_index = if mode == "missing-receipt" { 3 } else { 4 };
        tx.inputs[sponsor_index].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &signing_entries, sponsor_index, &sponsor))?
            .drain();
        if mode == "postsign-answer" {
            tx.payload.push(1);
        }
        Ok((tx, signing_entries, next))
    }
}

impl Lab {
    fn mature(&self, node: u8, payment: &PaymentCell) -> Result<StakeCell> {
        let mut cell = self.register(node, false)?;
        cell.job = match &payment.state["originalJobTxId"] {
            ArtifactValue::Bytes(v) if v == &[0; 32] => {
                payment.current.outpoint.transaction_id.as_bytes()
            }
            ArtifactValue::Bytes(v) => v.clone().try_into().unwrap(),
            _ => panic!("jobtx"),
        };
        let (mut tx, entries, next, tokens, proof) = self.attest(&cell, "valid")?;
        execute_at_daa(&mut tx, &entries, BIRTH + 1)?;
        cell.state = next;
        cell.tokens = tokens;
        cell.gate = successor(&tx, 0, BIRTH + 1)?;
        cell.token = successor(&tx, 1, BIRTH + 1)?;
        cell.receipt = Some((proof, successor(&tx, 2, BIRTH + 1)?));
        Ok(cell)
    }
}
#[test]
fn new_payment_accepts_two_nodes_once_and_rejects_all_existing_claim_attacks() -> Result<()> {
    let lab = Lab::new()?;
    let mut payment = lab.payment()?;
    for node in [3, 4] {
        let mut stake = lab.mature(node, &payment)?;
        let (mut tx, entries, next) = lab.claim(&payment, &stake, "valid")?;
        execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 2)?;
        payment.state = next;
        payment.current = successor(&tx, 2, BIRTH + WAIT + 2)?;
        payment.tree.insert(merkle::claim_key(
            &payment.network,
            &payment.job,
            &public(&key(node)),
        ));
        stake.gate = successor(&tx, 0, BIRTH + WAIT + 2)?;
        stake.token = successor(&tx, 1, BIRTH + WAIT + 2)?;
        let (mut tx, entries, _) = lab.claim(&payment, &stake, "valid")?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 3).is_err(),
            "duplicate reward"
        );
    }
    let payment = lab.payment()?;
    let stake = lab.mature(3, &payment)?;
    for mode in [
        "wrong-network",
        "wrong-job",
        "wrong-answer-node",
        "missing-answer",
        "missing-receipt",
        "oversize-answer",
        "root-reset",
        "remaining",
        "reserve",
        "owner",
        "job-state",
        "network-state",
        "deadline",
        "profile",
        "answer-hash",
        "proof-bit",
        "proof-short",
        "proof-long",
        "termination",
        "binding",
        "reserve-burn",
        "reserve-theft",
        "recipient",
        "five-kas",
        "signature",
        "sighash",
        "postsign-answer",
    ] {
        let rejected = match lab.claim(&payment, &stake, mode) {
            Ok((mut tx, entries, _)) => {
                execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 2).is_err()
            }
            Err(_) => true,
        };
        assert!(rejected, "claim attack accepted: {mode}");
    }
    Ok(())
}

#[test]
fn receipt_carrier_reclaim_requires_owner_and_preserves_full_value() -> Result<()> {
    let lab = Lab::new()?;
    let cell = lab.register(3, false)?;
    let (mut answer, entries, _, _, proof) = lab.attest(&cell, "valid")?;
    execute_at_daa(&mut answer, &entries, BIRTH + 1)?;
    let receipt = successor(&answer, 2, BIRTH + 1)?;
    let (mut tx, entries) = lab.reclaim(&cell, &receipt, &proof, "valid")?;
    execute_at_daa(&mut tx, &entries, BIRTH + 2)?;
    for mode in ["signature", "sighash", "recipient", "amount"] {
        let (mut tx, entries) = lab.reclaim(&cell, &receipt, &proof, mode)?;
        assert!(
            execute_at_daa(&mut tx, &entries, BIRTH + 2).is_err(),
            "receipt theft: {mode}"
        );
    }
    Ok(())
}
#[test]
fn forged_role_genesis_below_minimum_and_wrong_token_profile_cannot_attest() -> Result<()> {
    let lab = Lab::new()?;
    for cell in [
        lab.register(3, true)?,
        lab.register_full(3, false, 7, ATOMS, 8, BIRTH - 1000)?,
        lab.register_settings(3, false, 7, ATOMS - 1, 8)?,
        lab.register_settings(3, false, 7, ATOMS, 7)?,
    ] {
        let rejected = match lab.attest(&cell, "valid") {
            Ok((mut tx, entries, _, _, _)) => execute_at_daa(&mut tx, &entries, BIRTH + 1).is_err(),
            Err(_) => true,
        };
        assert!(rejected, "forged initial stake");
    }
    Ok(())
}

#[test]
fn payment_rejects_a_real_receipt_for_a_different_job() -> Result<()> {
    let lab = Lab::new()?;
    let target = lab.payment()?;
    let other = lab.payment_custom(300 * KAS, "valid", b"different-job")?;
    let stake = lab.mature(3, &other)?;
    let (mut tx, entries, _) = lab.claim(&target, &stake, "valid")?;
    assert!(
        execute_at_daa(&mut tx, &entries, BIRTH + WAIT + 2).is_err(),
        "receipt from another job accepted"
    );
    Ok(())
}
