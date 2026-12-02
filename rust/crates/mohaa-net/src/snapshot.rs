//! Entity comparisons in protocol field order. All snapshot inputs must be
//! sorted by increasing entity number, as in SV_EmitPacketEntities.
use std::cmp::Ordering;

#[path = "fields.rs"]
mod fields;
use fields::FIELDS;

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityState {
    pub number: i32,
    /// Fully initialized native entityState_t storage following the entity ID.
    /// Words retain float bit patterns and groups of four surface bytes.
    pub words: [u32; 152],
}

impl Default for EntityState {
    fn default() -> Self {
        Self {
            number: 0,
            words: [0; 152],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Demo6,
    AlliedAssault8,
    Expansion15,
}

impl Protocol {
    pub fn from_version(version: i32) -> Self {
        match version {
            ..8 => Self::Demo6,
            8..15 => Self::AlliedAssault8,
            _ => Self::Expansion15,
        }
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldMask {
    /// Bit i corresponds to the i-th entry in the selected protocol table.
    pub bits: [u64; 3],
}

impl FieldMask {
    /// One past the last changed field (the engine's lc), or zero for no change.
    pub fn last_changed_field(self) -> usize {
        for (i, word) in self.bits.into_iter().enumerate().rev() {
            if word != 0 {
                return i * 64 + (64 - word.leading_zeros()) as usize;
            }
        }
        0
    }
}

#[derive(Clone, Copy)]
enum Packing {
    Regular,
    Angle,
    Hundredths,
    Unit,
    Coord,
    Raw,
}

// (byte offset within C entityState_t, byte width, signed bit count, packing)
#[derive(Clone, Copy)]
struct Field(u16, u8, i8, Packing);

impl Field {
    fn value(self, state: &EntityState) -> u32 {
        let offset = usize::from(self.0);
        let word = state.words[offset / 4 - 1];
        if self.1 == 1 {
            u32::from(word.to_ne_bytes()[offset % 4])
        } else {
            word
        }
    }

    fn changed(self, old: &EntityState, new: &EntityState, packed: bool) -> bool {
        let a = self.value(old);
        let b = self.value(new);
        self.changed_values(a, b, packed)
    }

    fn changed_values(self, a: u32, b: u32, packed: bool) -> bool {
        if a == b || !packed {
            return a != b;
        }
        let bits = self.2;
        match self.3 {
            Packing::Raw => true,
            Packing::Regular if bits == 0 || bits == 32 => true,
            Packing::Regular => {
                // MSG_DeltaNeeded_ver_15 sums byte XORs before applying the mask.
                let sum: u32 = (a ^ b).to_ne_bytes().into_iter().map(u32::from).sum();
                sum & ((1 << bits.unsigned_abs()) - 1) != 0
            }
            _ => self.pack(f32::from_bits(a)) != self.pack(f32::from_bits(b)),
        }
    }

    /// Mirrors MSG_Pack* for the engine's finite, representable game values.
    fn pack(self, value: f32) -> i64 {
        let bits = self.2;
        match self.3 {
            Packing::Angle => {
                let width = if bits < 0 { !bits } else { bits };
                let unit = 1_i32 << width;
                let signed = bits < 0 && value < 0.0;
                let angle = if signed { -value } else { value };
                let packed = (f64::from(angle) * f64::from(unit) / 360.0) as f32;
                i64::from((packed as i32 & (unit - 1)) | if signed { unit } else { 0 })
            }
            Packing::Coord => (f64::from(value) * 4.0 + 32768.0).round() as i64,
            Packing::Hundredths => {
                ((f64::from(value) * 100.0).round() as i64).clamp(0, (1 << bits) - 1)
            }
            Packing::Unit => {
                let max = (1 << bits) - 1;
                ((value * max as f32).round() as i64).clamp(0, max)
            }
            Packing::Raw | Packing::Regular => unreachable!(),
        }
    }
}

fn protocol_fields(protocol: Protocol) -> impl DoubleEndedIterator<Item = Field> {
    let (head, tail) = FIELDS.split_at(54);
    head.iter()
        .chain(if protocol == Protocol::Demo6 {
            &tail[4..]
        } else {
            tail
        })
        .copied()
}

/// One-time check against the running engine's own netField_t table before
/// permitting any native pointer reads. Earlier protocols compare raw bytes.
pub fn field_matches(
    protocol: Protocol,
    index: usize,
    offset: usize,
    width: usize,
    bits: i32,
    kind: i32,
) -> bool {
    let Some(field) = protocol_fields(protocol).nth(index) else {
        return false;
    };
    if usize::from(field.0) != offset || usize::from(field.1) != width {
        return false;
    }
    protocol != Protocol::Expansion15
        || (i32::from(field.2) == bits
            && match field.3 {
                Packing::Regular => kind == 0,
                Packing::Angle => kind == 1,
                Packing::Hundredths => matches!(kind, 2 | 4), // animTime, scale
                Packing::Unit => matches!(kind, 3 | 5),       // animWeight, alpha
                Packing::Coord => kind == 6,
                Packing::Raw => matches!(kind, 8 | 9), // velocity, simple
            })
}

pub fn changed_field_mask(old: &EntityState, new: &EntityState, protocol: Protocol) -> FieldMask {
    let mut mask = FieldMask::default();
    // Fixed-size u32 chunk comparison; LLVM can lower this to vector loads or
    // memcmp. Non-networked differences merely trigger the precise fallback.
    if old.words == new.words {
        return mask;
    }
    let packed = protocol == Protocol::Expansion15;
    for (i, field) in protocol_fields(protocol).enumerate() {
        if field.changed(old, new, packed) {
            mask.bits[i / 64] |= 1 << (i % 64);
        }
    }
    mask
}

pub fn last_changed_field(old: &EntityState, new: &EntityState, protocol: Protocol) -> usize {
    if old.words == new.words {
        return 0;
    }
    let packed = protocol == Protocol::Expansion15;
    let count = if protocol == Protocol::Demo6 {
        FIELDS.len() - 4
    } else {
        FIELDS.len()
    };
    protocol_fields(protocol)
        .rev()
        .position(|field| field.changed(old, new, packed))
        .map_or(0, |from_end| count - from_end)
}

#[derive(Debug, PartialEq, Eq)]
pub enum SnapshotChange<'a> {
    Unchanged(&'a EntityState),
    Delta(&'a EntityState, &'a EntityState),
    Added(&'a EntityState),
    Removed(i32),
}

/// Streams one result per entity in the union of two sorted, unique lists.
pub fn diff_snapshot_lists<'a>(
    mut old: &'a [EntityState],
    mut new: &'a [EntityState],
    protocol: Protocol,
) -> impl Iterator<Item = SnapshotChange<'a>> {
    std::iter::from_fn(move || {
        let ordering = match (old.first(), new.first()) {
            (Some(a), Some(b)) => a.number.cmp(&b.number),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return None,
        };
        Some(match ordering {
            Ordering::Less => {
                let (entity, rest) = old.split_first()?;
                old = rest;
                SnapshotChange::Removed(entity.number)
            }
            Ordering::Greater => {
                let (entity, rest) = new.split_first()?;
                new = rest;
                SnapshotChange::Added(entity)
            }
            Ordering::Equal => {
                let (a, rest) = old.split_first()?;
                old = rest;
                let (b, rest) = new.split_first()?;
                new = rest;
                if a.words != b.words
                    && protocol_fields(protocol)
                        .any(|f| f.changed(a, b, protocol == Protocol::Expansion15))
                {
                    SnapshotChange::Delta(a, b)
                } else {
                    SnapshotChange::Unchanged(b)
                }
            }
        })
    })
}

// Coalesce adjacent initialized field bytes at compile time. Holes (padding,
// local-only members, and the demo's missing trajectory) split runs.
const fn field_runs<const N: usize>(demo: bool) -> [(usize, usize); N] {
    let mut sent = [false; 612];
    let mut i = 0;
    while i < FIELDS.len() {
        if !(demo && i >= 54 && i < 58) {
            let Field(offset, width, _, _) = FIELDS[i];
            let mut j = offset as usize;
            while j < offset as usize + width as usize {
                sent[j] = true;
                j += 1;
            }
        }
        i += 1;
    }
    let mut runs = [(0, 0); N];
    let mut count = 0;
    let mut at = 0;
    while at < sent.len() {
        if sent[at] {
            let start = at;
            while at < sent.len() && sent[at] {
                at += 1;
            }
            runs[count] = (start, at - start);
            count += 1;
        } else {
            at += 1;
        }
    }
    assert!(count == N);
    runs
}

/// Compare native entity storage without materializing a reference to an
/// EntityState: C++ may leave padding and local-only members uninitialized.
///
/// # Safety
/// Each pointer addresses a live native 612-byte entityState_t. Only the
/// selected protocol's field bytes need to be initialized and readable.
pub unsafe fn native_field_mask(old: *const u8, new: *const u8, protocol: Protocol) -> FieldMask {
    const DEMO: [(usize, usize); 6] = field_runs(true);
    const FULL: [(usize, usize); 5] = field_runs(false);
    let runs = if protocol == Protocol::Demo6 {
        &DEMO[..]
    } else {
        &FULL[..]
    };
    let mut mask = FieldMask::default();
    if runs.iter().all(|&(start, len)| unsafe {
        std::slice::from_raw_parts(old.add(start), len)
            == std::slice::from_raw_parts(new.add(start), len)
    }) {
        return mask;
    }
    for (i, field) in protocol_fields(protocol).enumerate() {
        let value = |base: *const u8| unsafe {
            let ptr = base.add(usize::from(field.0));
            if field.1 == 1 {
                u32::from(ptr.read())
            } else {
                ptr.cast::<u32>().read_unaligned()
            }
        };
        if field.changed_values(value(old), value(new), protocol == Protocol::Expansion15) {
            mask.bits[i / 64] |= 1 << (i % 64);
        }
    }
    mask
}

/// Standalone crate ABI retained for the engine comparison harness.
///
/// # Safety
/// See [`native_field_mask`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_net_changed_field_mask(
    old: *const u8,
    new: *const u8,
    version: i32,
) -> FieldMask {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if old.is_null() || new.is_null() {
            return FieldMask::default();
        }
        unsafe { native_field_mask(old, new, Protocol::from_version(version)) }
    }))
    .unwrap_or_default()
}

