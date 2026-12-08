//! Operator-controlled discovery resource budgets. Defaults preserve preview.1 behavior.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanLimits {
    pub max_anchors_per_scan: usize,
    pub bootstrap_depth: usize,
    pub max_reorg_anchors: usize,
    pub max_block_bytes: usize,
    pub max_scan_bytes: usize,
    pub max_cache_bytes: usize,
    pub max_response_bytes: usize,
    pub max_merge_blocks: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_anchors_per_scan: 32,
            bootstrap_depth: 64,
            max_reorg_anchors: 128,
            max_block_bytes: 8 * 1024 * 1024,
            max_scan_bytes: 8 * 1024 * 1024,
            max_cache_bytes: 16 * 1024 * 1024,
            max_response_bytes: 8 * 1024 * 1024,
            max_merge_blocks: 4096,
        }
    }
}

impl ScanLimits {
    pub fn validate(&self) -> Result<()> {
        let journal = crate::storage::MAX_SCAN_HISTORY_ANCHORS;
        ensure!(
            (1..=journal).contains(&self.max_anchors_per_scan),
            "scan anchor budget exceeds recovery journal"
        );
        ensure!(
            (1..=journal).contains(&self.bootstrap_depth),
            "invalid bootstrap depth"
        );
        ensure!(
            (1..journal).contains(&self.max_reorg_anchors),
            "reorg budget must retain a journal ancestor"
        );
        ensure!(
            self.max_block_bytes > 0
                && self.max_scan_bytes > 0
                && self.max_response_bytes > 0
                && self.max_merge_blocks > 0,
            "discovery budgets must be positive"
        );
        ensure!(
            self.max_cache_bytes >= self.max_block_bytes,
            "cache must hold one complete block"
        );
        ensure!(
            self.max_cache_bytes <= isize::MAX as usize
                && self.max_scan_bytes <= isize::MAX as usize
                && self.max_response_bytes <= isize::MAX as usize,
            "discovery byte budget overflow"
        );
        Ok(())
    }
}
