// OpenMoHAA's Com_BlockChecksum XORs the four words of the MD4 digest.
// Inputs are already decoded as little-endian 32-bit words.
pub(crate) fn block_checksum(words: impl IntoIterator<Item = u32>) -> u32 {
    let mut state = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut block = [0; 16];
    let mut count = 0u64;
    for word in words {
        block[count as usize % 16] = word;
        count += 1;
        if count.is_multiple_of(16) {
            compress(&mut state, &block);
        }
    }

    let used = count as usize % 16;
    block[used..].fill(0);
    block[used] = 0x80;
    if used >= 14 {
        compress(&mut state, &block);
        block.fill(0);
    }
    let bits = count * 32;
    block[14] = bits as u32;
    block[15] = (bits >> 32) as u32;
    compress(&mut state, &block);
    state.into_iter().reduce(|a, b| a ^ b).unwrap()
}

fn compress(state: &mut [u32; 4], block: &[u32; 16]) {
    const ROUND3_ORDER: [usize; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];
    let [mut a, mut b, mut c, mut d] = *state;
    for (i, &word) in block.iter().enumerate() {
        let f = (b & c) | (!b & d);
        let next = a
            .wrapping_add(f)
            .wrapping_add(word)
            .rotate_left([3, 7, 11, 19][i % 4]);
        [a, b, c, d] = [d, next, b, c];
    }
    for i in 0..16 {
        let g = (b & c) | (b & d) | (c & d);
        let word = block[(i % 4) * 4 + i / 4];
        let next = a
            .wrapping_add(g)
            .wrapping_add(word)
            .wrapping_add(0x5a827999)
            .rotate_left([3, 5, 9, 13][i % 4]);
        [a, b, c, d] = [d, next, b, c];
    }
    for (i, index) in ROUND3_ORDER.into_iter().enumerate() {
        let h = b ^ c ^ d;
        let next = a
            .wrapping_add(h)
            .wrapping_add(block[index])
            .wrapping_add(0x6ed9eba1)
            .rotate_left([3, 9, 11, 15][i % 4]);
        [a, b, c, d] = [d, next, b, c];
    }
    for (slot, word) in state.iter_mut().zip([a, b, c, d]) {
        *slot = slot.wrapping_add(word);
    }
}

#[cfg(test)]
mod tests {
    use super::block_checksum;

    #[test]
    fn matches_rfc_1320_digest_words() {
        let fold = |digest: [u32; 4]| digest[0] ^ digest[1] ^ digest[2] ^ digest[3];
        assert_eq!(
            block_checksum([]),
            fold([0xe0cfd631, 0x31e96ad1, 0xd7593cb7, 0xc089c0e0])
        );
        let long = b"1234567890".repeat(8);
        let words = long
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes);
        assert_eq!(
            block_checksum(words),
            fold([0xdc4d3be3, 0x19f2389c, 0x167b3e9c, 0x3605cc4f])
        );
    }
}
