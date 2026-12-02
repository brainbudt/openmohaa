//! C ABI for the Rust subsystems. See rust/include/mohaa_rust.h for the caller
//! contract, including the validity, lifetime and aliasing of foreign storage.

#![deny(unsafe_op_in_unsafe_fn)]

mod audio;
mod cm;
mod huff;
mod lz;
mod net;
mod pak;
mod render;
mod sim;
mod skeletor;

// Link the existing no_mangle exports from dependencies.
use mohaa_net as _;
use mohaa_skeletor as _;

use std::{alloc, mem::MaybeUninit, panic, ptr, slice};

#[derive(Clone, Copy, Debug)]
#[repr(i32)]
pub enum Status {
    Ok = 0,
    InvalidArg = -1,
    Capacity = -2,
    InvalidData = -3,
    Io = -4,
    Crc = -5,
    NotFound = -6,
    Alloc = -7,
    Internal = -8,
}

type Result<T> = std::result::Result<T, Status>;

#[inline]
fn ffi(f: impl FnOnce() -> Result<()>) -> Status {
    match panic::catch_unwind(panic::AssertUnwindSafe(f)) {
        Ok(Ok(())) => Status::Ok,
        Ok(Err(status)) => status,
        Err(_) => Status::Internal,
    }
}

fn check_span<T>(data: *const T, len: usize) -> Result<()> {
    if len == 0 {
        return Ok(());
    }
    let bytes = len.checked_mul(size_of::<T>()).ok_or(Status::InvalidArg)?;
    if data.is_null()
        || !data.is_aligned()
        || bytes > isize::MAX as usize
        || data.addr().checked_add(bytes).is_none()
    {
        return Err(Status::InvalidArg);
    }
    Ok(())
}

// The caller guarantees that checked ranges refer to live storage and that
// writes are exclusive for the duration of each call.
unsafe fn input<'a>(data: *const u8, len: usize) -> Result<&'a [u8]> {
    check_span(data, len)?;
    if len == 0 {
        return Ok(&[]);
    }
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

unsafe fn bytes_mut<'a>(data: *mut u8, len: usize) -> Result<&'a mut [u8]> {
    check_span(data, len)?;
    if len == 0 {
        return Ok(&mut []);
    }
    Ok(unsafe { slice::from_raw_parts_mut(data, len) })
}

// Foreign output storage may be uninitialized. Only a codec's written prefix
// may subsequently be read as bytes.
unsafe fn byte_slots<'a>(data: *mut u8, len: usize) -> Result<&'a mut [MaybeUninit<u8>]> {
    check_span(data, len)?;
    if len == 0 {
        return Ok(&mut []);
    }
    Ok(unsafe { slice::from_raw_parts_mut(data.cast(), len) })
}

// Some other codecs still require initialized &mut [u8].
unsafe fn byte_sink<'a>(data: *mut u8, len: usize) -> Result<&'a mut [u8]> {
    let slots = unsafe { byte_slots(data, len)? };
    slots.fill(MaybeUninit::new(0));
    Ok(unsafe { slots.assume_init_mut() })
}

unsafe fn borrow<'a, T>(data: *const T) -> Result<&'a T> {
    check_span(data, 1)?;
    Ok(unsafe { &*data })
}

unsafe fn borrow_mut<'a, T>(data: *mut T) -> Result<&'a mut T> {
    check_span(data, 1)?;
    Ok(unsafe { &mut *data })
}

unsafe fn output<'a, T>(data: *mut T) -> Result<&'a mut MaybeUninit<T>> {
    unsafe { borrow_mut(data.cast()) }
}

fn write_handle<T>(out: &mut MaybeUninit<*mut T>, value: T) -> Result<()> {
    let layout = alloc::Layout::new::<T>();
    let data = if layout.size() == 0 {
        ptr::NonNull::<T>::dangling().as_ptr()
    } else {
        // Allocate with the global allocator so drop_handle can use Box.
        unsafe { alloc::alloc(layout) }.cast::<T>()
    };
    if data.is_null() {
        return Err(Status::Alloc);
    }
    unsafe { data.write(value) };
    out.write(data);
    Ok(())
}

unsafe fn drop_handle<T>(data: *mut T) -> Result<()> {
    check_span(data, 1)?;
    // Each handle is dropped once, after its last use.
    drop(unsafe { Box::from_raw(data) });
    Ok(())
}
