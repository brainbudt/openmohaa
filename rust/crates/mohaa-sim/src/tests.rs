use super::*;

#[test]
fn archive_first_id_is_stable_and_owners_are_independent() {
    assert_eq!(archive_intern(10, 7, 1), 1);
    assert_eq!(archive_intern(10, 9, 2), 2);
    assert_eq!(archive_intern(10, 7, 3), 1);
    assert_eq!(archive_intern(20, 9, 1), 1);
    archive_close(10);
    assert_eq!(archive_get(10, 9), 0);
    assert_eq!(archive_get(20, 9), 1);
    assert_eq!(archive_intern(10, 9, 1), 1);
    archive_close(10);
    archive_close(20);
}

#[test]
fn index_handles_ordered_removal_swap_and_pointer_reuse() {
    let mut idx = Index::default();
    for k in 1..=5 {
        idx.set(k, k as i32);
    }
    idx.remove_slot(2, 5, false);
    assert_eq!((idx.get(2), idx.get(3), idx.get(5)), (0, 2, 4));
    idx.remove_slot(2, 4, true);
    assert_eq!((idx.get(3), idx.get(4), idx.get(5)), (0, 3, 2));
    idx.set(5, 4);
    idx.remove_slot(2, 4, false);
    assert_eq!(idx.get(5), 3);
}

#[test]
fn heap_reinsertion_wins_equal_cost_and_updates_both_directions() {
    let mut h = Frontier::default();
    for (key, cost) in [(1, 8.), (2, 3.), (3, 3.), (4, 1.)] {
        h.put(key, cost);
    }
    h.put(1, 3.);
    h.put(4, 10.);
    assert_eq!(
        [h.pop(), h.pop(), h.pop(), h.pop(), h.pop()],
        [1, 3, 2, 4, 0]
    );
    h.put(5, 0.);
    h.clear();
    assert_eq!(h.pop(), 0);
}

#[test]
fn frontier_matches_sorted_reference_across_mixed_operations() {
    let mut h = Frontier::default();
    let mut reference = HashMap::new();
    let mut state = 378_u32;
    for sequence in 0..4096 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        let key = 1 + (state as usize >> 4) % 47;
        match state % 8 {
            0 | 1 => {
                let best = reference
                    .iter()
                    .min_by_key(|(_, priority)| **priority)
                    .map(|(&k, _)| k)
                    .unwrap_or(0);
                assert_eq!(h.pop(), best);
                reference.remove(&best);
            }
            2 => {
                h.remove(key);
                reference.remove(&key);
            }
            _ => {
                let cost = (state >> 18) % 10;
                h.put(key, cost as f32);
                reference.insert(key, (cost, Reverse(sequence)));
            }
        }
        assert_eq!(h.positions.len(), reference.len());
        for (i, node) in h.nodes.iter().enumerate() {
            assert_eq!(h.positions[&node.key], i);
        }
    }
}

#[test]
fn model_registry_preserves_interleaved_order_and_rebuild() {
    let mut e = Emitters::default();
    for (slot, model) in [(1, 10), (2, 20), (3, 10), (4, 0)] {
        e.register(model, slot);
    }
    assert_eq!(
        [e.next(10, 0), e.next(10, 1), e.next(10, 2), e.next(10, 3)],
        [1, 3, 3, 0]
    );
    e.clear();
    e.register(20, 1);
    assert_eq!((e.next(10, 0), e.next(20, 0)), (0, 1));
}

#[test]
fn timing_index_keeps_first_archived_record_and_signed_entity_numbers() {
    let mut idx = Index::default();
    assert_eq!(idx.intern(usize::MAX, 1), 1);
    assert_eq!(idx.intern(0, 2), 2);
    assert_eq!(idx.intern(usize::MAX, 3), 1);
    assert_eq!(idx.get(usize::MAX), 1);
}

#[test]
fn pvs_checks_explicit_and_inclusive_overflow_clusters() {
    let row = [0b10, 0, 0b100];
    assert!(visible(&row, &[1, 8], 0));
    assert!(!visible(&row, &[2, 8], 17));
    assert!(visible(&row, &[2, 8], 18));
    assert!(visible(&row, &[2, 8], 22));
    assert!(!visible(&row, &[2, 8], 0));
    assert!(!visible(&row, &[2, 8], 7));
    assert!(!visible(&row, &[-1, 24], i32::MAX));
    assert!(!visible(&row, &[], 18));
    assert!(!visible(&[], &[0], 1));
}

#[test]
fn trace_bounds_include_start_box_impact_padding_and_both_directions() {
    let args = (
        [0., 30., 2.],
        [100., -70., 2.],
        [-2., -3., -4.],
        [4., 5., 6.],
    );
    let (a, b, c, d) = args;
    let radius = 50_f32.sqrt();
    assert_eq!(
        trace_bounds(a, b, c, d, [25., 5., 2.], true),
        ([-3., 6. - radius - 1., -3.], [26. + radius + 1., 36., 9.])
    );
    let full = ([-3., -74., -3.], [105., 36., 9.]);
    assert_eq!(trace_bounds(a, b, c, d, [25., 5., 2.], false), full);
    assert_eq!(trace_bounds(a, b, c, d, [101., -71., 3.], true), full);
    assert_eq!(trace_bounds(a, b, c, d, [f32::NAN; 3], true), full);
    assert_eq!(
        trace_bounds(a, b, c, d, a, true),
        ([-3., 31. - radius - 1., -3.], [1. + radius + 1., 36., 9.])
    );
}

