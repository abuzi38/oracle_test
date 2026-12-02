//! Independent node stores race one shared payment head.
//! This exercises durable state and real sparse Merkle roots, not the network,
//! transaction validation, signing, fee accounting or scheduling fairness.
use oracle_node::{
    governance::{Tree, claim_key},
    storage::Store,
};
use serde_json::{Value, json};
use std::path::Path;
fn h(x: usize) -> String {
    format!("{x:064x}")
}
fn simulate(n: usize) -> anyhow::Result<()> {
    let network = [1; 32];
    let job = [2; 32];
    let payment = h(1);
    let mut tree = Tree::new();
    let mut paid = Vec::<Value>::new();
    let mut head = json!({"payment_id":payment,"job_txid":payment,"paid_keys":paid,"closed":false,"state":{"remaining":30000000000u64,"paid_root":tree.root()},"utxo":{"outpoint":{"transactionId":payment,"index":3}}});
    let stores = (0..n)
        .map(|_| Store::open(Path::new(":memory:"), None))
        .collect::<anyhow::Result<Vec<_>>>()?;
    for (i, s) in stores.iter().enumerate() {
        s.set_cursor(&h(100))?;
        s.apply_scan(&json!({"cursor":h(101),"scan_anchors":[h(101)],"accepted_txids":[payment],"reward_updates":[{"payment_id":payment,"txid":payment,"anchor":h(101),"previous":null,"next":head}]}))?;
        s.enqueue_reward_claim(
            &payment,
            &h(1000 + i),
            &json!({"round":0,"value":"1.230000000000000000"}),
        )?;
    }
    let mut attempts = 0;
    for winner in 0..n {
        let mut signed = Vec::new();
        for (i, s) in stores.iter().enumerate().skip(winner) {
            let tx = h(10000 + winner * 100 + i);
            let old = &head["utxo"]["outpoint"];
            let funding = h(100000 + i);
            let p = json!({"txid":tx,"inputs":[{"txid":old["transactionId"],"index":old["index"]},{"txid":funding,"index":0}],"transaction":{"payload":"immutable frozen model payload","inputs":[{"previousOutpoint":old}]}});
            assert_eq!(s.reward_claims()?[0]["status"], "pending");
            s.freeze_reward_claim(&payment, &h(1000 + i), &head, &p)?;
            s.mark_wallet_transaction(&tx, "submitted")?;
            // No disposition after an ambiguous send retains the same frozen attempt.
            assert_eq!(s.reward_claims()?[0]["status"], "frozen");
            assert_eq!(s.prepared_transaction(&tx)?, Some(p.clone()));
            assert!(s.reserved_inputs()?.contains(&(funding, 0)));
            assert!(
                s.freeze_reward_claim(&payment, &h(1000 + i), &head, &json!({"txid":h(900000+i)}))
                    .is_err()
            );
            signed.push((i, p));
            attempts += 1;
        }
        let tx = h(10000 + winner * 100 + winner);
        let anchor = h(102 + winner);
        paid.push(json!(h(1000 + winner)));
        let key: [u8; 32] = hex::decode(h(1000 + winner))?.try_into().unwrap();
        tree.insert(claim_key(&network, &job, &key));
        let mut next = head.clone();
        next["paid_keys"] = json!(paid);
        next["state"]["paid_root"] = json!(tree.root());
        next["state"]["remaining"] = json!(30000000000u64 - 100000000 * (winner as u64 + 1));
        next["utxo"]["outpoint"] = json!({"transactionId":tx,"index":2});
        for (i, s) in stores.iter().enumerate() {
            s.apply_scan(&json!({"cursor":anchor,"scan_anchors":[anchor],"accepted_txids":[tx],"reward_updates":[{"payment_id":payment,"txid":tx,"anchor":anchor,"previous":head,"next":next}]}))?;
            assert_eq!(s.reward_head(&payment)?, Some(next.clone()));
            assert_eq!(
                s.reward_claims()?[0]["status"],
                if i <= winner { "paid" } else { "pending" }
            );
            assert_eq!(
                s.reward_claims()?[0]["answer"]["value"],
                "1.230000000000000000"
            );
            if i > winner {
                assert!(!s.reserved_inputs()?.contains(&(h(100000 + i), 0)));
            }
            if i <= winner {
                assert!(
                    s.freeze_reward_claim(
                        &payment,
                        &h(1000 + i),
                        &next,
                        &json!({"txid":h(700000+i)})
                    )
                    .is_err()
                );
            }
        }
        for (i, p) in signed {
            assert_eq!(
                stores[i].prepared_transaction(p["txid"].as_str().unwrap())?,
                Some(p)
            );
        }
        head = next;
    }
    assert_eq!(head["paid_keys"].as_array().unwrap().len(), n);
    let mut root_check = Tree::new();
    for i in 0..n {
        let key: [u8; 32] = hex::decode(h(1000 + i))?.try_into().unwrap();
        root_check.insert(claim_key(&network, &job, &key));
    }
    assert_eq!(root_check.root(), tree.root());
    println!(
        "MODEL nodes={n} accepted_claims={n} frozen_attempts={attempts} loser_rebuilds={} unique_paid_keys={n}",
        attempts - n
    );
    Ok(())
}
#[test]
fn ten_nodes() -> anyhow::Result<()> {
    simulate(10)
}
#[test]
fn fifteen_nodes() -> anyhow::Result<()> {
    simulate(15)
}
#[test]
fn thirty_nodes() -> anyhow::Result<()> {
    simulate(30)
}
