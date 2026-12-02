//! Deterministic sparse paid set, using the pinned contract bit ordering.
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub type Hash = [u8; 32];
pub const PROOF_BYTES: usize = 256 * 32;
pub const CLAIM_DOMAIN: &[u8] = b"ORAKEL-JOB-PAYMENT\0v1\0";

pub fn hash(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}
pub fn claim_key(network: &Hash, job: &Hash, node: &[u8]) -> Hash {
    assert_eq!(node.len(), 32);
    let mut bytes = CLAIM_DOMAIN.to_vec();
    bytes.extend_from_slice(network);
    bytes.extend_from_slice(job);
    bytes.extend_from_slice(node);
    hash(&bytes)
}
fn branch(left: &Hash, right: &Hash) -> Hash {
    let mut bytes = [0u8; 65];
    bytes[0] = 2;
    bytes[1..33].copy_from_slice(left);
    bytes[33..].copy_from_slice(right);
    hash(&bytes)
}
fn bit(key: &Hash, depth: usize) -> bool {
    key[depth / 8] & (1 << (7 - depth % 8)) != 0
}
fn set_bit(mut key: Hash, depth: usize, value: bool) -> Hash {
    let mask = 1 << (7 - depth % 8);
    if value {
        key[depth / 8] |= mask;
    } else {
        key[depth / 8] &= !mask;
    }
    key
}
#[derive(Clone)]
pub struct Tree {
    levels: Vec<BTreeMap<Hash, Hash>>,
    defaults: Vec<Hash>,
}
impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}
impl Tree {
    pub fn new() -> Self {
        let mut defaults = vec![hash(&[0])];
        for height in 0..256 {
            defaults.push(branch(&defaults[height], &defaults[height]));
        }
        Self {
            levels: vec![BTreeMap::new(); 257],
            defaults,
        }
    }
    pub fn root(&self) -> Hash {
        self.levels[256]
            .get(&[0; 32])
            .copied()
            .unwrap_or(self.defaults[256])
    }
    pub fn proof(&self, key: Hash) -> Vec<u8> {
        let mut prefix = key;
        let mut proof = Vec::with_capacity(PROOF_BYTES);
        for height in 0..256 {
            let depth = 255 - height;
            let sibling = set_bit(prefix, depth, !bit(&prefix, depth));
            proof.extend_from_slice(
                self.levels[height]
                    .get(&sibling)
                    .unwrap_or(&self.defaults[height]),
            );
            prefix = set_bit(prefix, depth, false);
        }
        proof
    }
    pub fn insert(&mut self, key: Hash) {
        self.levels[0].insert(key, hash(&[1]));
        let mut prefix = key;
        for height in 0..256 {
            let depth = 255 - height;
            let parent = set_bit(prefix, depth, false);
            let right_key = set_bit(parent, depth, true);
            let left = self.levels[height]
                .get(&parent)
                .unwrap_or(&self.defaults[height]);
            let right = self.levels[height]
                .get(&right_key)
                .unwrap_or(&self.defaults[height]);
            let value = branch(left, right);
            self.levels[height + 1].insert(parent, value);
            prefix = parent;
        }
    }
}
pub fn root_from_proof(key: Hash, paid: bool, proof: &[u8]) -> Option<Hash> {
    if proof.len() != PROOF_BYTES {
        return None;
    }
    let mut value = hash(&[u8::from(paid)]);
    for (height, sibling) in proof.chunks_exact(32).enumerate() {
        let sibling: Hash = sibling.try_into().ok()?;
        value = if bit(&key, 255 - height) {
            branch(&sibling, &value)
        } else {
            branch(&value, &sibling)
        };
    }
    Some(value)
}
#[test]
fn sparse_reference_checks_updates_and_all_key_bits() {
    let mut tree = Tree::new();
    let initial = tree.root();
    for key in [[0; 32], [255; 32], hash(b"node-three")] {
        let proof = tree.proof(key);
        assert_eq!(root_from_proof(key, false, &proof), Some(tree.root()));
        let expected = root_from_proof(key, true, &proof).unwrap();
        tree.insert(key);
        assert_eq!(tree.root(), expected);
        assert_ne!(
            root_from_proof(key, false, &tree.proof(key)),
            Some(tree.root())
        );
        let unchanged = tree.root();
        tree.insert(key);
        assert_eq!(tree.root(), unchanged);
    }
    assert_ne!(initial, tree.root());
    assert!(root_from_proof([0; 32], false, &[0; 32]).is_none());
}
#[test]
fn sparse_reference_is_order_independent_and_domain_bound() {
    let network = hash(b"kaspa-mainnet");
    let job = hash(b"job");
    let first = claim_key(&network, &job, &[1; 32]);
    let second = claim_key(&network, &job, &[2; 32]);
    assert_ne!(first, second);
    assert_ne!(first, claim_key(&hash(b"other-network"), &job, &[1; 32]));
    assert_ne!(first, claim_key(&network, &hash(b"other-job"), &[1; 32]));
    let mut left = Tree::new();
    let mut right = Tree::new();
    left.insert(first);
    left.insert(second);
    right.insert(second);
    right.insert(first);
    assert_eq!(left.root(), right.root());
    let mut bad = left.proof(first);
    bad[4096] ^= 1;
    assert_ne!(root_from_proof(first, true, &bad), Some(left.root()));
}