#[cfg(test)]
mod native_tests {
    use super::*;
    use std::mem::MaybeUninit;

    #[test]
    fn scans_only_initialized_protocol_fields() {
        for protocol in [
            Protocol::Demo6,
            Protocol::AlliedAssault8,
            Protocol::Expansion15,
        ] {
            let mut old = [MaybeUninit::<u8>::uninit(); 612];
            for field in protocol_fields(protocol) {
                old[field.0 as usize..field.0 as usize + field.1 as usize]
                    .fill(MaybeUninit::new(0));
            }
            let mut new = old;
            let mask = |new: &[MaybeUninit<u8>; 612]| unsafe {
                native_field_mask(old.as_ptr().cast(), new.as_ptr().cast(), protocol)
            };
            assert_eq!(mask(&new), FieldMask::default());
            for (i, field) in protocol_fields(protocol).enumerate() {
                let at = field.0 as usize;
                let len = field.1 as usize;
                let value = if len == 1 {
                    [1; 4]
                } else {
                    1.0f32.to_ne_bytes()
                };
                for j in 0..len {
                    new[at + j].write(value[j]);
                }
                let mut expected = FieldMask::default();
                if field.changed_values(
                    0,
                    if len == 1 { 1 } else { 1.0f32.to_bits() },
                    protocol == Protocol::Expansion15,
                ) {
                    expected.bits[i / 64] |= 1 << (i % 64);
                }
                assert_eq!(mask(&new), expected);
                new[at..at + len].copy_from_slice(&old[at..at + len]);
            }
        }
    }

    #[test]
    fn changed_field_mask_ffi_rejects_null_pointers() {
        let zero = [0u8; 612];
        unsafe {
            assert_eq!(
                mohaa_net_changed_field_mask(std::ptr::null(), zero.as_ptr(), 15),
                FieldMask::default()
            );
            assert_eq!(
                mohaa_net_changed_field_mask(zero.as_ptr(), std::ptr::null(), 15),
                FieldMask::default()
            );
        }
    }
}
