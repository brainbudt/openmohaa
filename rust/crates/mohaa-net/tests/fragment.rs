use mohaa_net::fragment::*;

fn send<'a>(
    r: &'a mut FragmentReassembler,
    sequence: u32,
    offset: i32,
    bytes: &[u8],
) -> Result<Option<&'a [u8]>, FragmentError> {
    r.push(
        FragmentHeader {
            sequence,
            offset,
            length: bytes.len() as i16,
        },
        bytes,
    )
}

#[test]
fn ordered_in_place_even_after_missing_or_duplicate_fragment() {
    let mut r = FragmentReassembler::new(32, 3).unwrap();
    assert_eq!(send(&mut r, 1, 3, b"def"), Err(FragmentError::WrongOffset));
    assert_eq!(send(&mut r, 1, 0, b"abc"), Ok(None));
    assert_eq!(send(&mut r, 1, 0, b"abc"), Err(FragmentError::WrongOffset));
    assert_eq!(send(&mut r, 1, 6, b"z"), Err(FragmentError::WrongOffset));
    assert_eq!(send(&mut r, 1, 3, b"def"), Ok(None));
    assert_eq!(
        send(&mut r, 1, 6, b"!").unwrap().unwrap(),
        b"\x01\0\0\0abcdef!"
    );
    assert_eq!(r.incoming_sequence(), 1);
    assert_eq!(send(&mut r, 1, 6, b"!"), Err(FragmentError::OutOfOrder));
}

#[test]
fn complete_message_always_fits_with_header() {
    for over in 1..=4 {
        let mut r = FragmentReassembler::new(12, 16).unwrap();
        // Payload alone still fits the nominal C receive buffer in all four cases.
        assert_eq!(
            send(&mut r, 1, 0, &vec![0; 8 + over]),
            Err(FragmentError::MessageTooLarge)
        );
        assert_eq!(r.incoming_sequence(), 0);
        assert_eq!(send(&mut r, 1, 0, &[7; 8]).unwrap().unwrap().len(), 12);
    }
    let mut r = FragmentReassembler::new(8, 4).unwrap();
    assert_eq!(send(&mut r, 1234, 0, b"abcd"), Ok(None));
    assert_eq!(
        send(&mut r, 1234, 4, b"x"),
        Err(FragmentError::MessageTooLarge)
    );
    assert_eq!(
        send(&mut r, 1234, 4, b"").unwrap().unwrap(),
        b"\xd2\x04\0\0abcd"
    );
}

#[test]
fn rejects_bad_configuration_and_malformed_headers() {
    for cap in [0, 3, MAX_MSGLEN + 1, usize::MAX] {
        assert!(matches!(
            FragmentReassembler::new(cap, 4),
            Err(FragmentError::InvalidCapacity)
        ));
    }
    assert!(FragmentReassembler::new(4, 0).is_err());
    let mut r = FragmentReassembler::new(4, 4).unwrap();
    for length in [-1, 1, 5] {
        assert_eq!(
            r.push(
                FragmentHeader {
                    sequence: 1,
                    offset: 0,
                    length
                },
                &[]
            ),
            Err(FragmentError::InvalidLength)
        );
    }
    assert_eq!(
        send(&mut r, 1, 0, b"12345"),
        Err(FragmentError::InvalidLength)
    );
    assert_eq!(send(&mut r, 1, -1, b""), Err(FragmentError::WrongOffset));
    assert_eq!(send(&mut r, 0, 0, b""), Err(FragmentError::OutOfOrder));
    assert_eq!(
        send(&mut r, 1 << 31, 0, b""),
        Err(FragmentError::InvalidSequence)
    );
    assert_eq!(
        r.push(
            FragmentHeader {
                sequence: 1,
                offset: 0,
                length: 0
            },
            b"ignored"
        )
        .unwrap()
        .unwrap(),
        1u32.to_le_bytes()
    );
}

#[test]
fn newer_sequence_replaces_partial_assembly() {
    let mut r = FragmentReassembler::new(32, 2).unwrap();
    assert_eq!(send(&mut r, 7, 0, b"no"), Ok(None));
    assert_eq!(send(&mut r, 8, 0, b"ok"), Ok(None));
    assert_eq!(send(&mut r, 7, 2, b"!"), Err(FragmentError::OutOfOrder));
    assert_eq!(send(&mut r, 8, 2, b"!").unwrap().unwrap(), b"\x08\0\0\0ok!");
    assert_eq!(send(&mut r, 9, 0, b"--"), Ok(None));
    r.accept_unfragmented(10).unwrap();
    assert_eq!(send(&mut r, 9, 2, b"!"), Err(FragmentError::OutOfOrder));
}

#[test]
fn later_sequence_with_missing_prefix_retires_previous_assembly() {
    let mut r = FragmentReassembler::new(12, 4).unwrap();
    assert_eq!(send(&mut r, 5, 0, b"1234"), Ok(None));
    assert_eq!(send(&mut r, 7, 4, b"oo"), Err(FragmentError::WrongOffset));
    assert_eq!(send(&mut r, 5, 4, b"zz"), Err(FragmentError::OutOfOrder));
    assert_eq!(send(&mut r, 7, 0, b"abcd"), Ok(None));
    assert_eq!(
        send(&mut r, 7, 4, b"oo").unwrap().unwrap(),
        b"\x07\0\0\0abcdoo"
    );
}

