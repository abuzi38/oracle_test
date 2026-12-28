//! One-shot, bounded Unix-socket transport to the isolated wallet Signer.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const MAX_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct AcceptedProof {
    pub txid: String,
    pub accepting_block: String,
    pub fee_sompi: u64,
}

#[derive(Debug, Clone)]
pub enum SignerResponse {
    Accepted(AcceptedProof),
    /// The Signer bound this exact ID to a failure before submitTransaction.
    NotSubmitted {
        txid: String,
        message: String,
    },
    /// The RPC peer rejected the exact submission. This is not a global
    /// non-acceptance proof and cannot release a durable send intent.
    NodeRejected {
        message: String,
    },
    Failed {
        code: String,
        message: String,
    },
}

pub struct SignerClient {
    socket_path: PathBuf,
    timeout: Duration,
    max_bytes: usize,
}

impl SignerClient {
    pub fn new(socket_path: PathBuf, timeout: Duration, max_bytes: usize) -> Result<Self> {
        ensure!(
            socket_path.is_absolute(),
            "Signer socket path must be absolute"
        );
        ensure!(
            !timeout.is_zero() && timeout <= MAX_TIMEOUT,
            "invalid Signer timeout"
        );
        ensure!(
            max_bytes > 0 && max_bytes <= 4 * 1024 * 1024,
            "invalid Signer frame limit"
        );
        Ok(Self {
            socket_path,
            timeout,
            max_bytes,
        })
    }

    /// Performs exactly one request. Transport failures are never retried here.
    pub fn submit_oracle(&self, request: &Value, expected_txid: &str) -> Result<SignerResponse> {
        ensure!(
            hex32(expected_txid),
            "invalid expected Oracle transaction ID"
        );
        ensure!(
            request["operation"] == "submit_oracle",
            "Signer operation must be submit_oracle"
        );
        ensure!(
            request["action"].is_string() && request["profile"].is_string(),
            "Oracle action and profile required"
        );
        let reply = self.exchange(request)?;
        parse_reply(&reply, expected_txid)
    }

    pub fn identity(&self, expected_public_key: &str) -> Result<()> {
        ensure!(hex32(expected_public_key), "invalid expected wallet key");
        let reply = self.exchange(&serde_json::json!({"operation":"identity"}))?;
        let value: Value = serde_json::from_slice(&reply)?;
        ensure!(value["ok"] == true, "Signer identity request failed");
        ensure!(
            value["result"]["network"] == "kaspa-mainnet",
            "Signer network differs"
        );
        ensure!(
            value["result"]["public_key_hex"] == expected_public_key,
            "Signer wallet identity differs"
        );
        ensure!(
            value["result"]["address"]
                .as_str()
                .is_some_and(|s| s.starts_with("kaspa:")),
            "Signer wallet address missing"
        );
        Ok(())
    }

    pub(crate) fn quote_return(&self, request: &Value) -> Result<(String, u64)> {
        let reply =
            self.exchange(&serde_json::json!({"operation":"receipt_quote","request":request}))?;
        let v: Value = serde_json::from_slice(&reply)?;
        ensure!(
            v["ok"] == true && v["result"]["broadcast"] == false,
            "receipt quote declined"
        );
        let id = v["result"]["txid"]
            .as_str()
            .context("missing receipt quote ID")?;
        ensure!(hex32(id), "invalid receipt quote");
        Ok((
            id.into(),
            v["result"]["fee_sompi"]
                .as_str()
                .context("missing fee")?
                .parse()?,
        ))
    }

    pub(crate) fn submit_return(
        &self,
        request: &Value,
        id: &str,
        fee: u64,
    ) -> Result<AcceptedProof> {
        let reply=self.exchange(&serde_json::json!({"operation":"receipt_return","request":request,"quoted_txid":id,"quoted_fee":fee.to_string()}))?;
        let SignerResponse::Accepted(proof) = parse_reply(&reply, id)? else {
            anyhow::bail!("receipt result unresolved")
        };
        ensure!(proof.fee_sompi == fee, "receipt fee differs");
        Ok(proof)
    }

    fn exchange(&self, request: &Value) -> Result<Vec<u8>> {
        let mut frame = serde_json::to_vec(request)?;
        frame.push(b'\n');
        ensure!(
            frame.len() <= self.max_bytes,
            "Signer request exceeds frame limit"
        );
        let deadline = Instant::now() + self.timeout;
        let socket =
            Socket::new(Domain::UNIX, Type::STREAM, None).context("creating Signer Unix socket")?;
        socket
            .connect_timeout(&SockAddr::unix(&self.socket_path)?, self.timeout)
            .context("connecting to Signer Unix socket")?;
        let mut stream: UnixStream = socket.into();
        stream.set_nonblocking(true)?;
        write_until(&mut stream, &frame, deadline)?;
        let reply = read_line_until(&mut stream, self.max_bytes, deadline)?;
        Ok(reply)
    }
}

