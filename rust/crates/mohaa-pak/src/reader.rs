use std::cell::RefCell;
use std::io::{self, Read, Seek, SeekFrom};
use std::mem::MaybeUninit;

use crc32fast::Hasher;
use flate2::{Decompress, FlushDecompress, Status};

use crate::{StorageMethod, invalid};

thread_local! {
    static INFLATE_SCRATCH: RefCell<Option<Decompress>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EntrySpec {
    pub method: StorageMethod,
    pub size: usize,
    pub crc32: u32,
}

/// A reader over one entry. Stored reads copy directly from the mapped archive.
/// Deflate streams verify CRC and size at EOF and when first sought backwards.
/// Use the archive's whole-entry methods to verify a stored entry's CRC.
pub struct MohaaReader<'a> {
    contents: Contents<'a>,
    position: u64,
    size: u64,
}

enum Contents<'a> {
    Stored(&'a [u8]),
    Streaming(Inflater<'a>),
    Buffered(Vec<u8>),
}

impl<'a> MohaaReader<'a> {
    pub(crate) fn new(spec: EntrySpec, data: &'a [u8]) -> Self {
        let contents = match spec.method {
            StorageMethod::Stored => Contents::Stored(data),
            StorageMethod::Deflate => Contents::Streaming(Inflater::new(spec, data)),
        };
        Self {
            contents,
            position: 0,
            size: spec.size as u64,
        }
    }

    /// On success, the returned prefix is initialized.
    pub fn read_uninit(&mut self, output: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        let count = match &mut self.contents {
            Contents::Stored(data) => copy_at(data, self.position, output),
            Contents::Buffered(data) => copy_at(data, self.position, output),
            Contents::Streaming(stream) if !output.is_empty() => stream.read(output)?,
            Contents::Streaming(_) => 0,
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Read for MohaaReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.read_uninit(output_slots(output))
    }
}

// All consumers of this private conversion only write initialized bytes.
pub(super) fn output_slots(output: &mut [u8]) -> &mut [MaybeUninit<u8>] {
    unsafe { std::slice::from_raw_parts_mut(output.as_mut_ptr().cast(), output.len()) }
}

fn copy_at(data: &[u8], position: u64, output: &mut [MaybeUninit<u8>]) -> usize {
    let start = position.min(data.len() as u64) as usize;
    let count = output.len().min(data.len() - start);
    output[..count].write_copy_of_slice(&data[start..start + count]);
    count
}

/// Maximum uncompressed entry size materialized in memory on backward seek.
/// Larger entries rewind by restarting the streaming inflater with bounded scratch.
const MAX_SEEK_BUFFER_BYTES: u64 = 64 * 1024 * 1024;

impl Seek for MohaaReader<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(target) => Some(target),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid PK3 seek target"))?;

        if let Contents::Streaming(stream) = &mut self.contents {
            let target_in_entry = target.min(self.size);
            if target_in_entry < stream.decoder.total_out() {
                if self.size <= MAX_SEEK_BUFFER_BYTES {
                    // Replay once into the final buffer. Forward-only readers never
                    // allocate it, and random readers never replay a second time.
                    self.contents =
                        Contents::Buffered(read_all(stream.spec, stream.input, &mut None)?);
                } else {
                    // Bound memory on oversized entries by restarting the stream.
                    *stream = Inflater::new(stream.spec, stream.input);
                    self.position = 0;
                    let mut discard = [MaybeUninit::uninit(); 65536];
                    while stream.decoder.total_out() < target_in_entry {
                        let room = (target_in_entry - stream.decoder.total_out()) as usize;
                        let chunk = room.min(discard.len());
                        self.position += stream.read(&mut discard[..chunk])? as u64;
                    }
                }
            } else if target_in_entry > stream.decoder.total_out() {
                let mut discard = [MaybeUninit::uninit(); 65536];
                while stream.decoder.total_out() < target_in_entry {
                    let room = (target_in_entry - stream.decoder.total_out()) as usize;
                    let chunk = room.min(discard.len());
                    self.position += stream.read(&mut discard[..chunk])? as u64;
                }
            }
        }
        self.position = target;
        Ok(target)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.position)
    }
}

