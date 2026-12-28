//! Pinned server-clock Fifty4 program; timestamp metadata remains immutable.
use crate::fifty::FiftyAdapter;
use anyhow::{Result, ensure};
/// Immutable artifact verification and parsing run once per process. Each caller
/// receives its own adapter handle; transaction and chain state are never cached.
pub fn embedded() -> Result<FiftyAdapter> {
    static ADAPTER: std::sync::OnceLock<std::result::Result<FiftyAdapter, String>> =
        std::sync::OnceLock::new();
    cached_adapter(&ADAPTER, load_embedded)
}

fn cached_adapter(
    cache: &std::sync::OnceLock<std::result::Result<FiftyAdapter, String>>,
    initialize: impl FnOnce() -> Result<FiftyAdapter>,
) -> Result<FiftyAdapter> {
    cache
        .get_or_init(|| initialize().map_err(|error| format!("{error:#}")))
        .as_ref()
        .cloned()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

fn load_embedded() -> Result<FiftyAdapter> {
    let raw: [&[u8]; 6] = [
        include_bytes!("../../contracts/fifty-v4/artifacts/job/artifact.json"),
        include_bytes!("../../contracts/stake-v5/build/artifact.json"),
        include_bytes!("../../contracts/vendor/kcc20/upstream-token-artifact.json"),
        include_bytes!("../../contracts/fifty-v4/artifacts/job/apps/JobPledge/artifact.json"),
        include_bytes!("../../contracts/fifty-v4/artifacts/consumer/artifact.json"),
        include_bytes!("../../contracts/fifty-v4/artifacts/reader/artifact.json"),
    ];
    use sha2::{Digest, Sha256};
    let pins = [
        "8195686af39e3d7be0dabfa466f854fe27564df62abb1853d40f0ac4a7e723fa",
        "c91926f37be2415e14f9956379ec98fde9f60ab86d0817808415267701edbec9",
        "150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432",
        "5f314f55aa04b62163a8a6c9f00b79fc5728b3e43539ca12b875058ae8a55809",
        "e143971b18d82b7cb497ccece001cfa1ca757850b220d0034aa248461b4e501b",
        "38a3f97a52d0418735292a405de53ee0a84f2eb7a4fd3d016b8f15ce6e0018ef",
    ];
    for (bytes, pin) in raw.iter().zip(pins) {
        ensure!(
            hex::encode(Sha256::digest(bytes)) == pin,
            "fifty-v4 artifact pin differs"
        );
    }
    FiftyAdapter::from_artifacts(
        raw.iter()
            .map(|b| serde_json::from_slice(b))
            .collect::<std::result::Result<_, _>>()?,
    )
}
