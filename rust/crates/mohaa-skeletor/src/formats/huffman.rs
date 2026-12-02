// Fixed SKC v14 message codes, generated with Huff_addRef and msg_hData in
// code/qcommon. The highest set bit marks the length, low bit is read first.
const CODES: [u16; 256] = [
    6, 59, 200, 236, 417, 273, 144, 127, 53, 180, 233, 139, 147, 109, 313, 684, 165, 600, 1008,
    1016, 1501, 2035, 1579, 1827, 756, 1421, 1195, 1891, 1515, 323, 591, 468, 119, 1235, 580, 1741,
    1989, 2041, 1805, 1997, 660, 1452, 1075, 1044, 1649, 1776, 1012, 376, 167, 451, 495, 919, 339,
    433, 525, 865, 519, 753, 921, 1425, 1315, 700, 836, 1523, 463, 208, 252, 132, 289, 337, 640,
    624, 829, 1123, 1751, 1905, 925, 1707, 1479, 1843, 812, 1181, 1387, 1899, 1491, 1393, 1507,
    1587, 1239, 1739, 880, 680, 711, 773, 747, 472, 755, 316, 939, 911, 663, 176, 321, 847, 92,
    296, 701, 708, 408, 655, 268, 435, 389, 396, 327, 377, 217, 192, 279, 281, 331, 481, 419, 371,
    367, 232, 136, 229, 95, 169, 204, 253, 271, 387, 257, 391, 359, 487, 343, 372, 971, 964, 641,
    589, 817, 1379, 896, 2007, 1067, 1349, 1131, 1085, 1835, 1273, 1251, 1605, 1323, 1073, 2027,
    1465, 788, 1529, 1331, 1068, 1757, 1473, 1821, 1489, 824, 1121, 1763, 1861, 1643, 1229, 1227,
    1357, 568, 1985, 1597, 1980, 1221, 1964, 2019, 1689, 2003, 1556, 1539, 1468, 1693, 1921, 1635,
    1165, 340, 771, 349, 96, 137, 1991, 1799, 440, 1009, 1580, 1093, 1027, 1309, 1477, 1869, 1053,
    512, 1977, 1245, 1409, 1293, 1209, 1485, 1940, 1469, 1428, 1933, 1368, 1981, 1217, 2013, 1272,
    721, 657, 1177, 1784, 1059, 1137, 1747, 1937, 201, 1585, 1287, 1633, 1571, 280, 1541, 1729,
    1495, 1264, 1733, 1792, 2001, 1960, 1565, 3328, 1029, 1880, 1785, 1448, 1721, 1677, 175, 100,
];
use crate::{Error, Result};

const fn table() -> [(u8, u8); 2048] {
    let mut out = [(0, 0); 2048];
    let mut symbol = 0;
    while symbol < CODES.len() {
        let code = CODES[symbol];
        let n = code.ilog2() as u8;
        let mut i = (code ^ (1 << n)) as usize;
        while i < out.len() {
            out[i] = (symbol as u8, n);
            i += 1 << n;
        }
        symbol += 1;
    }
    out
}
static DECODE: [(u8, u8); 2048] = table();

pub(super) struct Message<'a> {
    data: &'a [u8],
    bit: usize,
}
impl<'a> Message<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }
    pub fn byte(&mut self) -> Result<u8> {
        let p = self.bit / 8;
        let b = self.data.get(p..).ok_or(Error("truncated SKC bitstream"))?;
        let window = if let [a, b, c, ..] = b {
            u32::from_le_bytes([*a, *b, *c, 0])
        } else {
            u32::from(b.first().copied().unwrap_or(0))
                | u32::from(b.get(1).copied().unwrap_or(0)) << 8
        };
        let (symbol, len) = DECODE[((window >> (self.bit % 8)) & 2047) as usize];
        if len == 0 {
            return Err(Error("invalid Huffman symbol"));
        }
        self.bit = self
            .bit
            .checked_add(len as usize)
            .ok_or(Error("bit offset overflow"))?;
        if self.bit.div_ceil(8) > self.data.len() {
            return Err(Error("truncated SKC bitstream"));
        }
        Ok(symbol)
    }
    pub fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0; N];
        for x in &mut b {
            *x = self.byte()?;
        }
        Ok(b)
    }
    pub fn short(&mut self) -> Result<usize> {
        usize::try_from(i16::from_le_bytes(self.bytes()?)).map_err(|_| Error("negative SKC short"))
    }
    pub fn floats<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut v = [0.; N];
        for x in &mut v {
            *x = f32::from_le_bytes(self.bytes()?);
        }
        Ok(v)
    }
}