pub(crate) fn read_all(
    spec: EntrySpec,
    data: &[u8],
    worker: &mut Option<Decompress>,
) -> io::Result<Vec<u8>> {
    if spec.method == StorageMethod::Stored {
        verify_crc(spec, crc32fast::hash(data))?;
        return Ok(data.to_vec());
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(spec.size)
        .map_err(io::Error::other)?;
    // A whole-entry decode can write to spare capacity directly.
    let decoder = match worker {
        Some(decoder) => {
            decoder.reset(false);
            decoder
        }
        None => worker.insert(Decompress::new(false)),
    };
    let status = decoder
        .decompress_vec(data, &mut output, FlushDecompress::Finish)
        .map_err(|_| invalid("invalid PK3 deflate stream"))?;
    verify_end(spec, data, decoder, status)?;
    verify_crc(spec, crc32fast::hash(&output))?;
    Ok(output)
}

pub(crate) fn read_into(
    spec: EntrySpec,
    data: &[u8],
    output: &mut [MaybeUninit<u8>],
) -> io::Result<()> {
    if output.len() != spec.size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "incorrect PK3 output buffer size",
        ));
    }
    match spec.method {
        StorageMethod::Stored => {
            output.write_copy_of_slice(data);
        }
        StorageMethod::Deflate => {
            INFLATE_SCRATCH.with_borrow_mut(|slot| -> io::Result<()> {
                let decoder = match slot {
                    Some(decoder) => {
                        decoder.reset(false);
                        decoder
                    }
                    None => slot.insert(Decompress::new(false)),
                };
                let status = decoder
                    .decompress_uninit(data, output, FlushDecompress::Finish)
                    .map_err(|_| invalid("invalid PK3 deflate stream"))?;
                verify_end(spec, data, decoder, status)
            })?;
        }
    }
    // Stored copied the entire entry, or verify_end checked total_out == output.len().
    verify_crc(spec, crc32fast::hash(unsafe { output.assume_init_ref() }))
}

struct Inflater<'a> {
    spec: EntrySpec,
    input: &'a [u8],
    decoder: Decompress,
    crc: Hasher,
    verified: bool,
    failed: bool,
}

impl<'a> Inflater<'a> {
    fn new(spec: EntrySpec, input: &'a [u8]) -> Self {
        Self {
            spec,
            input,
            decoder: Decompress::new(false),
            crc: Hasher::new(),
            verified: false,
            failed: false,
        }
    }

    fn read(&mut self, output: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        if self.failed {
            return Err(invalid("PK3 deflate reader has failed"));
        }
        if self.verified {
            return Ok(0);
        }

        let result = self.read_chunk(output);
        self.failed = result.is_err();
        result
    }

    fn read_chunk(&mut self, output: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        let before = self.decoder.total_out() as usize;
        let limit = output.len().min(self.spec.size - before);
        let mut status = Status::Ok;
        let mut written = 0;
        if limit != 0 {
            while written == 0 && status != Status::StreamEnd {
                status = self.step(&mut output[..limit])?;
                written = self.decoder.total_out() as usize - before;
            }
            // total_out advanced by exactly this initialized prefix.
            self.crc
                .update(unsafe { output[..written].assume_init_ref() });
        }

        if self.decoder.total_out() == self.spec.size as u64 {
            // The last byte can fill the caller's slice before the end marker.
            // An extra output byte here would exceed the central-directory size.
            while status != Status::StreamEnd {
                status = self.step(&mut [MaybeUninit::uninit()])?;
                if self.decoder.total_out() != self.spec.size as u64 {
                    return Err(invalid("PK3 deflate entry exceeds its declared size"));
                }
            }
        }

        if status == Status::StreamEnd {
            verify_end(self.spec, self.input, &self.decoder, status)?;
            verify_crc(self.spec, self.crc.clone().finalize())?;
            self.verified = true;
        }
        Ok(written)
    }

    fn step(&mut self, output: &mut [MaybeUninit<u8>]) -> io::Result<Status> {
        let before_in = self.decoder.total_in();
        let before_out = self.decoder.total_out();
        let status = self
            .decoder
            .decompress_uninit(
                &self.input[before_in as usize..],
                output,
                FlushDecompress::None,
            )
            .map_err(|_| invalid("invalid PK3 deflate stream"))?;
        if status != Status::StreamEnd
            && self.decoder.total_in() == before_in
            && self.decoder.total_out() == before_out
        {
            return Err(invalid("truncated PK3 deflate stream"));
        }
        Ok(status)
    }
}

fn verify_end(
    spec: EntrySpec,
    input: &[u8],
    decoder: &Decompress,
    status: Status,
) -> io::Result<()> {
    if status != Status::StreamEnd
        || decoder.total_out() != spec.size as u64
        || decoder.total_in() != input.len() as u64
    {
        return Err(invalid("inconsistent PK3 deflate stream length"));
    }
    Ok(())
}

fn verify_crc(spec: EntrySpec, actual: u32) -> io::Result<()> {
    if actual != spec.crc32 {
        return Err(invalid("PK3 entry CRC32 mismatch"));
    }
    Ok(())
}
