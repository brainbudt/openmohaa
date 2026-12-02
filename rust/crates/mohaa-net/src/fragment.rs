//! Ordered reassembly after the caller validates the packet header and checksum.
pub const MAX_MSGLEN: usize = 49152;
pub const REMOTE_FRAGMENT_SIZE: usize = 1300;
pub const LOOPBACK_FRAGMENT_SIZE: usize = 9900;
const HEADER: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentError {
    InvalidCapacity,
    InvalidFragmentSize,
    InvalidSequence,
    OutOfOrder,
    WrongOffset,
    InvalidLength,
    MessageTooLarge,
}

/// `sequence` has its fragment bit stripped. Offset and length retain their
/// signed wire values so malformed headers can be rejected before indexing.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FragmentHeader {
    pub sequence: u32,
    pub offset: i32,
    pub length: i16,
}

/// Reassemble into caller-owned packet storage. The caller discards stale
/// sequences and resets the prefix on sequence changes. Only the datagram and
/// saved prefix are initialized; the unused tails may be uninitialized.
pub fn assemble_packet(
    header: FragmentHeader,
    fragment_size: usize,
    prefix: &mut usize,
    saved: &mut [std::mem::MaybeUninit<u8>],
    packet: &mut [std::mem::MaybeUninit<u8>],
    payload_start: usize,
    received: usize,
) -> Result<Option<usize>, FragmentError> {
    if !(1..=i16::MAX as usize).contains(&fragment_size) {
        return Err(FragmentError::InvalidFragmentSize);
    }
    if header.sequence == 0 || header.sequence > i32::MAX as u32 {
        return Err(FragmentError::InvalidSequence);
    }
    if usize::try_from(header.offset).ok() != Some(*prefix) {
        return Err(FragmentError::WrongOffset);
    }
    let len = usize::try_from(header.length).map_err(|_| FragmentError::InvalidLength)?;
    let end = payload_start
        .checked_add(len)
        .ok_or(FragmentError::InvalidLength)?;
    if len > fragment_size || end > received || received > packet.len() {
        return Err(FragmentError::InvalidLength);
    }
    let total = prefix
        .checked_add(len)
        .filter(|&n| n <= saved.len())
        .ok_or(FragmentError::InvalidLength)?;
    let complete = total
        .checked_add(HEADER)
        .filter(|&n| n <= packet.len().min(MAX_MSGLEN))
        .ok_or(FragmentError::MessageTooLarge)?;
    if len == fragment_size {
        saved[*prefix..total].copy_from_slice(&packet[payload_start..end]);
        *prefix = total;
        return Ok(None);
    }
    // Move the last fragment before copying the prefix over its original position.
    packet.copy_within(payload_start..end, HEADER + *prefix);
    packet[HEADER..HEADER + *prefix].copy_from_slice(&saved[..*prefix]);
    for (out, byte) in packet[..HEADER]
        .iter_mut()
        .zip(header.sequence.to_le_bytes())
    {
        out.write(byte);
    }
    *prefix = 0;
    Ok(Some(complete))
}

pub struct FragmentReassembler {
    buffer: Vec<u8>,
    capacity: usize,
    fragment_size: usize,
    incoming: u32,
    active: Option<u32>,
}

impl FragmentReassembler {
    /// Capacity is the receiver's *complete* message limit, including sequence.
    pub fn new(capacity: usize, fragment_size: usize) -> Result<Self, FragmentError> {
        if !(HEADER..=MAX_MSGLEN).contains(&capacity) {
            return Err(FragmentError::InvalidCapacity);
        }
        if !(1..=i16::MAX as usize).contains(&fragment_size) {
            return Err(FragmentError::InvalidFragmentSize);
        }
        Ok(Self {
            buffer: Vec::with_capacity(capacity),
            capacity,
            fragment_size,
            incoming: 0,
            active: None,
        })
    }

    pub fn incoming_sequence(&self) -> u32 {
        self.incoming
    }

    /// Record delivery through the ordinary (unfragmented) packet path.
    pub fn accept_unfragmented(&mut self, sequence: u32) -> Result<(), FragmentError> {
        self.check_sequence(sequence)?;
        self.incoming = sequence;
        if self.active.is_some_and(|s| s <= sequence) {
            self.active = None;
        }
        Ok(())
    }

    fn check_sequence(&self, sequence: u32) -> Result<(), FragmentError> {
        if sequence > i32::MAX as u32 {
            return Err(FragmentError::InvalidSequence);
        }
        if sequence <= self.incoming {
            return Err(FragmentError::OutOfOrder);
        }
        Ok(())
    }

    /// Pass the remaining datagram bytes. A full fragment waits for another
    /// fragment, including an empty terminator after an exact multiple.
    /// The returned little-endian header and payload borrow the assembly buffer.
    pub fn push(
        &mut self,
        header: FragmentHeader,
        data: &[u8],
    ) -> Result<Option<&[u8]>, FragmentError> {
        self.check_sequence(header.sequence)?;
        if self.active.is_some_and(|s| header.sequence < s) {
            return Err(FragmentError::OutOfOrder);
        }
        let offset = usize::try_from(header.offset).map_err(|_| FragmentError::WrongOffset)?;
        let length = usize::try_from(header.length).map_err(|_| FragmentError::InvalidLength)?;
        if length > self.fragment_size || length > data.len() {
            return Err(FragmentError::InvalidLength);
        }
        let new_len = HEADER
            .checked_add(offset)
            .and_then(|n| n.checked_add(length))
            .ok_or(FragmentError::MessageTooLarge)?;
        if new_len > self.capacity {
            return Err(FragmentError::MessageTooLarge);
        }
        // Netchan retires the previous assembly on a newer sequence, even
        // when the first observed fragment is missing its predecessor.
        if self.active != Some(header.sequence) {
            self.buffer.clear();
            self.buffer
                .extend_from_slice(&header.sequence.to_le_bytes());
            self.active = Some(header.sequence);
        }
        let expected = self.buffer.len() - HEADER;
        if offset != expected {
            return Err(FragmentError::WrongOffset);
        }
        self.buffer.extend_from_slice(&data[..length]);
        if length == self.fragment_size {
            return Ok(None);
        }
        self.active = None;
        self.incoming = header.sequence;
        Ok(Some(&self.buffer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_messages_borrow_the_same_allocation() {
        let mut r = FragmentReassembler::new(12, 4).unwrap();
        let allocation = r.buffer.as_ptr();
        for sequence in 1..=3 {
            let mut header = FragmentHeader {
                sequence,
                offset: 0,
                length: 4,
            };
            assert!(r.push(header, b"1234").unwrap().is_none());
            header.offset = 4;
            header.length = 3;
            assert_eq!(
                r.push(header, b"567").unwrap().unwrap().as_ptr(),
                allocation
            );
        }
    }
}
