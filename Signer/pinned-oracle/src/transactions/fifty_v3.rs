//! Pinned server-clock Fifty3 program; timestamp metadata remains immutable.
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
        include_bytes!("../../contracts/fifty-v3/artifacts/job/artifact.json"),
        include_bytes!("../../contracts/stake-v5/build/artifact.json"),
        include_bytes!("../../contracts/vendor/kcc20/upstream-token-artifact.json"),
        include_bytes!("../../contracts/fifty-v3/artifacts/job/apps/JobPledge/artifact.json"),
        include_bytes!("../../contracts/fifty-v3/artifacts/consumer/artifact.json"),
        include_bytes!("../../contracts/fifty-v3/artifacts/reader/artifact.json"),
    ];
    use sha2::{Digest, Sha256};
    let pins = [
        "21cf52d4cb0d3e968854b9cfedefdeb96d04b3531a28c03ffcf9cd570ba37d0c",
        "c91926f37be2415e14f9956379ec98fde9f60ab86d0817808415267701edbec9",
        "150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432",
        "b36512f16e65ddc24c42610c87a29aa4da87f3247501de7016a866962fd12bf2",
        "7842384925174a224e9d13c8245cb21e045e7d68b78251b563496dda72efe1f5",
        "2fac45667ced6bff21dfc3ef1fa60913ca32bd34477ec1cd70603ed523acc0dc",
    ];
    for (bytes, pin) in raw.iter().zip(pins) {
        ensure!(
            hex::encode(Sha256::digest(bytes)) == pin,
            "fifty-v3 artifact pin differs"
        );
    }
    FiftyAdapter::from_artifacts(
        raw.iter()
            .map(|b| serde_json::from_slice(b))
            .collect::<std::result::Result<_, _>>()?,
    )
}
