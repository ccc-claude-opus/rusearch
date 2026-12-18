//! varint（LEB128）與小工具。

#[inline]
pub fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// 從 `buf[*pos..]` 讀一個 varint，前進 `pos`。資料壞掉時回傳 0 並把 pos 移到結尾。
#[inline]
pub fn get(buf: &[u8], pos: &mut usize) -> u64 {
    let mut v: u64 = 0;
    let mut shift = 0;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b < 0x80 {
            return v;
        }
        shift += 7;
        if shift > 63 {
            break;
        }
    }
    *pos = buf.len();
    v
}

#[inline]
pub fn get32(buf: &[u8], pos: &mut usize) -> u32 {
    get(buf, pos) as u32
}

/// 略過 `n` 個 varint。
#[inline]
pub fn skip(buf: &[u8], pos: &mut usize, n: usize) {
    let mut left = n;
    while left > 0 && *pos < buf.len() {
        if buf[*pos] < 0x80 {
            left -= 1;
        }
        *pos += 1;
    }
}

#[inline]
pub fn put_u32le(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn put_u64le(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[inline]
pub fn u32le(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(buf[at..at + 4].try_into().unwrap())
}

#[inline]
pub fn u64le(buf: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(buf[at..at + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let vals = [0u64, 1, 127, 128, 300, 16384, u32::MAX as u64, u64::MAX];
        let mut b = Vec::new();
        for &v in &vals {
            put(&mut b, v);
        }
        let mut p = 0;
        for &v in &vals {
            assert_eq!(get(&b, &mut p), v);
        }
        assert_eq!(p, b.len());
        let mut p = 0;
        skip(&b, &mut p, 4);
        assert_eq!(get(&b, &mut p), 300);
    }
}