fn write_until(stream: &mut UnixStream, data: &[u8], deadline: Instant) -> Result<()> {
    let mut written = 0;
    while written < data.len() {
        ensure_time(deadline)?;
        match stream.write(&data[written..]) {
            Ok(0) => anyhow::bail!("Signer socket closed during request"),
            Ok(n) => written += n,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => wait_briefly(deadline)?,
            Err(error) => return Err(error).context("Signer request write failed"),
        }
    }
    Ok(())
}

fn read_line_until(
    stream: &mut UnixStream,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut reply = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        ensure_time(deadline)?;
        let remaining = max_bytes + 1 - reply.len();
        let size = remaining.min(chunk.len());
        match stream.read(&mut chunk[..size]) {
            Ok(0) => anyhow::bail!("Signer reply ended without a complete frame"),
            Ok(n) => {
                if let Some(position) = chunk[..n].iter().position(|byte| *byte == b'\n') {
                    reply.extend_from_slice(&chunk[..=position]);
                    ensure!(reply.len() <= max_bytes, "Signer reply exceeds frame limit");
                    return Ok(reply);
                }
                reply.extend_from_slice(&chunk[..n]);
                ensure!(reply.len() <= max_bytes, "Signer reply exceeds frame limit");
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => wait_briefly(deadline)?,
            Err(error) => return Err(error).context("Signer reply read failed"),
        }
    }
}

fn parse_reply(data: &[u8], expected_txid: &str) -> Result<SignerResponse> {
    ensure!(
        data.last() == Some(&b'\n'),
        "Signer reply is not newline terminated"
    );
    let reply: Value = serde_json::from_slice(data)?;
    match reply["ok"].as_bool() {
        Some(true) => {
            let result = &reply["result"];
            let txid = result["txid"]
                .as_str()
                .context("Signer transaction ID missing")?;
            let accepting_block = result["accepting_block"]
                .as_str()
                .context("Signer accepting block missing")?;
            let fee_sompi = result["fee_sompi"]
                .as_str()
                .context("Signer fee missing")?
                .parse::<u64>()?;
            ensure!(
                txid == expected_txid,
                "Signer transaction ID differs from durable intent"
            );
            ensure!(hex32(accepting_block), "Signer accepting block is invalid");
            Ok(SignerResponse::Accepted(AcceptedProof {
                txid: txid.into(),
                accepting_block: accepting_block.into(),
                fee_sompi,
            }))
        }
        Some(false) => {
            let code = reply["error"]["code"]
                .as_str()
                .context("Signer error code missing")?;
            let message = reply["error"]["message"]
                .as_str()
                .context("Signer error message missing")?;
            ensure!(
                !code.is_empty() && code.len() <= 64 && message.len() <= 1024,
                "Signer error fields invalid"
            );
            if code == "not_submitted" {
                let txid = reply["error"]["txid"]
                    .as_str()
                    .context("Signer non-submission transaction ID missing")?;
                ensure!(
                    txid == expected_txid,
                    "Signer non-submission transaction ID differs from durable intent"
                );
                Ok(SignerResponse::NotSubmitted {
                    txid: txid.into(),
                    message: message.into(),
                })
            } else if code == "node_rejected" {
                Ok(SignerResponse::NodeRejected {
                    message: message.into(),
                })
            } else {
                Ok(SignerResponse::Failed {
                    code: code.into(),
                    message: message.into(),
                })
            }
        }
        None => anyhow::bail!("Signer reply has no outcome"),
    }
}

fn ensure_time(deadline: Instant) -> Result<()> {
    ensure!(Instant::now() < deadline, "Signer request deadline elapsed");
    Ok(())
}

fn wait_briefly(deadline: Instant) -> Result<()> {
    ensure_time(deadline)?;
    thread::sleep(Duration::from_millis(2).min(deadline.saturating_duration_since(Instant::now())));
    Ok(())
}

fn hex32(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_rejection_is_distinct_from_technical_failure() {
        let txid = "ab".repeat(32);
        let rejected = parse_reply(
            b"{\"ok\":false,\"error\":{\"code\":\"node_rejected\",\"message\":\"peer rejected exact submission\"}}\n",
            &txid,
        )
        .unwrap();
        assert!(matches!(
            rejected,
            SignerResponse::NodeRejected { message } if message == "peer rejected exact submission"
        ));

        let technical = parse_reply(
            b"{\"ok\":false,\"error\":{\"code\":\"technical_error\",\"message\":\"observation deadline elapsed\"}}\n",
            &txid,
        )
        .unwrap();
        assert!(matches!(
            technical,
            SignerResponse::Failed { code, message }
                if code == "technical_error" && message == "observation deadline elapsed"
        ));
    }

    #[test]
    fn non_submission_requires_exact_durable_transaction_id() {
        let txid = "ab".repeat(32);
        let response = format!(
            "{{\"ok\":false,\"error\":{{\"code\":\"not_submitted\",\"txid\":\"{txid}\",\"message\":\"preflight failed\"}}}}\n"
        );
        assert!(matches!(
            parse_reply(response.as_bytes(), &txid).unwrap(),
            SignerResponse::NotSubmitted { txid: found, message }
                if found == txid && message == "preflight failed"
        ));
        assert!(parse_reply(response.as_bytes(), &"cd".repeat(32)).is_err());
    }
}
