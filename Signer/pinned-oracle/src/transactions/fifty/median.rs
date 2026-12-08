//! Weighted lower median specified by the pinned Fifty contract profile.
use super::STAKE_ATOMS;
use crate::{sources::validate_decimal, transactions::encoding::decode_i64 as read};
use anyhow::{Context, Result, bail, ensure};

fn compare(a: &[u8; 41], b: &[u8; 41]) -> std::cmp::Ordering {
    let sign = |v: &[u8; 41]| if v[0] == 2 { -1 } else { v[0] as i64 };
    let sa = sign(a);
    let sb = sign(b);
    if sa != sb {
        return sa.cmp(&sb);
    }
    if sa == 0 {
        return std::cmp::Ordering::Equal;
    }
    let mut order = read(&a[1..9]).unwrap().cmp(&read(&b[1..9]).unwrap());
    for i in 0..4 {
        order = order.then(
            read(&a[9 + i * 8..17 + i * 8])
                .unwrap()
                .cmp(&read(&b[9 + i * 8..17 + i * 8]).unwrap()),
        );
    }
    if sa < 0 { order.reverse() } else { order }
}
pub(super) fn median(records: &[Vec<u8>]) -> Result<[u8; 41]> {
    ensure!(
        !records.is_empty() && records.len() <= 50,
        "median record count"
    );
    let mut rows = Vec::new();
    for r in records {
        ensure!(r.len() == 121, "record width");
        let v: [u8; 41] = r[80..121].try_into()?;
        validate_decimal(&v)?;
        let w = read(&r[64..72])? / STAKE_ATOMS;
        ensure!(w > 0, "positive median weight");
        rows.push((v, w));
    }
    rows.sort_by(|a, b| compare(&a.0, &b.0));
    let total = rows
        .iter()
        .try_fold(0i64, |sum, r| sum.checked_add(r.1))
        .context("weight overflow")?;
    let rank = total / 2 + total % 2;
    let mut sum = 0;
    for (v, w) in rows {
        sum += w;
        if sum >= rank {
            return Ok(v);
        }
    }
    bail!("median missing")
}