#[test]
fn effects_keep_global_successors_and_entity_fifo_during_callbacks() {
    let mut q = Effects::default();
    assert_eq!(q.post(2, 20, 1), 0);
    assert_eq!(q.post(1, 5, 2), 1);
    assert_eq!(q.post(2, 5, 3), 1);
    assert_eq!(q.post(1, 5, 4), 1);
    assert_eq!(q.pop(1, 4), 0);
    assert_eq!(q.pop(1, 5), 2);
    assert_eq!(q.post(1, 3, 5), 3);
    assert_eq!(q.pop(1, 5), 5);
    assert_eq!(q.pop(1, 5), 4);
    assert!(!q.due(1, i32::MAX));
    assert_eq!(q.pop(2, i32::MAX), 3);
    assert_eq!(q.pop(2, i32::MAX), 1);
    assert!(q.ordered.is_empty() && q.queues.is_empty());
}

#[test]
fn listener_equal_time_precedes_existing_tail() {
    assert!(!listener_after_tail(7, 7));
    assert!(!listener_after_tail(-10, 7));
    assert!(listener_after_tail(8, 7));
}

#[test]
fn world_clamp_requires_an_ordinary_partial_world_hit() {
    assert!(can_clamp_world_hit(0.25, false, false, false));
    for f in [0., 1., f32::NAN] {
        assert!(!can_clamp_world_hit(f, false, false, false));
    }
    assert!(!can_clamp_world_hit(0.25, true, false, false));
    assert!(!can_clamp_world_hit(0.25, false, true, false));
    assert!(!can_clamp_world_hit(0.25, false, false, true));
}

#[test]
fn pvs_range_matches_reference_at_every_byte_boundary() {
    for hit in 0..32 {
        let mut row = [0; 4];
        row[hit / 8] = 1 << (hit % 8);
        for first in 0..32 {
            for last in first..32 {
                assert_eq!(
                    visible(&row, &[first as i32], last as i32),
                    first <= hit && hit <= last
                );
            }
        }
    }
}

#[test]
fn enemy_index_rebuild_after_batch_pruning_preserves_survivor_order() {
    // ActorEnemySet compacts in original order, drops the stale index, and
    // interns the survivors on the next lookup. Exercise every deletion mask.
    let enemies = [19, 3, 8, 7, 91, 42];
    for removed in 0..(1 << enemies.len()) {
        let survivors: Vec<_> = enemies
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(i, key)| ((removed & (1 << i)) == 0).then_some(key))
            .collect();
        let mut index = Index::default();
        for (i, &key) in survivors.iter().enumerate() {
            assert_eq!(index.intern(key, i as i32 + 1), i as i32 + 1);
        }
        for key in enemies {
            let expected = survivors.iter().position(|&enemy| enemy == key);
            assert_eq!(index.get(key), expected.map_or(0, |i| i as i32 + 1));
        }
        // A deleted entity's address can subsequently identify a new enemy.
        if let Some(&key) = enemies.iter().find(|&&key| index.get(key) == 0) {
            index.set(key, survivors.len() as i32 + 1);
            assert_eq!(index.get(key), survivors.len() as i32 + 1);
        }
    }
}

#[test]
fn effect_queue_drains_deadline_extremes_and_ties_per_entity() {
    let mut q = Effects::default();
    for (entity, deadline, node) in [
        (-1, i32::MAX, 1),
        (0, 0, 2),
        (-1, i32::MIN, 3),
        (-1, 0, 4),
        (0, i32::MIN, 5),
        (-1, 0, 6),
    ] {
        q.post(entity, deadline, node);
    }
    assert_eq!(q.pop(-1, i32::MIN), 3);
    assert_eq!(q.pop(-1, -1), 0);
    assert_eq!(q.pop(0, -1), 5);
    assert_eq!(q.pop(-1, 0), 4);
    assert_eq!(q.pop(-1, 0), 6);
    assert!(!q.due(-1, i32::MAX - 1));
    assert_eq!(q.pop(-1, i32::MAX), 1);
    assert_eq!(q.pop(0, 0), 2);
    assert!(q.queues.is_empty() && q.ordered.is_empty());
}

#[test]
fn frontier_reopens_popped_nodes_and_removes_all_tied_entries() {
    let mut f = Frontier::default();
    for key in 1..=32 {
        f.put(key, 2.0);
    }
    for key in (1..=32).step_by(2) {
        f.remove(key);
        f.remove(key);
    }
    for key in (2..=32).rev().step_by(2) {
        assert_eq!(f.pop(), key);
        f.put(key, -1.0);
        assert_eq!(f.pop(), key);
    }
    assert_eq!(f.pop(), 0);
    assert!(f.positions.is_empty());
}
