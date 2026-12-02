//! Deterministic covenant reconstruction and inspectable version-pinned sources.
use crate::{
    config::{text, uint},
    protocol,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};
pub const TOKEN_ID: &str = "bc25bca8b5a69315aac8513a8d44cf61fb8a91fe6b87d20be718e38fed42039e";
pub const TEMPLATE: &str = "9703112ee6e3555107cd168858992b77d3b74f655205b2b463b1f9ec2ec73cf7";
pub const PROFILE: &str = "kcc20-final-argent-soluni504e/1";
pub const COMPILER_SHA: &str = "10b8f3d5515f334bd4531485b4f2397a352313f54cc750a8194597918d7d2467";
const JOB: &[u8] = include_bytes!("../../contracts/templates/jobs/oracle_job.sil");
const PLEDGE: &[u8] = include_bytes!("../../contracts/templates/jobs/oracle_pledge.sil");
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
            "fifty-job-argent",
            "contracts/fifty/contracts/oracle_fifty.ag",
            include_bytes!("../../contracts/fifty/contracts/oracle_fifty.ag").as_slice(),
            "Atomic fifty-answer job, exact weighted median and two KAS admission reward",
        ),
        (
            "fifty-pledge-argent",
            "contracts/fifty/contracts/job_pledge.ag",
            include_bytes!("../../contracts/fifty/contracts/job_pledge.ag").as_slice(),
            "Exactly 210 SOLUNI client pledge and atomic authorized refund",
        ),
        (
            "fifty-consumer-argent",
            "contracts/fifty/contracts/fifty_consumer.ag",
            include_bytes!("../../contracts/fifty/contracts/fifty_consumer.ag").as_slice(),
            "Caller authority binding and atomic oracle result consumption",
        ),
        (
            "fifty-reader-argent",
            "contracts/fifty/contracts/closed_reader.ag",
            include_bytes!("../../contracts/fifty/contracts/closed_reader.ag").as_slice(),
            "Read immutable finalized oracle result",
        ),
        (
            "job",
            "contracts/templates/jobs/oracle_job.sil",
            JOB,
            "Owner-authorized job refund after end time",
        ),
        (
            "client-pledge",
            "contracts/templates/jobs/oracle_pledge.sil",
            PLEDGE,
            "2100-token client pledge and protected native refund",
        ),
        (
            "kcc20",
            "contracts/vendor/kcc20/KCC20.upstream.sil",
            include_bytes!("../../contracts/vendor/kcc20/KCC20.upstream.sil").as_slice(),
            "Pinned KCC20 token conservation and ownership",
        ),
        (
            "governance-payment-argent",
            "contracts/attested/attested_payment.ag",
            include_bytes!("../../contracts/attested/attested_payment.ag").as_slice(),
            "Argent source: fixed once-per-key job payment and creator refund",
        ),
        (
            "governance-stake-argent",
            "contracts/attested/attested_stake.ag",
            include_bytes!("../../contracts/attested/attested_stake.ag").as_slice(),
            "Argent source: locked node pledge, 864000-DAA maturity and withdrawal",
        ),
        (
            "governance-payment",
            "contracts/attested/payment-build/sil/Payment.sil",
            include_bytes!("../../contracts/attested/payment-build/sil/Payment.sil").as_slice(),
            "Generated payment covenant: 1 KAS claim with signed job answer",
        ),
        (
            "governance-stake",
            "contracts/attested/stake-build/sil/Stake.sil",
            include_bytes!("../../contracts/attested/stake-build/sil/Stake.sil").as_slice(),
            "Generated stake covenant: real SOLUNI lock and chain-age proof",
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
fn byte_arg(v: &[u8], fixed: bool) -> Value {
    let dim = if fixed {
        json!({"kind":"fixed","value":v.len()})
    } else {
        json!({"kind":"dynamic"})
    };
    json!({"kind":"array","data":{"type_ref":{"base":"byte","array_dims":[dim]},"values":v.iter().map(|b|json!({"kind":"byte","data":b})).collect::<Vec<_>>()}})
}
fn num(v: u64, temporal: bool) -> Value {
    json!({"kind":if temporal{"temporal"}else{"int"},"data":v})
}
pub struct Contracts {
    compiler: PathBuf,
    cache: Mutex<BTreeMap<String, Vec<u8>>>,
}
impl Contracts {
    pub fn new(compiler: &Path) -> Self {
        Self {
            compiler: compiler.into(),
            cache: Mutex::new(BTreeMap::new()),
        }
    }
    fn compile(&self, name: &str, source: &[u8], args: Value) -> Result<Vec<u8>> {
        let key = format!("{}:{}", name, args);
        if let Some(v) = self.cache.lock().unwrap().get(&key) {
            return Ok(v.clone());
        }
        ensure!(
            hex::encode(Sha256::digest(std::fs::read(&self.compiler)?)) == COMPILER_SHA,
            "pinned compiler unavailable or changed"
        );
        let tmp = tempfile::tempdir()?;
        let input = tmp.path().join(name);
        let constructor = tmp.path().join("args.json");
        let output = tmp.path().join("artifact.json");
        std::fs::write(&input, source)?;
        std::fs::write(&constructor, serde_json::to_vec(&args)?)?;
        let mut child = Command::new(&self.compiler)
            .arg(&input)
            .arg("--constructor-args")
            .arg(&constructor)
            .arg("-o")
            .arg(&output)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // The parent waits for completion; an unread pipe can fill and block
            // the compiler. Diagnostics never contain untrusted compiler output.
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "covenant compilation failed");
                break;
            }
            if start.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("covenant compilation timed out");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(output)?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 1024 * 1024, "compiler output exceeds bound");
        let artifact: Value = serde_json::from_slice(&bytes)?;
        let code = artifact["bytecode"]
            .as_array()
            .context("bytecode required")?
            .iter()
            .map(|v| Ok(u8::try_from(uint(v)?)?))
            .collect::<Result<Vec<_>>>()?;
        ensure!(code.len() <= 65536, "compiled covenant exceeds bound");
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, code.clone());
        Ok(code)
    }
    pub fn job_programs(&self, m: &Value) -> Result<Vec<Vec<u8>>> {
        protocol::validate(m)?;
        ensure!(
            m["v"] == 2 && m["net"] == "kaspa-mainnet",
            "only deployed OJ/2 jobs supported"
        );
        ensure!(
            m["pledge"]
                == json!({"profile":PROFILE,"token_id":TOKEN_ID,"decimals":8,"extension":"00".repeat(32)}),
            "job token profile differs"
        );
        ensure!(
            hex::encode(Sha256::digest(JOB))
                == "81b1aa85438a204f9e1c521237b3efd324a85ace0f810bc7f9f712028fb8518f"
                && hex::encode(Sha256::digest(PLEDGE))
                    == "be562ec8ee9d11b26bb951b72bdaf0bbc14a81166a63d47f39f0076309804261",
            "job/pledge source differs"
        );
        let raw = protocol::canonical(m)?;
        let mut h = Sha256::new();
        h.update(b"ORAKEL-JOB\0v2\0");
        h.update(&raw);
        let commitment = h.finalize();
        let key = hex::decode(text(&m["owner"])?)?;
        let t = &m["time"];
        let end = uint(&t["end"])? * 1000;
        let gate = self.compile(
            "oracle_pledge.sil",
            PLEDGE,
            json!([
                byte_arg(&key, true),
                byte_arg(&commitment, true),
                num(end, true),
                byte_arg(&hex::decode(TOKEN_ID)?, true),
                byte_arg(&hex::decode(TEMPLATE)?, true),
                num(1, false),
                num(3885, false),
                byte_arg(&[0; 32], true),
                num(8, false)
            ]),
        )?;
        let job = self.compile(
            "oracle_job.sil",
            JOB,
            json!([
                byte_arg(&key, true),
                byte_arg(&raw, false),
                byte_arg(&commitment, true),
                num(
                    m["sources"].as_array().context("sources required")?.len() as u64,
                    false
                ),
                num(uint(&t["start"])? * 1000, true),
                num(end, true),
                num(uint(&t["step"])? * 1000, false),
                num(end, true),
                byte_arg(&script_hash(&gate), true)
            ]),
        )?;
        Ok(vec![
            job,
            gate.clone(),
            token_program(2100 * 100_000_000, &script_hash(&gate), 3)?,
        ])
    }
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