#[test]
fn matches_reference_packetization_across_boundaries() {
    for step in [1, 17, REMOTE_FRAGMENT_SIZE, LOOPBACK_FRAGMENT_SIZE] {
        let mut r = FragmentReassembler::new(MAX_MSGLEN, step).unwrap();
        for (i, len) in [0, 1, step - 1, step, step + 1, 3 * step, MAX_MSGLEN - 4]
            .into_iter()
            .enumerate()
        {
            let seq = i as u32 + 1;
            let body: Vec<_> = (0..len).map(|x| (x ^ (x >> 8)) as u8).collect();
            let mut frames = body.chunks_exact(step);
            for (j, frame) in frames.by_ref().enumerate() {
                assert!(
                    send(&mut r, seq, (j * step) as i32, frame)
                        .unwrap()
                        .is_none()
                );
            }
            let tail = frames.remainder();
            let got = send(&mut r, seq, (len - tail.len()) as i32, tail)
                .unwrap()
                .unwrap();
            assert_eq!(&got[..4], seq.to_le_bytes());
            assert_eq!(&got[4..], body);
        }
    }
}

#[test]
fn caller_owned_packet_handles_overlap_truncation_and_empty_terminator() {
    use std::mem::MaybeUninit;
    for offset in [8, 10, 12] {
        for step in [4, 8, 16] {
            for tail in 0..step {
                let mut saved = [MaybeUninit::uninit(); 32];
                let mut packet = [MaybeUninit::uninit(); 64];
                let mut prefix = 0;
                let mut header = FragmentHeader {
                    sequence: 0x123456,
                    offset: 0,
                    length: step as i16,
                };
                for i in 0..step {
                    packet[offset + i].write(i as u8);
                }
                assert_eq!(
                    assemble_packet(
                        header,
                        step,
                        &mut prefix,
                        &mut saved,
                        &mut packet,
                        offset,
                        offset + step
                    ),
                    Ok(None)
                );
                assert_eq!(prefix, step);
                header.offset = step as i32;
                header.length = tail as i16;
                for i in 0..tail {
                    packet[offset + i].write((step + i) as u8);
                }
                assert_eq!(
                    assemble_packet(
                        header,
                        step,
                        &mut prefix,
                        &mut saved,
                        &mut packet,
                        offset,
                        offset + tail - 1
                    ),
                    Err(FragmentError::InvalidLength)
                );
                assert_eq!(prefix, step);
                let n = assemble_packet(
                    header,
                    step,
                    &mut prefix,
                    &mut saved,
                    &mut packet,
                    offset,
                    offset + tail,
                )
                .unwrap()
                .unwrap();
                let actual: Vec<_> = packet[..n]
                    .iter()
                    .map(|b| unsafe { b.assume_init() })
                    .collect();
                let expected: Vec<_> = header
                    .sequence
                    .to_le_bytes()
                    .into_iter()
                    .chain(0..(step + tail) as u8)
                    .collect();
                assert_eq!(actual, expected);
                assert_eq!(prefix, 0);
            }
        }
    }
}

#[test]
fn caller_owned_packet_checks_capacity_including_sequence() {
    use std::mem::MaybeUninit;
    let mut saved = [MaybeUninit::new(0); 12];
    let mut packet = [MaybeUninit::new(0); 12];
    for length in 1..=4 {
        let mut prefix = 8;
        let header = FragmentHeader {
            sequence: 1,
            offset: 8,
            length,
        };
        assert_eq!(
            assemble_packet(header, 8, &mut prefix, &mut saved, &mut packet, 4, 12),
            Err(FragmentError::MessageTooLarge)
        );
        assert_eq!(prefix, 8);
    }
}

#[test]
fn older_unfragmented_delivery_preserves_newer_prefix() {
    let mut r = FragmentReassembler::new(12, 4).unwrap();
    assert_eq!(send(&mut r, 9, 0, b"keep"), Ok(None));
    r.accept_unfragmented(8).unwrap();
    assert_eq!(send(&mut r, 8, 0, b"old"), Err(FragmentError::OutOfOrder));
    assert_eq!(send(&mut r, 9, 0, b"copy"), Err(FragmentError::WrongOffset));
    assert_eq!(send(&mut r, 9, 4, b"").unwrap().unwrap(), b"\x09\0\0\0keep");
}

#[test]
fn caller_owned_partial_checks_budget_before_copying() {
    use std::mem::MaybeUninit;
    // The extra byte in the UDP receive buffer detects truncated datagrams.
    // It is never available for assembly, even while waiting for a terminator.
    let mut packet = vec![MaybeUninit::new(1); MAX_MSGLEN + 1];
    let mut saved = vec![MaybeUninit::new(0); MAX_MSGLEN];
    let mut prefix = MAX_MSGLEN - 4 - REMOTE_FRAGMENT_SIZE + 1;
    let h = FragmentHeader {
        sequence: 7,
        offset: prefix as i32,
        length: REMOTE_FRAGMENT_SIZE as i16,
    };
    assert_eq!(
        assemble_packet(
            h,
            REMOTE_FRAGMENT_SIZE,
            &mut prefix,
            &mut saved,
            &mut packet,
            12,
            12 + REMOTE_FRAGMENT_SIZE
        ),
        Err(FragmentError::MessageTooLarge)
    );
    assert_eq!(prefix, h.offset as usize);
    assert_eq!(unsafe { saved[prefix].assume_init() }, 0);
    let mut prefix = 0;
    let h = FragmentHeader {
        offset: 0,
        length: 5,
        ..h
    };
    assert_eq!(
        assemble_packet(h, 4, &mut prefix, &mut saved, &mut packet, 8, 13),
        Err(FragmentError::InvalidLength)
    );
    assert_eq!(prefix, 0);
}
