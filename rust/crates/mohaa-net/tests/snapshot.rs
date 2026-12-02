use mohaa_net::snapshot::*;
use std::collections::BTreeMap;

#[test]
fn merge_matches_independent_map_for_1024_entities() {
    for percent in [0, 5, 25, 100] {
        let old: Vec<_> = (0..1024)
            .map(|number| EntityState {
                number,
                ..Default::default()
            })
            .collect();
        let mut new = old.clone();
        // Permute the selected IDs so updates and membership churn interleave.
        for i in 0..1024 * percent / 100 {
            let id = i * 433 % 1024;
            if i % 3 == 0 {
                new[id].number += 1024;
            } else {
                new[id].words[0] = 1; // eType
            }
        }
        new.sort_by_key(|e| e.number);
        let mut pairs = BTreeMap::new();
        for a in &old {
            pairs.entry(a.number).or_insert((None, None)).0 = Some(a);
        }
        for b in &new {
            pairs.entry(b.number).or_insert((None, None)).1 = Some(b);
        }
        let expected: Vec<_> = pairs
            .into_values()
            .map(|p| match p {
                (Some(a), Some(b)) if a.words == b.words => SnapshotChange::Unchanged(b),
                (Some(a), Some(b)) => SnapshotChange::Delta(a, b),
                (None, Some(b)) => SnapshotChange::Added(b),
                (Some(a), None) => SnapshotChange::Removed(a.number),
                _ => unreachable!(),
            })
            .collect();
        for protocol in [
            Protocol::Demo6,
            Protocol::AlliedAssault8,
            Protocol::Expansion15,
        ] {
            assert_eq!(
                diff_snapshot_lists(&old, &new, protocol).collect::<Vec<_>>(),
                expected
            );
        }
    }
}

#[test]
fn empty_lists_and_unsent_bytes() {
    let a = EntityState::default();
    let mut b = a.clone();
    b.words[9] = 1234; // origin[0], only netorigin is in the table
    let p = Protocol::AlliedAssault8;
    assert_eq!(diff_snapshot_lists(&[], &[], p).count(), 0);
    assert_eq!(
        diff_snapshot_lists(&[], std::slice::from_ref(&b), p).next(),
        Some(SnapshotChange::Added(&b))
    );
    assert_eq!(
        diff_snapshot_lists(std::slice::from_ref(&a), &[], p).next(),
        Some(SnapshotChange::Removed(0))
    );
    assert_eq!(
        diff_snapshot_lists(std::slice::from_ref(&a), std::slice::from_ref(&b), p).next(),
        Some(SnapshotChange::Unchanged(&b))
    );
}

#[test]
fn quantization_narrow_regular_and_protocol_tables() {
    let a = EntityState::default();
    let mut b = a.clone();
    b.words[6] = 0.01f32.to_bits(); // netorigin[0]
    assert_eq!(last_changed_field(&a, &b, Protocol::AlliedAssault8), 1);
    assert_eq!(last_changed_field(&a, &b, Protocol::Expansion15), 0);
    b.words[0] = 0x01ff; // sum of XOR bytes is 256, suppressed by the 8-bit eType
    assert_eq!(last_changed_field(&a, &b, Protocol::Expansion15), 0);
    b.words[2] = 8; // pos.trTime absent from demo
    assert_eq!(last_changed_field(&a, &b, Protocol::Demo6), 22);
    assert_eq!(last_changed_field(&a, &b, Protocol::Expansion15), 55);
    b.words[135] = u32::from_ne_bytes([0, 0, 0, 1]); // surfaces[31] at byte 547
    for (p, lc) in [(Protocol::Demo6, 142), (Protocol::Expansion15, 146)] {
        let mask = changed_field_mask(&a, &b, p);
        assert_eq!(mask.last_changed_field(), lc);
        assert_eq!(mask.bits[2], 1 << (lc - 129));
    }
}

#[test]
fn native_layout() {
    assert_eq!(std::mem::size_of::<EntityState>(), 612);
    assert_eq!(std::mem::align_of::<EntityState>(), 4);
    assert_eq!(std::mem::offset_of!(EntityState, words), 4);
    assert_eq!(std::mem::size_of::<FieldMask>(), 24);
}

#[test]
fn last_field_matches_mask_for_each_native_byte() {
    let old = EntityState::default();
    let mut new = old.clone();
    for word in 0..new.words.len() {
        for bit in [0, 8, 16, 24] {
            new.words[word] = 1 << bit;
            for protocol in [
                Protocol::Demo6,
                Protocol::AlliedAssault8,
                Protocol::Expansion15,
            ] {
                assert_eq!(
                    last_changed_field(&old, &new, protocol),
                    changed_field_mask(&old, &new, protocol).last_changed_field()
                );
            }
        }
        new.words[word] = 0;
    }
}
