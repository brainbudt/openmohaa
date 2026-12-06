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
    // SAFETY: EntityState is #[repr(C)], 612 bytes, and fully initialized.
    unsafe {
        native_field_mask(
            (old as *const EntityState).cast(),
            (new as *const EntityState).cast(),
            protocol,
        )
    }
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
    let mut r = 0;
    while r < N {
        assert!(runs[r].0 % 4 == 0 && runs[r].1 % 4 == 0);
        r += 1;
    }
    runs
}

const fn demo_fields() -> [Field; 142] {
    let mut out = [FIELDS[0]; 142];
    let mut src = 0;
    let mut dst = 0;
    while src < FIELDS.len() {
        if !(src >= 54 && src < 58) {
            out[dst] = FIELDS[src];
            dst += 1;
        }
        src += 1;
    }
    assert!(dst == 142);
    out
}

// Map each 4-byte word in entityState_t (0..153) to its protocol field index(es):
// - [u8::MAX; 4]: unsent hole
// - [fi, u8::MAX, u8::MAX, u8::MAX]: single 4-byte field
// - [f0, f1, f2, f3]: four 1-byte fields (surfaces[])
const fn word_to_fields(demo: bool) -> [[u8; 4]; 153] {
    let mut table = [[u8::MAX; 4]; 153];
    let mut src = 0;
    let mut fi = 0usize;
    while src < FIELDS.len() {
        if !(demo && src >= 54 && src < 58) {
            let Field(offset, width, _, _) = FIELDS[src];
            let off = offset as usize;
            let word = off / 4;
            let lane = off % 4;
            assert!(word < 153);
            assert!(fi < u8::MAX as usize);
            if width == 4 {
                assert!(lane == 0);
                assert!(table[word][0] == u8::MAX);
                table[word][0] = fi as u8;
            } else {
                assert!(width == 1);
                assert!(table[word][lane] == u8::MAX);
                table[word][lane] = fi as u8;
            }
            fi += 1;
        }
        src += 1;
    }
    let mut w = 0;
    while w < 153 {
        let e = table[w];
        let is_empty = e[0] == u8::MAX && e[1] == u8::MAX && e[2] == u8::MAX && e[3] == u8::MAX;
        let is_word = e[0] != u8::MAX && e[1] == u8::MAX && e[2] == u8::MAX && e[3] == u8::MAX;
        let is_bytes = e[0] != u8::MAX && e[1] != u8::MAX && e[2] != u8::MAX && e[3] != u8::MAX;
        assert!(is_empty || is_word || is_bytes);
        w += 1;
    }
    table
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn set_diff_bits_4(diff_words: &mut [u64; 3], word_idx: usize, bits: u64) {
    let bucket = word_idx >> 6;
    let shift = word_idx & 63;
    diff_words[bucket] |= bits << shift;
    if shift > 60 {
        diff_words[bucket + 1] |= bits >> (64 - shift);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn scan_run_neon(
    old: *const u8,
    new: *const u8,
    start: usize,
    len: usize,
    diff_words: &mut [u64; 3],
) {
    use std::arch::aarch64::*;
    const LANE_BITS: [u32; 4] = [1, 2, 4, 8];
    // SAFETY: Caller guarantees `start..start + len` is readable & initialized in both
    // `old` and `new`, and `start`/`len` are multiples of 4. `vld1q_u8` accepts 1-byte alignment.
    unsafe {
        let lane_bits = vld1q_u32(LANE_BITS.as_ptr());
        let mut off = start;
        let end = start + len;

        while off + 64 <= end {
            let d0 = veorq_u32(
                vreinterpretq_u32_u8(vld1q_u8(old.add(off))),
                vreinterpretq_u32_u8(vld1q_u8(new.add(off))),
            );
            let d1 = veorq_u32(
                vreinterpretq_u32_u8(vld1q_u8(old.add(off + 16))),
                vreinterpretq_u32_u8(vld1q_u8(new.add(off + 16))),
            );
            let d2 = veorq_u32(
                vreinterpretq_u32_u8(vld1q_u8(old.add(off + 32))),
                vreinterpretq_u32_u8(vld1q_u8(new.add(off + 32))),
            );
            let d3 = veorq_u32(
                vreinterpretq_u32_u8(vld1q_u8(old.add(off + 48))),
                vreinterpretq_u32_u8(vld1q_u8(new.add(off + 48))),
            );
            let any = vorrq_u32(vorrq_u32(d0, d1), vorrq_u32(d2, d3));
            if vmaxvq_u32(any) != 0 {
                let base_word = off >> 2;
                for (k, d) in [d0, d1, d2, d3].into_iter().enumerate() {
                    let nz = vtstq_u32(d, d);
                    let bits = vaddvq_u32(vandq_u32(nz, lane_bits)) as u64;
                    if bits != 0 {
                        set_diff_bits_4(diff_words, base_word + k * 4, bits);
                    }
                }
            }
            off += 64;
        }

        while off + 16 <= end {
            let d = veorq_u32(
                vreinterpretq_u32_u8(vld1q_u8(old.add(off))),
                vreinterpretq_u32_u8(vld1q_u8(new.add(off))),
            );
            if vmaxvq_u32(d) != 0 {
                let nz = vtstq_u32(d, d);
                let bits = vaddvq_u32(vandq_u32(nz, lane_bits)) as u64;
                set_diff_bits_4(diff_words, off >> 2, bits);
            }
            off += 16;
        }

        while off < end {
            let a = old.add(off).cast::<u32>().read_unaligned();
            let b = new.add(off).cast::<u32>().read_unaligned();
            if a != b {
                let w = off >> 2;
                diff_words[w >> 6] |= 1_u64 << (w & 63);
            }
            off += 4;
        }
    }
}

#[cfg(any(test, not(target_arch = "aarch64")))]
#[inline]
unsafe fn scan_run_scalar(
    old: *const u8,
    new: *const u8,
    start: usize,
    len: usize,
    diff_words: &mut [u64; 3],
) {
    let mut off = start;
    let end = start + len;
    unsafe {
        while off + 8 <= end {
            let a = old.add(off).cast::<u64>().read_unaligned();
            let b = new.add(off).cast::<u64>().read_unaligned();
            if a != b {
                let a0 = old.add(off).cast::<u32>().read_unaligned();
                let b0 = new.add(off).cast::<u32>().read_unaligned();
                if a0 != b0 {
                    let w = off >> 2;
                    diff_words[w >> 6] |= 1_u64 << (w & 63);
                }
                let a1 = old.add(off + 4).cast::<u32>().read_unaligned();
                let b1 = new.add(off + 4).cast::<u32>().read_unaligned();
                if a1 != b1 {
                    let w = (off + 4) >> 2;
                    diff_words[w >> 6] |= 1_u64 << (w & 63);
                }
            }
            off += 8;
        }
        while off < end {
            let a = old.add(off).cast::<u32>().read_unaligned();
            let b = new.add(off).cast::<u32>().read_unaligned();
            if a != b {
                let w = off >> 2;
                diff_words[w >> 6] |= 1_u64 << (w & 63);
            }
            off += 4;
        }
    }
}

/// Compare native entity storage without materializing a reference to an
/// EntityState: C++ may leave padding and local-only members uninitialized.
///
/// # Safety
/// Each pointer addresses a live native 612-byte entityState_t. Only the
/// selected protocol's field bytes need to be initialized and readable.
pub unsafe fn native_field_mask(old: *const u8, new: *const u8, protocol: Protocol) -> FieldMask {
    const DEMO_RUNS: [(usize, usize); 6] = field_runs(true);
    const FULL_RUNS: [(usize, usize); 5] = field_runs(false);
    const DEMO_FIELDS: [Field; 142] = demo_fields();
    const DEMO_WORD_MAP: [[u8; 4]; 153] = word_to_fields(true);
    const FULL_WORD_MAP: [[u8; 4]; 153] = word_to_fields(false);

    let (runs, fields, word_map) = if protocol == Protocol::Demo6 {
        (&DEMO_RUNS[..], &DEMO_FIELDS[..], &DEMO_WORD_MAP)
    } else {
        (&FULL_RUNS[..], &FIELDS[..], &FULL_WORD_MAP)
    };

    let mut diff_words = [0_u64; 3];
    for &(start, len) in runs {
        #[cfg(target_arch = "aarch64")]
        unsafe {
            scan_run_neon(old, new, start, len, &mut diff_words);
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            scan_run_scalar(old, new, start, len, &mut diff_words);
        }
    }

    let mut mask = FieldMask::default();
    if (diff_words[0] | diff_words[1] | diff_words[2]) == 0 {
        return mask;
    }

    let packed = protocol == Protocol::Expansion15;
    for (bucket, mut bits) in diff_words.into_iter().enumerate() {
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let word_idx = bucket * 64 + bit;
            let off = word_idx * 4;
            let a = unsafe { old.add(off).cast::<u32>().read_unaligned() };
            let b = unsafe { new.add(off).cast::<u32>().read_unaligned() };
            let mapped = word_map[word_idx];
            if mapped[1] == u8::MAX {
                let fi = mapped[0] as usize;
                if !packed || fields[fi].changed_values(a, b, true) {
                    mask.bits[fi / 64] |= 1 << (fi % 64);
                }
            } else {
                let ab = a.to_ne_bytes();
                let bb = b.to_ne_bytes();
                for lane in 0..4 {
                    if ab[lane] != bb[lane] {
                        let fi = mapped[lane] as usize;
                        if !packed
                            || fields[fi].changed_values(
                                u32::from(ab[lane]),
                                u32::from(bb[lane]),
                                true,
                            )
                        {
                            mask.bits[fi / 64] |= 1 << (fi % 64);
                        }
                    }
                }
            }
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

    #[test]
    fn neon_prefilter_matches_scalar_on_unaligned_and_multi_field_diffs() {
        let mut old_buf = [0_u8; 615];
        let mut new_buf = [0_u8; 615];
        let mut state = 0x517c_c1b7_2722_0a95_u64;
        for align_offset in 0..4 {
            let old = &mut old_buf[align_offset..align_offset + 612];
            let new = &mut new_buf[align_offset..align_offset + 612];
            for protocol in [
                Protocol::Demo6,
                Protocol::AlliedAssault8,
                Protocol::Expansion15,
            ] {
                for _ in 0..64 {
                    old.fill(0);
                    new.fill(0);
                    for _ in 0..8 {
                        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                        let byte_idx = (state as usize >> 16) % 612;
                        new[byte_idx] ^= (state >> 8) as u8 | 1;
                    }
                    // Compare NEON+scalar native_field_mask against brute-force field scan.
                    let mut expected = FieldMask::default();
                    let packed = protocol == Protocol::Expansion15;
                    for (i, field) in protocol_fields(protocol).enumerate() {
                        let read_val = |buf: &[u8]| {
                            let at = usize::from(field.0);
                            if field.1 == 1 {
                                u32::from(buf[at])
                            } else {
                                u32::from_ne_bytes(buf[at..at + 4].try_into().unwrap())
                            }
                        };
                        if field.changed_values(read_val(old), read_val(new), packed) {
                            expected.bits[i / 64] |= 1 << (i % 64);
                        }
                    }
                    let got = unsafe { native_field_mask(old.as_ptr(), new.as_ptr(), protocol) };
                    assert_eq!(got, expected);

                    // Also verify scalar run scanner produces identical diff_words on aarch64.
                    #[cfg(target_arch = "aarch64")]
                    {
                        const DEMO_RUNS: [(usize, usize); 6] = field_runs(true);
                        const FULL_RUNS: [(usize, usize); 5] = field_runs(false);
                        let runs = if protocol == Protocol::Demo6 {
                            &DEMO_RUNS[..]
                        } else {
                            &FULL_RUNS[..]
                        };
                        let mut neon_words = [0_u64; 3];
                        let mut scalar_words = [0_u64; 3];
                        for &(start, len) in runs {
                            unsafe {
                                scan_run_neon(
                                    old.as_ptr(),
                                    new.as_ptr(),
                                    start,
                                    len,
                                    &mut neon_words,
                                );
                                scan_run_scalar(
                                    old.as_ptr(),
                                    new.as_ptr(),
                                    start,
                                    len,
                                    &mut scalar_words,
                                );
                            }
                        }
                        assert_eq!(neon_words, scalar_words);
                    }
                }
            }
        }
    }
}
