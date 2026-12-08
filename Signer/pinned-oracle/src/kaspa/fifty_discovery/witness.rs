use anyhow::{Result, ensure};

pub(super) fn script_pushes(script: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut out = vec![];
    let mut p = 0;
    while p < script.len() {
        let op = script[p];
        p += 1;
        let n = match op {
            0 => {
                out.push(vec![]);
                continue;
            }
            1..=75 => op as usize,
            76 => {
                ensure!(p < script.len(), "pushdata1");
                let n = script[p] as usize;
                p += 1;
                n
            }
            77 => {
                ensure!(p + 2 <= script.len(), "pushdata2");
                let n = u16::from_le_bytes(script[p..p + 2].try_into()?) as usize;
                p += 2;
                n
            }
            78 => {
                ensure!(p + 4 <= script.len(), "pushdata4");
                let n = u32::from_le_bytes(script[p..p + 4].try_into()?) as usize;
                p += 4;
                n
            }
            79 => {
                out.push(vec![129]);
                continue;
            }
            81..=96 => {
                out.push(vec![op - 80]);
                continue;
            }
            _ => continue,
        };
        ensure!(p + n <= script.len(), "push bounds");
        out.push(script[p..p + n].to_vec());
        p += n;
    }
    Ok(out)
}
pub(super) fn journal_pushes(script: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![];
    for p in script_pushes(script).unwrap_or_default() {
        if p.len() == 6172 {
            out.push(p);
        } else if p.len() > 6172 {
            for p in script_pushes(&p).unwrap_or_default() {
                if p.len() == 6172 {
                    out.push(p);
                }
            }
        }
    }
    out
}
