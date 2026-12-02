/// Reserve a fresh byte range. A wrap requires a new GL data store before writing.
pub fn reserve(
    cursor: &mut usize,
    capacity: usize,
    bytes: usize,
    alignment: usize,
) -> Option<(usize, bool)> {
    if bytes == 0 || bytes > capacity || !alignment.is_power_of_two() || *cursor > capacity {
        return None;
    }
    let aligned = cursor
        .checked_add(alignment - 1)
        .map(|n| n & !(alignment - 1));
    let wrapped = aligned.is_none_or(|offset| offset > capacity - bytes);
    let offset = if wrapped { 0 } else { aligned? };
    *cursor = offset + bytes;
    Some((offset, wrapped))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aligned_ranges_wrap_only_when_the_next_allocation_cannot_fit() {
        let mut cursor = 0;
        assert_eq!(reserve(&mut cursor, 32, 7, 8), Some((0, false)));
        assert_eq!(reserve(&mut cursor, 32, 24, 8), Some((8, false)));
        for (bytes, align) in [(33, 8), (0, 8), (1, 3)] {
            assert_eq!(reserve(&mut cursor, 32, bytes, align), None);
            assert_eq!(cursor, 32);
        }
        assert_eq!(reserve(&mut cursor, 32, 32, 8), Some((0, true)));
        cursor = usize::MAX;
        assert_eq!(reserve(&mut cursor, usize::MAX, 1, 8), Some((0, true)));
    }
}
