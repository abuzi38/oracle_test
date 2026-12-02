//! Authorization rules of the pinned node profile.
use super::*;
impl Chain {
    pub fn utxos(&self, programs: &[Vec<u8>], txid: &str) -> Result<Vec<Value>> {
        let scripts: Vec<_> = programs.iter().map(|c| spk(c)).collect();
        let addresses = scripts
            .iter()
            .map(|s| address(s))
            .collect::<Result<Vec<_>>>()?;
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":addresses}))
            .context(RetryableJobValidation)?;
        let rows = response["entries"]
            .as_array()
            .context("UTXO response missing")
            .context(RetryableJobValidation)?;
        if rows.len() > 10000 {
            return Err(anyhow::anyhow!("UTXO response exceeds proof budget")
                .context(RetryableJobValidation));
        }
        let mut result = vec![];
        for (i, s) in scripts.iter().enumerate() {
            let matched: Vec<_> = rows
                .iter()
                .filter(|r| r["outpoint"] == json!({"transactionId":txid,"index":i}))
                .collect();
            if matched.len() > 1 {
                return Err(
                    anyhow::anyhow!("duplicate UTXO proof rows").context(RetryableJobValidation)
                );
            }
            ensure!(matched.len() == 1, "required output spent or missing");
            let u = &matched[0]["utxoEntry"];
            ensure!(
                u["isCoinbase"] == false
                    && u["scriptPublicKey"]
                        == json!({"version":0,"scriptPublicKey":hex::encode(s)}),
                "output script differs"
            );
            let expected = if i == programs.len() - 1 {
                json!(TOKEN_ID)
            } else {
                Value::Null
            };
            ensure!(
                u["covenantId"] == expected,
                "token lineage or gate identity differs"
            );
            result.push(u.clone());
        }
        Ok(result)
    }
    pub fn check_job(&self, record: &Value) -> Result<()> {
        hex32(&record["job_id"])?;
        self.state()?;
        self.utxos(
            &self.contracts.job_programs(&record["manifest"])?,
            text(&record["job_id"])?,
        )?;
        Ok(())
    }
}
