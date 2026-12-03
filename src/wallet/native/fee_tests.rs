//! Offline fee regressions against the pinned consensus mass calculator.
use super::*;

#[test]
fn relay_fee_matches_sdk_floor_tiny_mass_and_overflow_rules() {
    assert_eq!(relay_fee(9810, 100_000).unwrap(), 981_000);
    assert_eq!(relay_fee(1, 2550).unwrap(), 2);
    assert_eq!(relay_fee(0, 100_000).unwrap(), 100_000);
    assert_eq!(relay_fee(1, 1).unwrap(), 1);
    assert!(relay_fee(1, 0).is_err());
    assert!(relay_fee(u64::MAX, 100_000).is_err());
    assert!(FeePolicy::from_request(&json!({"fee_rate_milli":"0"})).is_err());
    assert!(
        FeePolicy::from_request(
            &json!({"fee_rate_milli":"1000","minimum_relay_fee_rate_milli":"0"})
        )
        .is_err()
    );
}

#[test]
fn storage_heavy_stake_pays_actual_relay_floor_without_storage_multiplier() {
    use crate::stake_v5 as stake;
    let key = Keypair::from_seckey_slice(SECP256K1, &[1; 32]).unwrap();
    let owner = key.x_only_public_key().0.serialize();
    let artifacts = stake::artifacts().unwrap();
    let builder = artifacts.builder().unwrap();
    let token_amount = 13_000 * 100_000_000;
    let token = builder
        .covenant_utxo(
            stake::TOKEN_ACTOR,
            st(token_amount, &owner, 0),
            100_000_000,
            500_000_000,
            false,
            Some(TOKEN.parse().unwrap()),
        )
        .unwrap();
    let tokens = json!({
    "amount_raw":token_amount.to_string(),
    "outpoint":{
    "transactionId":"11".repeat(32),
    "index":0
    },
    "utxoEntry":{
    "amount":token.amount.to_string(),
    "scriptPublicKey":{
    "version":0,
    "scriptPublicKey":hex::encode(token.script_public_key.script())
    },
    "blockDaaScore":"500000000",
    "isCoinbase":false,
    "covenantId":TOKEN
    }
    });
    let funding = json!({
    "outpoint":{
    "transactionId":"22".repeat(32),
    "index":0
    },
    "utxoEntry":{
    "amount":"1000000000",
    "scriptPublicKey":{
    "version":0,
    "scriptPublicKey":hex::encode(p2pk(&owner).script())
    },
    "blockDaaScore":"500000000",
    "isCoinbase":false
    }
    });
    let mut request = json!({
    "operation":"stake-v5-register",
    "network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),
    "node_key":hex::encode(owner),
    "amount_raw":stake::TIER_ATOMS.to_string(),
    "token_utxos":[
    tokens
    ],
    "funding_utxos":[
    funding
    ],
    "fee_rate_milli":"1000",
    "max_fee_sompi":"10000000"
    });
    let prepared = crate::stake_v5::builder::build("stake-v5-register", &request, &key).unwrap();
    verify_prepared(&prepared).unwrap();
    let details = prepared_fee_requirements(&prepared, 100_000).unwrap();
    let total_mass = details["mass"].as_u64().unwrap();
    let non_contextual = details["relay_mass"].as_u64().unwrap();
    let fee = uint(&details["fee_sompi"]).unwrap();
    assert!(
        total_mass > non_contextual * 5,
        "fixture must be storage dominated"
    );
    assert_eq!(fee, non_contextual * 100);
    assert_eq!(fee, uint(&details["minimum_relay_fee_sompi"]).unwrap());
    assert!(fee < total_mass * 100);
    assert!(fee <= 10_000_000);

    request["max_fee_sompi"] = json!((fee - 1).to_string());
    assert!(
        crate::stake_v5::builder::build("stake-v5-register", &request, &key).is_err(),
        "relay floor cannot exceed operator ceiling"
    );
    request["max_fee_sompi"] = json!("100000000");
    request["minimum_relay_fee_rate_milli"] = json!("200000");
    let higher_relay =
        crate::stake_v5::builder::build("stake-v5-register", &request, &key).unwrap();
    let higher_details = prepared_fee_requirements(&higher_relay, 200_000).unwrap();
    assert_eq!(
        uint(&higher_details["fee_sompi"]).unwrap(),
        higher_details["relay_mass"].as_u64().unwrap() * 200
    );

    request["fee_rate_milli"] = json!("100000");
    let priority = crate::stake_v5::builder::build("stake-v5-register", &request, &key).unwrap();
    assert!(uint(&priority["fee_sompi"]).unwrap() >= priority["mass"].as_u64().unwrap() * 100);
    let mut tampered = prepared.clone();
    tampered["fee_sompi"] = json!((fee - 1).to_string());
    assert!(prepared_fee_requirements(&tampered, 100_000).is_err());
}
