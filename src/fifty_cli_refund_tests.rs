use super::*;

pub(super) fn check_retained_refund_without_manifest(
    original: &Value,
    key: &Keypair,
    job: &ChainCell,
    origin: Origin,
) -> Result<()> {
    struct RefundRpc {
        job: ChainCell,
        live: bool,
    }
    impl crate::chain::rpc::Rpc for RefundRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet",
                    "pastMedianTime":crate::config::now()*1000,"virtualDaaScore":500000020})),
                "getBlock" => Ok(
                    json!({"block":{"header":{"timestamp":crate::config::now()*1000,
                    "blueScore":500000020},"verboseData":{"hash":request["hash"],
                    "selectedParentHash":"44".repeat(32),"isChainBlock":true}}}),
                ),
                "getUtxosByAddresses" => Ok(json!({"entries":if self.live {
                    vec![public_cell(&self.job)]
                } else {vec![]}})),
                _ => bail!("unexpected refund proof RPC {method}"),
            }
        }
    }
    let proof = json!({"job":job,"job_origin":origin,"anchor":"55".repeat(32)});
    let chain = crate::chain::Chain::new(
        std::sync::Arc::new(RefundRpc {
            job: job.clone(),
            live: true,
        }),
        std::path::Path::new("unused"),
    );
    let head = view::refund_head_from_proof(&proof, &chain)?;
    assert_eq!(head["financial_proof_only"], true);
    for deleted in [
        "manifest",
        "records",
        "median",
        "state",
        "local_observations",
    ] {
        assert!(head.get(deleted).is_none());
    }
    let mut request = original.clone();
    request["operation"] = json!("fifty-prepare-anchor-reclaim");
    request.as_object_mut().unwrap().remove("manifest");
    request["head"] = head;
    let prepared = run(&request)?;
    assert!(prepared["manifest"].is_null());
    let signed = sign(&request, key)?;
    let result = run(&json!({"operation":"fifty-finalize","prepared":prepared,
        "signed_tx_json":serde_json::to_string(&signed)?}))?;
    assert_eq!(result["vm_verified"], true);
    assert_eq!(result["profile"], crate::fifty_manifest::PROFILE_V2);
    assert_eq!(
        result["transaction"]["outputs"][0]["amount"],
        KAS.to_string()
    );
    for mutation in ["owner", "origin", "hash", "profile", "marker", "operation"] {
        let mut bad = request.clone();
        match mutation {
            "owner" => {
                bad["public_key"] = json!(hex::encode(
                    Keypair::from_seckey_slice(SECP256K1, &[38; 32])?
                        .x_only_public_key()
                        .0
                        .serialize()
                ))
            }
            "origin" => bad["head"]["job_origin"]["transactionId"] = json!("77".repeat(32)),
            "hash" => bad["head"]["manifest_hash"] = json!("77".repeat(32)),
            "profile" => bad["head"]["profile"] = json!("oracle-fifty-atomic/1"),
            "marker" => bad["head"]["financial_proof_only"] = json!(false),
            _ => bad["operation"] = json!("fifty-prepare-finalize"),
        }
        assert!(run(&bad).is_err(), "accepted altered refund {mutation}");
    }
    let spent = crate::chain::Chain::new(
        std::sync::Arc::new(RefundRpc {
            job: job.clone(),
            live: false,
        }),
        std::path::Path::new("unused"),
    );
    assert!(view::refund_head_from_proof(&proof, &spent).is_err());
    Ok(())
}
