//! Public manifest for the atomic fifty-answer profile. No wallet access.
use crate::protocol;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, str::FromStr};
pub const PROFILE_V2: &str = "oracle-fifty-atomic/2";
pub const PROFILE_V3: &str = "oracle-fifty-atomic/3";
pub const PROFILE_V4: &str = "oracle-fifty-atomic/4";
pub fn reward_sompi(manifest: &Value) -> Result<u64> {
    match manifest["profile"].as_str() {
        Some(PROFILE_V4) => manifest["reward_sompi"]
            .as_u64()
            .filter(|r| (100_000_000..=200_000_000).contains(r))
            .context("Fifty4 requires an integer reward of 1 to 2 KAS"),
        Some(PROFILE_V2 | PROFILE_V3) if manifest.get("reward_sompi").is_none() => {
            Ok(crate::fifty::REWARD)
        }
        _ => anyhow::bail!("unsupported reward profile"),
    }
}
pub const PROFILE: &str = PROFILE_V3;
pub fn is_supported(profile: &Value) -> bool {
    matches!(profile.as_str(), Some(PROFILE_V2 | PROFILE_V3 | PROFILE_V4))
}
pub fn uses_server_clock(profile: &Value) -> bool {
    profile == PROFILE_V3 || profile == PROFILE_V4
}
pub const SOURCE_POLICY: &str = "random-successful-source";
pub fn validate(manifest: &Value) -> Result<()> {
    protocol::fields(
        manifest,
        &[
            "profile",
            "network",
            "name",
            "owner",
            "nonce",
            "query_at",
            "sources",
            "source_policy",
        ],
        &["reward_sompi"],
    )?;
    reward_sompi(manifest)?;
    ensure!(
        is_supported(&manifest["profile"]) && manifest["network"] == "kaspa-mainnet",
        "unsupported fifty profile/network"
    );
    ensure!(
        manifest["source_policy"] == SOURCE_POLICY,
        "source selection policy differs"
    );
    protocol::text(&manifest["name"], 80, false)?;
    secp256k1::XOnlyPublicKey::from_str(protocol::hex32(&manifest["owner"])?)?;
    ensure!(
        protocol::hex32(&manifest["nonce"])? != "00".repeat(32),
        "nonzero nonce required"
    );
    protocol::integer(&manifest["query_at"], 500_000_000, 3_999_999_699)?;
    let sources = manifest["sources"].as_array().context("sources required")?;
    ensure!(
        (1..=3).contains(&sources.len()),
        "one to three sources required"
    );
    let mut seen = BTreeSet::new();
    for source in sources {
        protocol::source_validate(source)?;
        ensure!(
            seen.insert(protocol::canonical(source)?),
            "duplicate source"
        );
    }
    ensure!(
        protocol::canonical(manifest)?.len() <= 8192,
        "fifty manifest exceeds contract payload limit"
    );
    Ok(())
}
pub fn make_manifest(settings: &Value, key: &str, nonce: &str) -> Result<Value> {
    protocol::fields(
        settings,
        &["name", "query_at", "sources"],
        &["profile", "reward_sompi"],
    )?;
    let profile = settings
        .get("profile")
        .map(|value| value.as_str().context("profile must be text"))
        .transpose()?
        .unwrap_or(PROFILE);
    let mut manifest = json!({
    "profile":profile,
    "network":"kaspa-mainnet",
    "name":settings[
    "name"
    ],
    "owner":key,
    "nonce":nonce,
    "query_at":settings[
    "query_at"
    ],
    "sources":settings[
    "sources"
    ],
    "source_policy":SOURCE_POLICY
    });
    if let Some(reward) = settings.get("reward_sompi") {
        manifest["reward_sompi"] = reward.clone();
    }
    validate(&manifest)?;
    Ok(manifest)
}
pub fn hash(manifest: &Value) -> Result<String> {
    validate(manifest)?;
    Ok(hex::encode(Sha256::digest(protocol::canonical(manifest)?)))
}
/// Transport-only representation for the existing verified JSON extractor.
/// Contains no payment, pledge, or monetary budget fields.
pub fn legacy_collection_manifest(manifest: &Value) -> Result<Value> {
    validate(manifest)?;
    crate::job_builder::make_collection_manifest(
        &json!({"name":manifest["name"],"query_at":manifest["query_at"],"sources":manifest["sources"]}),
        manifest["owner"].as_str().context("owner")?,
        manifest["query_at"].as_u64().context("query_at")?,
        manifest["nonce"].as_str().context("nonce")?,
    )
}
