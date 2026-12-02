/// Locate the payload in a native-order skanGameFrame channel. Gap records reference
/// a stored index, not necessarily the preceding record. Blending happens after lookup.
pub fn payload_offset(bytes: &[u8], components: usize, desired: i32) -> Option<usize> {
    if !matches!(components, 1 | 3 | 4) {
        return None;
    }
    let stride = 4 + 4 * components;
    let count = bytes.len() / stride;
    if count == 0 || !bytes.len().is_multiple_of(stride) {
        return None;
    }
    let short = |i: usize, field: usize| {
        let p = i * stride + field;
        i16::from_ne_bytes([bytes[p], bytes[p + 1]])
    };
    let mut i = if count <= 8 {
        (0..count)
            .find(|&i| i32::from(short(i, 0)) >= desired)
            .unwrap_or(count)
    } else {
        let mut lo = 0;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if i32::from(short(mid, 0)) < desired {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    if i == count {
        // Legacy callers expect a sample; the old loop read beyond its last record here.
        i = count - 1;
    } else if i32::from(short(i, 0)) > desired {
        i = usize::try_from(short(i, 2)).ok()?;
        if i >= count {
            return None;
        }
    }
    Some(i * stride + 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_matches_linear_reference_for_each_width_and_search_path() {
        for count in [1usize, 2, 7, 8, 9, 63, 150] {
            for width in [1, 3, 4] {
                // Include duplicate keys and previous indices other than i-1.
                let frames: Vec<_> = (0..count)
                    .map(|i| ((i / 2 * 4) as i16, i.saturating_sub(3) as i16))
                    .collect();
                let mut bytes = Vec::new();
                for (i, &(frame, prev)) in frames.iter().enumerate() {
                    bytes.extend(frame.to_ne_bytes());
                    bytes.extend(prev.to_ne_bytes());
                    for j in 0..width {
                        bytes.extend(((i * 4 + j) as f32).to_ne_bytes());
                    }
                }
                for desired in (-5..(count as i32 * 4 + 5)).chain([i32::MIN, i32::MAX]) {
                    let found = frames
                        .iter()
                        .enumerate()
                        .find(|(_, (frame, _))| i32::from(*frame) >= desired);
                    let expected = match found {
                        Some((i, (f, _))) if i32::from(*f) == desired => i,
                        Some((_, (_, previous))) => *previous as usize,
                        None => count - 1,
                    };
                    let p = payload_offset(&bytes, width, desired).unwrap();
                    for j in 0..width {
                        assert_eq!(
                            bytes[p + 4 * j..p + 4 * j + 4],
                            ((expected * 4 + j) as f32).to_ne_bytes()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rejects_invalid_records_and_previous_indices() {
        let mut bytes = [0u8; 8];
        for index in [-1i16, 1] {
            bytes[2..4].copy_from_slice(&index.to_ne_bytes());
            assert_eq!(payload_offset(&bytes, 1, -1), None);
            assert_eq!(payload_offset(&bytes, 1, 0), Some(4));
        }
        assert_eq!(payload_offset(&[], 1, 0), None);
        assert_eq!(payload_offset(&bytes[..7], 1, 0), None);
        assert_eq!(payload_offset(&bytes, 2, 0), None);
    }
}
