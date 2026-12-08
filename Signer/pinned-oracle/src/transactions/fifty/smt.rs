use super::*;
use std::collections::HashMap;
fn branch(left: [u8; 32], right: [u8; 32]) -> [u8; 32] {
    let mut b = vec![2];
    b.extend(left);
    b.extend(right);
    hash(b)
}
pub(super) fn record_leaf(context: &[u8; 32], record: &[u8]) -> [u8; 32] {
    let mut b = vec![1];
    b.extend(context);
    b.extend(record);
    hash(b)
}
#[derive(Clone)]
pub(super) struct NodeTree {
    nodes: HashMap<(usize, [u8; 32]), [u8; 32]>,
    empty: Vec<[u8; 32]>,
}
impl NodeTree {
    pub(super) fn new() -> Self {
        let mut empty = vec![hash([0])];
        for i in 0..256 {
            empty.push(branch(empty[i], empty[i]));
        }
        Self {
            nodes: HashMap::new(),
            empty,
        }
    }
    pub(super) fn root(&self) -> [u8; 32] {
        *self.nodes.get(&(256, [0; 32])).unwrap_or(&self.empty[256])
    }
    pub(super) fn proof(&self, key: [u8; 32]) -> Vec<u8> {
        let mut pos = key;
        let mut proof = Vec::with_capacity(8192);
        for level in 0..256 {
            let byte = 31 - level / 8;
            let mask = 1u8 << (level % 8);
            let mut sib = pos;
            sib[byte] ^= mask;
            proof.extend(self.nodes.get(&(level, sib)).unwrap_or(&self.empty[level]));
            pos[byte] &= !mask;
        }
        proof
    }
    pub(super) fn insert(&mut self, key: [u8; 32], leaf: [u8; 32]) {
        let proof = self.proof(key);
        let mut pos = key;
        let mut current = leaf;
        self.nodes.insert((0, pos), current);
        for level in 0..256 {
            let sibling = proof[level * 32..(level + 1) * 32].try_into().unwrap();
            let byte = 31 - level / 8;
            let mask = 1u8 << (level % 8);
            current = if pos[byte] & mask == 0 {
                branch(current, sibling)
            } else {
                branch(sibling, current)
            };
            pos[byte] &= !mask;
            self.nodes.insert((level + 1, pos), current);
        }
    }
}
