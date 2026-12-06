//! Connectionless packet encoding. Each packet starts with a fresh NYT tree,
//! a big-endian plain length and least-significant-bit-first code storage.
use crate::HuffError;

const NYT: usize = 256;
const INTERNAL: usize = 257;
const NONE: usize = usize::MAX;

struct Node {
    symbol: usize,
    parent: usize,
    children: [usize; 2],
    weight: usize,
    rank: usize,
}

struct Tree {
    nodes: Vec<Node>,
    // Highest rank first. Equal-weight blocks are contiguous.
    order: Vec<usize>,
    leaves: [usize; 257],
}

impl Tree {
    fn new() -> Self {
        let mut tree = Self {
            nodes: Vec::with_capacity(513),
            order: Vec::with_capacity(513),
            leaves: [NONE; 257],
        };
        tree.leaf(NYT, NONE, 0);
        tree
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.order.clear();
        self.leaves.fill(NONE);
        self.leaf(NYT, NONE, 0);
    }

    fn leaf(&mut self, symbol: usize, parent: usize, weight: usize) -> usize {
        let id = self.nodes.len();
        self.leaves[symbol] = id;
        self.nodes.push(Node {
            symbol,
            parent,
            weight,
            children: [NONE; 2],
            rank: id,
        });
        self.order.push(id);
        id
    }

    fn swap_ranks(&mut self, a: usize, b: usize) {
        let (i, j) = (self.nodes[a].rank, self.nodes[b].rank);
        self.order.swap(i, j);
        self.nodes[a].rank = j;
        self.nodes[b].rank = i;
    }

    fn increment(&mut self, id: usize) {
        if id == NONE {
            return;
        }
        let node = &self.nodes[id];
        let first = self.order[..node.rank]
            .partition_point(|&other| self.nodes[other].weight > node.weight);
        let leader = self.order[first];
        if leader != id {
            let (p, q) = (self.nodes[id].parent, self.nodes[leader].parent);
            if p != leader {
                let i = usize::from(self.nodes[p].children[1] == id);
                let j = usize::from(self.nodes[q].children[1] == leader);
                self.nodes[p].children[i] = leader;
                self.nodes[q].children[j] = id;
                self.nodes[id].parent = q;
                self.nodes[leader].parent = p;
            }
            self.swap_ranks(id, leader);
        }
        self.nodes[id].weight += 1;
        let parent = self.nodes[id].parent;
        self.increment(parent);
        if parent != NONE && self.nodes[parent].rank == self.nodes[id].rank + 1 {
            self.swap_ranks(id, parent);
        }
    }

    fn observe(&mut self, byte: u8) {
        let symbol = usize::from(byte);
        let id = self.leaves[symbol];
        if id != NONE {
            self.increment(id);
            return;
        }
        let branch = self.leaves[NYT];
        let right = self.leaf(symbol, branch, 1);
        let left = self.leaf(NYT, branch, 0);
        self.nodes[branch].symbol = INTERNAL;
        self.nodes[branch].weight = 1;
        self.nodes[branch].children = [left, right];
        self.increment(self.nodes[branch].parent);
    }

    fn write_path(&self, id: usize, wire: &mut Vec<u8>, bit: &mut usize) {
        let parent = self.nodes[id].parent;
        if parent != NONE {
            self.write_path(parent, wire, bit);
            put_bit(wire, bit, u8::from(self.nodes[parent].children[1] == id));
        }
    }
}

fn put_bit(wire: &mut Vec<u8>, at: &mut usize, value: u8) {
    if (*at).is_multiple_of(8) {
        wire.push(0);
    }
    wire[*at / 8] |= value << (*at % 8);
    *at += 1;
}

fn get_bit(wire: &[u8], at: &mut usize) -> Result<usize, HuffError> {
    let byte = wire.get(*at / 8).ok_or(HuffError::TruncatedInput)?;
    let value = (byte >> (*at % 8)) & 1;
    *at += 1;
    Ok(usize::from(value))
}

thread_local! {
    static TREE: std::cell::RefCell<Tree> = std::cell::RefCell::new(Tree::new());
}

/// Encode one packet body including the legacy byte-aligned padding.
pub fn encode(plain: &[u8]) -> Result<Vec<u8>, HuffError> {
    let count = u16::try_from(plain.len()).map_err(|_| HuffError::OutputTooSmall)?;
    let mut wire = count.to_be_bytes().to_vec();
    let mut bit = 16;
    TREE.with_borrow_mut(|tree| {
        tree.reset();
        for &byte in plain {
            let leaf = tree.leaves[usize::from(byte)];
            if leaf == NONE {
                tree.write_path(tree.leaves[NYT], &mut wire, &mut bit);
                for shift in (0..8).rev() {
                    put_bit(&mut wire, &mut bit, (byte >> shift) & 1);
                }
            } else {
                tree.write_path(leaf, &mut wire, &mut bit);
            }
            tree.observe(byte);
        }
    });
    if bit % 8 == 0 {
        wire.push(0);
    }
    Ok(wire)
}

/// Decode the declared number of symbols, checking capacity before allocation.
/// Legacy encoders may leave arbitrary unused padding after the last symbol.
pub fn decode(wire: &[u8], capacity: usize) -> Result<Vec<u8>, HuffError> {
    let header = wire.first_chunk::<2>().ok_or(HuffError::TruncatedInput)?;
    let count = usize::from(u16::from_be_bytes(*header));
    if count > capacity {
        return Err(HuffError::OutputTooSmall);
    }
    let mut plain = Vec::with_capacity(count);
    let mut bit = 16;
    TREE.with_borrow_mut(|tree| -> Result<(), HuffError> {
        tree.reset();
        for _ in 0..count {
            let mut id = 0;
            while tree.nodes[id].symbol == INTERNAL {
                id = tree.nodes[id].children[get_bit(wire, &mut bit)?];
            }
            let mut symbol = tree.nodes[id].symbol;
            if symbol == NYT {
                symbol = 0;
                for _ in 0..8 {
                    symbol = (symbol << 1) | get_bit(wire, &mut bit)?;
                }
                if tree.leaves[symbol] != NONE {
                    return Err(HuffError::InvalidCode);
                }
            }
            plain.push(symbol as u8);
            tree.observe(symbol as u8);
        }
        Ok(())
    })?;
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_extent_budget_and_first_use_literals() {
        for short in [&[][..], &[0], &[0, 1], &[0, 2, 0]] {
            assert_eq!(decode(short, 16), Err(HuffError::TruncatedInput));
        }
        assert_eq!(decode(&[0, 2, 0, 0, 0], 2), Err(HuffError::InvalidCode));
        assert_eq!(decode(&[0, 2, 0, 1], 1), Err(HuffError::OutputTooSmall));
        assert_eq!(encode(&vec![0; 65536]), Err(HuffError::OutputTooSmall));
        let input = vec![13; 65535];
        assert_eq!(decode(&encode(&input).unwrap(), input.len()), Ok(input));
    }
}
