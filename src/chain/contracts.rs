//! Deterministic covenant reconstruction and inspectable version-pinned sources.
use crate::config::text;
use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
pub const TOKEN_ID: &str = "bc25bca8b5a69315aac8513a8d44cf61fb8a91fe6b87d20be718e38fed42039e";
pub const TEMPLATE: &str = "9703112ee6e3555107cd168858992b77d3b74f655205b2b463b1f9ec2ec73cf7";
pub const PROFILE: &str = "kcc20-final-argent-soluni504e/1";
pub const COMPILER_SHA: &str = "10b8f3d5515f334bd4531485b4f2397a352313f54cc750a8194597918d7d2467";
const TOKEN_PROFILE: &[u8] = include_bytes!("../../contracts/vendor/kcc20/upstream-profile.json");
const TOKEN_ARTIFACT: &[u8] =
    include_bytes!("../../contracts/vendor/kcc20/upstream-token-artifact.json");
/// Embedded, version-pinned contract sources available without configuration or RPC.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ContractSource {
    pub id: &'static str,
    pub path: &'static str,
    pub source: &'static str,
    pub sha256: String,
    pub role: &'static str,
}
pub fn contract_sources() -> Vec<ContractSource> {
    [
        ("stake-v5-argent", "contracts/stake-v5/attested_stake.ag", include_bytes!("../../contracts/stake-v5/attested_stake.ag").as_slice(), "Additive owner stake, whole-age reset, partial/full withdrawal and receipt recovery"),
        ("stake-v5", "contracts/stake-v5/build/sil/Stake.sil", include_bytes!("../../contracts/stake-v5/build/sil/Stake.sil").as_slice(), "Generated independently pinned additive stake program"),
        ("fifty-v2-job-argent", "contracts/fifty-v2/contracts/oracle_fifty.ag", include_bytes!("../../contracts/fifty-v2/contracts/oracle_fifty.ag").as_slice(), "Fifty2: V5 stake admission, weighted median, two KAS reward and terminal anchor recovery"),
        ("fifty-v2-pledge-argent", "contracts/fifty-v2/contracts/job_pledge.ag", include_bytes!("../../contracts/fifty-v2/contracts/job_pledge.ag").as_slice(), "Fifty2 210 SOLUNI client pledge"),
        ("fifty-v2-consumer-argent", "contracts/fifty-v2/contracts/fifty_consumer.ag", include_bytes!("../../contracts/fifty-v2/contracts/fifty_consumer.ag").as_slice(), "Fifty2 caller authority and anchor recovery"),
        ("fifty-v2-reader-argent", "contracts/fifty-v2/contracts/closed_reader.ag", include_bytes!("../../contracts/fifty-v2/contracts/closed_reader.ag").as_slice(), "Read finalized Fifty2 result before anchor recovery"),
        (
            "kcc20",
            "contracts/vendor/kcc20/KCC20.upstream.sil",
            include_bytes!("../../contracts/vendor/kcc20/KCC20.upstream.sil").as_slice(),
            "Pinned KCC20 token conservation and ownership",
        ),

    ]
    .into_iter()
    .map(|(id, path, source, role)| ContractSource {
        id,
        path,
        source: std::str::from_utf8(source).expect("bundled contract source is UTF8"),
        sha256: hex::encode(Sha256::digest(source)),
        role,
    })
    .collect()
}
pub fn script_hash(code: &[u8]) -> Vec<u8> {
    blake2b_simd::Params::new()
        .hash_length(32)
        .hash(code)
        .as_bytes()
        .to_vec()
}
pub fn spk(code: &[u8]) -> Vec<u8> {
    [vec![0xaa, 0x20], script_hash(code), vec![0x87]].concat()
}
pub fn address(script: &[u8]) -> Result<String> {
    use kaspa_addresses::{Address, Prefix, Version};
    if script.len() == 35 && script[..2] == [0xaa, 0x20] && script[34] == 0x87 {
        return Ok(Address::new(Prefix::Mainnet, Version::ScriptHash, &script[2..34]).to_string());
    }
    if script.len() == 34 && script[0] == 32 && script[33] == 0xac {
        return Ok(Address::new(Prefix::Mainnet, Version::PubKey, &script[1..33]).to_string());
    }
    anyhow::bail!("ordinary P2SH or P2PK required")
}
pub fn token_program(amount: u64, owner: &[u8], scheme: u8) -> Result<Vec<u8>> {
    ensure!(
        amount <= i64::MAX as u64 && owner.len() == 32,
        "invalid token state"
    );
    ensure!(
        hex::encode(Sha256::digest(TOKEN_PROFILE))
            == "49f871c170076a24549baeb9a7db181464f5557b617db5b35e0450966b189754",
        "token profile differs"
    );
    let p: Value = serde_json::from_slice(TOKEN_PROFILE)?;
    ensure!(
        p["runtime_template_hash"] == TEMPLATE
            && hex::encode(Sha256::digest(TOKEN_ARTIFACT)) == text(&p["upstream_artifact_sha256"])?,
        "token artifact differs"
    );
    let prefix = hex::decode(text(&p["runtime_template_prefix_hex"])?)?;
    let suffix = hex::decode(text(&p["runtime_template_suffix_hex"])?)?;
    ensure!(
        prefix.len() == 1 && suffix.len() == 3885,
        "token layout differs"
    );
    let fields = [
        hex::decode(TEMPLATE)?,
        (amount as i64).to_le_bytes().to_vec(),
        owner.to_vec(),
        vec![scheme],
        vec![0],
        vec![0; 32],
        vec![0; 32],
    ];
    let mut state = Vec::new();
    for f in fields {
        state.push(f.len() as u8);
        state.extend(f);
    }
    ensure!(state.len() == 145, "token state span differs");
    Ok([prefix, state, suffix].concat())
}
