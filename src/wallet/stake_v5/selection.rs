//! Select the fewest KCC inputs without overflowing the contract's signed sum.
use crate::config::uint;
use anyhow::{Result, ensure};
use serde_json::Value;

pub(super) fn tokens(
    cells: &[Value],
    amount: u64,
    maximum: u64,
    slots: usize,
) -> Result<Option<Vec<Value>>> {
    ensure!((1..=3).contains(&slots), "unsupported token input limit");
    ensure!(
        amount > 0 && amount <= maximum,
        "stake quantity exceeds token capacity"
    );
    let mut ranked = cells
        .iter()
        .filter(|cell| cell["asset"] == "soluni504e")
        .map(|cell| Ok((uint(&cell["amount_raw"])? as u128, cell)))
        .collect::<Result<Vec<_>>>()?;
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0).then_with(|| {
            a.1["outpoint"]
                .to_string()
                .cmp(&b.1["outpoint"].to_string())
        })
    });
    let minimum = amount as u128;
    let maximum = maximum as u128;
    ranked.retain(|(n, _)| *n <= maximum);
    if ranked
        .iter()
        .rev()
        .take(slots)
        .map(|(n, _)| *n)
        .sum::<u128>()
        < minimum
    {
        return Ok(None);
    }
    if let Some((_, cell)) = ranked.iter().find(|(n, _)| *n >= minimum && *n <= maximum) {
        return Ok(Some(vec![(*cell).clone()]));
    }
    let pair = |start: usize, base: u128| {
        let mut left = start;
        let mut right = ranked.len().saturating_sub(1);
        while left < right {
            let sum = base + ranked[left].0 + ranked[right].0;
            if sum < minimum {
                left += 1;
            } else if sum > maximum {
                right -= 1;
            } else {
                return Some((left, right));
            }
        }
        None
    };
    if slots >= 2
        && let Some((left, right)) = pair(0, 0)
    {
        return Ok(Some(vec![ranked[left].1.clone(), ranked[right].1.clone()]));
    }
    if slots == 3 {
        for first in 0..ranked.len().saturating_sub(2) {
            if let Some((left, right)) = pair(first + 1, ranked[first].0) {
                return Ok(Some(vec![
                    ranked[first].1.clone(),
                    ranked[left].1.clone(),
                    ranked[right].1.clone(),
                ]));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn cells(amounts: &[u64]) -> Vec<Value> {
        amounts.iter().enumerate().map(|(index, n)| json!({"asset":"soluni504e","amount_raw":n.to_string(),"outpoint":{"index":index}})).collect()
    }
    #[test]
    fn selects_valid_pair_instead_of_overflowing_largest_inputs() -> Result<()> {
        let selected = tokens(
            &cells(&[
                4_700_000_000_000_000_000,
                4_600_000_000_000_000_000,
                1_000_000_000_000_000_000,
            ]),
            4_800_000_000_000_000_000,
            i64::MAX as u64,
            3,
        )?
        .unwrap();
        assert_eq!(selected.len(), 2);
        let sum: u64 = selected
            .iter()
            .map(|c| uint(&c["amount_raw"]).unwrap())
            .sum();
        assert!((4_800_000_000_000_000_000..=i64::MAX as u64).contains(&sum));
        Ok(())
    }
    #[test]
    fn respects_remaining_topup_capacity_and_fewest_inputs() -> Result<()> {
        assert_eq!(
            tokens(&cells(&[900, 600, 300]), 700, 950, 2)?
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            tokens(&cells(&[650, 600, 300]), 700, 950, 2)?
                .unwrap()
                .len(),
            2
        );
        assert!(tokens(&cells(&[650, 600]), 700, 950, 2)?.is_none());
        assert!(tokens(&cells(&[650]), 951, 950, 2).is_err());
        Ok(())
    }
    #[test]
    fn requires_three_slots_for_three_fragments_without_reusing_an_input() -> Result<()> {
        let pieces = cells(&[2000, 2500, 2500]);
        assert!(tokens(&pieces, 7000, i64::MAX as u64, 2)?.is_none());
        assert_eq!(tokens(&pieces, 7000, i64::MAX as u64, 3)?.unwrap().len(), 3);
        assert!(tokens(&cells(&[2000, 2000, 2000, 2000]), 7000, i64::MAX as u64, 3)?.is_none());
        assert!(tokens(&cells(&[4000]), 7000, i64::MAX as u64, 3)?.is_none());
        Ok(())
    }
}
