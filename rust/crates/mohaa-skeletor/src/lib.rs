//! OpenMoHAA's skeletal mesh and animation formats and CPU vertex transforms.
pub mod cache;
pub mod formats;
pub mod keyframes;
pub mod pose;
pub mod skinning;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn take<'a>(input: &mut &'a [u8], bytes: usize) -> Result<&'a [u8]> {
    let (head, rest) = input
        .split_at_checked(bytes)
        .ok_or(Error("truncated record"))?;
    *input = rest;
    Ok(head)
}
pub(crate) fn size(count: usize, stride: usize) -> Result<usize> {
    count
        .checked_mul(stride)
        .ok_or(Error("record size overflow"))
}
// Used only on fixed-size, already bounds-checked records.
pub(crate) fn int(b: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
pub(crate) fn count(b: &[u8], at: usize) -> Result<usize> {
    usize::try_from(int(b, at)).map_err(|_| Error("negative count or offset"))
}
pub(crate) fn floats<const N: usize>(b: &[u8], at: usize) -> [f32; N] {
    std::array::from_fn(|i| f32::from_bits(int(b, at + 4 * i) as u32))
}

mod ffi;
