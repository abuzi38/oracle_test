//! Combine ordinary wallet funding before mass calculation and signatures.
//! Protected actor indexes and every real financial outpoint remain unchanged.
use super::*;

fn aggregate(primary: &FundingInput, extra: &[FundingInput]) -> Result<FundingInput> {
    let mut total = primary.utxo.amount;
    let mut seen = HashSet::from([primary.outpoint]);
    ensure!(primary.fee > 0, "positive funding fee required");
    for cell in std::iter::once(primary).chain(extra) {
        ensure!(
            cell.utxo.covenant_id.is_none()
                && !cell.utxo.is_coinbase
                && cell.utxo.amount > 0
                && cell.utxo.script_public_key == primary.change_script
                && cell.change_script == primary.change_script,
            "funding must be ordinary positive inputs of the same wallet"
        );
    }
    for cell in extra {
        ensure!(
            cell.fee == 0,
            "additional funding must not carry a second fee"
        );
        ensure!(seen.insert(cell.outpoint), "duplicate funding input");
        total = total
            .checked_add(cell.utxo.amount)
            .context("funding overflow")?;
    }
    let mut combined = primary.clone();
    combined.utxo.amount = total;
    Ok(combined)
}

fn expand(
    mut prepared: PreparedTransaction,
    primary: &FundingInput,
    extra: &[FundingInput],
) -> Result<PreparedTransaction> {
    let index = prepared
        .transaction
        .inputs
        .iter()
        .position(|input| input.previous_outpoint == primary.outpoint)
        .context("primary funding missing")?;
    ensure!(
        prepared.signature_slots.contains(&index),
        "funding signature missing"
    );
    prepared.entries[index] = primary.utxo.clone();
    let mut points: HashSet<_> = prepared
        .transaction
        .inputs
        .iter()
        .map(|input| input.previous_outpoint)
        .collect();
    for cell in extra {
        ensure!(
            points.insert(cell.outpoint),
            "funding overlaps a protected input"
        );
        let index = prepared.transaction.inputs.len();
        prepared
            .transaction
            .inputs
            .push(kaspa_consensus_core::tx::TransactionInput::new(
                cell.outpoint,
                vec![0u8; 66],
                0,
                0,
            ));
        prepared.entries.push(cell.utxo.clone());
        prepared.signature_slots.push(index);
        prepared.budgets.push(16);
    }
    let input = prepared
        .entries
        .iter()
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.amount))
        .context("funding input overflow")?;
    let output = prepared
        .transaction
        .outputs
        .iter()
        .try_fold(0u64, |sum, out| sum.checked_add(out.value))
        .context("funding output overflow")?;
    ensure!(
        input.checked_sub(output) == Some(primary.fee),
        "funding conservation differs"
    );
    prepared.transaction.finalize();
    Ok(prepared)
}

impl FiftyAdapter {
    pub fn prepare_anchor_reclaim_funded(
        &self,
        r: &crate::fifty_v2::AnchorReclaimRequest,
        extra: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        let mut combined = r.clone();
        combined.funding = aggregate(&r.funding, extra)?;
        expand(
            crate::fifty_v2::prepare_anchor_reclaim(self, &combined)?,
            &r.funding,
            extra,
        )
    }
    pub fn prepare_admission_funded(
        &self,
        r: &AdmissionRequest,
        extra: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        let mut combined = r.clone();
        combined.funding = aggregate(&r.funding, extra)?;
        expand(self.prepare_admission(&combined)?, &r.funding, extra)
    }
    pub fn prepare_receipt_funded(
        &self,
        r: &ReceiptRequest,
        extra: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        let mut combined = r.clone();
        combined.funding = aggregate(&r.funding, extra)?;
        expand(self.prepare_receipt(&combined)?, &r.funding, extra)
    }
    pub fn prepare_activation_funded(
        &self,
        r: &ActivationRequest,
        extra: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        let mut combined = r.clone();
        combined.funding = aggregate(&r.funding, extra)?;
        expand(self.prepare_activation(&combined)?, &r.funding, extra)
    }
    pub fn prepare_genesis_funded(
        &self,
        r: &GenesisRequest,
        extra: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        self.prepare_genesis_inputs(r, &[], extra)
    }
    pub fn prepare_genesis_inputs(
        &self,
        r: &GenesisRequest,
        tokens: &[ChainCell],
        funding: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        let mut combined = r.clone();
        combined.funding = aggregate(&r.funding, funding)?;
        expand(
            self.prepare_genesis_merged(&combined, tokens)?,
            &r.funding,
            funding,
        )
    }
    pub fn prepare_finalize_funded(
        &self,
        r: &FinalizeRequest,
        extra: &[FundingInput],
    ) -> Result<PreparedTransaction> {
        let mut combined = r.clone();
        combined.funding = aggregate(&r.funding, extra)?;
        expand(self.prepare_finalize(&combined)?, &r.funding, extra)
    }
}
