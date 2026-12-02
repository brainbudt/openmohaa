use super::*;

#[test]
fn golden_blocks_and_size_boundaries() {
    let mut dst = [0; 80];
    for n in 0..=17 {
        let src = vec![9; n];
        let written = Lz77::compress_fresh(&src, &mut dst).unwrap();
        let expected = if n == 0 {
            vec![]
        } else {
            [&[17 + n as u8][..], &src, &END].concat()
        };
        assert_eq!(&dst[..written], expected);
    }
    let mut expected = vec![1, 0, 0, 0, 0, 44, 12, 0];
    expected.extend(END);
    assert_eq!(Lz77::compress_fresh(&[0; 18], &mut dst[..11]), Ok(11));
    assert_eq!(&dst[..11], expected);
    for cap in 0..11 {
        assert_eq!(
            Lz77::compress_fresh(&[0; 18], &mut dst[..cap]),
            Err(Lz77Error::OutputTooSmall)
        );
    }
    let n = 256 * 1024;
    let mut packed = vec![0; 2048];
    let len = Lz77::compress_fresh(&vec![0; n], &mut packed).unwrap();
    assert_eq!(len, 1039);
    let mut raw = vec![1; n];
    assert_eq!(decompress(&packed[..len], &mut raw), Ok(n));
    assert!(raw.iter().all(|&x| x == 0));
    assert_eq!(
        decompress(&packed[..len], &mut raw[1..]),
        Err(Lz77Error::OutputTooSmall)
    );
}

#[test]
fn reset_and_transactional_failure() {
    let mut codec = Lz77::new();
    let src: Vec<_> = (0..4000).map(|x| (x * 29 % 211) as u8).collect();
    let mut dst = vec![0; 6000];
    let first = codec.compress(&src, &mut dst).unwrap();
    let expected = dst[..first].to_vec();
    let saved = codec.dictionary.clone();
    let mut other = src.clone();
    other.reverse();
    assert_eq!(
        codec.compress(&other, &mut dst[..6]),
        Err(Lz77Error::OutputTooSmall)
    );
    assert_eq!(codec.dictionary[..], saved[..]);
    let mut control = Lz77 { dictionary: saved };
    let mut second = dst.clone();
    assert_eq!(
        codec.compress(&src, &mut dst),
        control.compress(&src, &mut second)
    );
    assert_eq!(dst, second);
    codec.reset();
    assert_eq!(codec.compress(&src, &mut dst).unwrap(), first);
    assert_eq!(&dst[..first], expected);
}

#[test]
fn legacy_short_match_and_tail_literals() {
    // Initial literal, a length-4 distance-1 match with two trailing literals.
    let block = [18, b'x', 98, 0, b'y', b'z', 17, 0, 0];
    let mut dst = [0; 7];
    assert_eq!(decompress(&block, &mut dst), Ok(7));
    assert_eq!(&dst, b"xxxxxyz");

    // A sub-16 token after an ordinary literal run copies three distant
    // bytes, then is reused as the next literal-run token by cLZ77.
    let mut block = vec![0];
    block.extend([0; 7]);
    block.push(246); // 18 + 7*255 + 246 = 2049
    let literals: Vec<_> = (0..2049).map(|n| n as u8).collect();
    block.extend(&literals);
    block.extend([1, 0, 9, 8, 7, 6, 17, 0, 0]);
    let mut dst = vec![0; 2056];
    assert_eq!(decompress(&block, &mut dst), Ok(2056));
    assert_eq!(&dst[2049..], &[0, 1, 2, 9, 8, 7, 6]);
}

#[test]
fn malformed_and_truncated() {
    let mut dst = [0; 1024];
    for data in [
        &[17][..],
        &[0, 0],
        &[21, 1, 2],
        &[18, 1, 32, 0],
        &[18, 1, 33, 0],
    ] {
        assert_eq!(decompress(data, &mut dst), Err(Lz77Error::TruncatedInput));
    }
    assert_eq!(
        decompress(&[18, 1, 33, 8, 0], &mut dst),
        Err(Lz77Error::InvalidBackReference)
    );
    assert_eq!(
        decompress(&[17, 1, 0], &mut dst),
        Err(Lz77Error::InvalidEndMarker)
    );
    assert_eq!(
        decompress(&[17, 0, 0, 0], &mut dst),
        Err(Lz77Error::TrailingData)
    );
    let mut packed = [0; 1024];
    let len = Lz77::compress_fresh(&b"abcdefgabcde".repeat(80), &mut packed).unwrap();
    for end in 1..len {
        assert!(decompress(&packed[..end], &mut dst).is_err());
    }
}

#[test]
fn arbitrary_bytes_respect_slice_boundaries() {
    let mut seed = 0xaced1234u32;
    let mut data = [0; 128];
    for i in 0..30000 {
        let n = i % data.len() + 1;
        for b in &mut data[..n] {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *b = seed as u8;
        }
        let mut dst = [0xa5; 130];
        let cap = seed as usize % 129;
        let result = decompress(&data[..n], &mut dst[1..1 + cap]);
        if let Ok(written) = result {
            assert!(written <= cap);
        }
        assert_eq!(dst[0], 0xa5);
        assert!(dst[cap + 1..].iter().all(|&b| b == 0xa5));
    }
}

#[test]
fn uninitialized_output_matches_initialized_codec_and_rejects_missing_history() {
    use std::mem::MaybeUninit;

    let src = b"repeated literal and overlapping match!".repeat(100);
    let mut encoded = vec![MaybeUninit::uninit(); Lz77::max_compressed_len(src.len())];
    let n = Lz77::new().compress_uninit(&src, &mut encoded).unwrap();
    // The encoder initialized exactly n bytes.
    let bytes = unsafe { encoded[..n].assume_init_ref() };
    let mut decoded = vec![MaybeUninit::uninit(); src.len()];
    let len = super::decompress_uninit(bytes, &mut decoded).unwrap();
    assert_eq!(unsafe { decoded[..len].assume_init_ref() }, src);
    assert_eq!(
        super::decompress_uninit(&[17 + 1, b'a', 64, 1], &mut decoded),
        Err(Lz77Error::InvalidBackReference)
    );
}

#[test]
fn codec_leaves_unused_output_capacity_untouched() {
    let mut buf = [MaybeUninit::new(0xbd); 128];
    let n = Lz77::new().compress_uninit(b"aaaa", &mut buf).unwrap();
    // All slots were initialized before the calls.
    let encoded = unsafe { buf.assume_init_ref() };
    assert!(encoded[n..].iter().all(|&byte| byte == 0xbd));
    let mut out = [MaybeUninit::new(0xbd); 128];
    let n = super::decompress_uninit(&encoded[..n], &mut out).unwrap();
    assert_eq!(n, 4);
    assert!(
        unsafe { out[n..].assume_init_ref() }
            .iter()
            .all(|&byte| byte == 0xbd)
    );
}

#[test]
fn overlapping_match_rejects_every_short_capacity() {
    let block = [18, b'x', 98, 0, b'y', b'z', 17, 0, 0];
    for capacity in 0..7 {
        let mut dst = [0xa5; 8];
        assert_eq!(
            decompress(&block, &mut dst[..capacity]),
            Err(Lz77Error::OutputTooSmall)
        );
        assert!(dst[capacity..].iter().all(|&byte| byte == 0xa5));
    }
}
