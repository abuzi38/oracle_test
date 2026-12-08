//! Pure strict wallet-document decoding; callers own and erase the raw bytes.
use secp256k1::{Keypair, SECP256K1};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) fn decode(raw: &[u8]) -> Result<Keypair> {
    fn secret_text<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Zeroizing<String>, D::Error> {
        <String as serde::Deserialize>::deserialize(deserializer).map(Zeroizing::new)
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SecretWallet {
        network: String,
        #[serde(deserialize_with = "secret_text")]
        private_key: Zeroizing<String>,
    }
    let value: SecretWallet = serde_json::from_slice(raw)?;
    if value.network != "kaspa-mainnet" {
        return Err("wallet network mismatch".into());
    }
    let key = Zeroizing::new(hex::decode(value.private_key.as_str())?);
    Ok(Keypair::from_seckey_slice(SECP256K1, &key)?)
}
