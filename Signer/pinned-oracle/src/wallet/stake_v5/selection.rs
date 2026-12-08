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
