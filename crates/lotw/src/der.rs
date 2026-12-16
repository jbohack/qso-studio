//! Just enough DER to read callsign certificates and write certificate requests. A general
//! X.509 library would reject some of what TQSL accepts, and we only need a few fields.

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tlv<'a> {
    pub tag: u8,
    /// The whole element, header included.
    pub raw: &'a [u8],
    pub value: &'a [u8],
}

pub(crate) fn read(b: &[u8]) -> Result<(Tlv<'_>, &[u8]), String> {
    let bad = || "malformed certificate data".to_string();
    let tag = *b.first().ok_or_else(bad)?;
    if tag & 0x1f == 0x1f {
        return Err(bad()); // multi-byte tags don't occur in what we read
    }
    let first = *b.get(1).ok_or_else(bad)?;
    let (len, header) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 {
            return Err(bad());
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(2 + i).ok_or_else(bad)? as usize;
        }
        (len, 2 + n)
    };
    let end = header.checked_add(len).filter(|&e| e <= b.len()).ok_or_else(bad)?;
    Ok((Tlv { tag, raw: &b[..end], value: &b[header..end] }, &b[end..]))
}

/// The elements inside a constructed element.
pub(crate) fn children(mut b: &[u8]) -> Result<Vec<Tlv<'_>>, String> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let (t, rest) = read(b)?;
        out.push(t);
        b = rest;
    }
    Ok(out)
}

/// Dotted text for an OBJECT IDENTIFIER's value bytes.
pub(crate) fn oid_text(v: &[u8]) -> String {
    let mut parts: Vec<u64> = Vec::new();
    let mut n: u64 = 0;
    for &byte in v {
        n = (n << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            if parts.is_empty() {
                let first = (n / 40).min(2);
                parts.push(first);
                parts.push(n - first * 40);
            } else {
                parts.push(n);
            }
            n = 0;
        }
    }
    parts.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
}

/// An INTEGER's value as decimal text (serial numbers can exceed 64 bits).
pub(crate) fn int_decimal(v: &[u8]) -> String {
    let mut digits: Vec<u8> = vec![0]; // little-endian base 10
    for &byte in v {
        let mut carry = byte as u32;
        for d in digits.iter_mut() {
            let x = *d as u32 * 256 + carry;
            *d = (x % 10) as u8;
            carry = x / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    let s: String = digits.iter().rev().map(|d| (b'0' + d) as char).collect();
    let s = s.trim_start_matches('0');
    if s.is_empty() { "0".into() } else { s.into() }
}

// Writing.

pub(crate) fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = value.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes: Vec<u8> = len.to_be_bytes().iter().copied().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(value);
    out
}

pub(crate) fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

pub(crate) fn set(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x31, &parts.concat())
}

pub(crate) fn oid(dotted: &str) -> Vec<u8> {
    let nums: Vec<u64> = dotted.split('.').map(|n| n.parse().unwrap_or(0)).collect();
    let mut v = Vec::new();
    let mut push = |mut n: u64| {
        let mut bytes = vec![(n & 0x7f) as u8];
        n >>= 7;
        while n > 0 {
            bytes.push(0x80 | (n & 0x7f) as u8);
            n >>= 7;
        }
        bytes.reverse();
        v.extend(bytes);
    };
    push(nums[0] * 40 + nums.get(1).copied().unwrap_or(0));
    for &n in nums.iter().skip(2) {
        push(n);
    }
    tlv(0x06, &v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let o = oid("1.3.6.1.4.1.12348.1.1");
        let (t, rest) = read(&o).unwrap();
        assert!(rest.is_empty());
        assert_eq!(oid_text(t.value), "1.3.6.1.4.1.12348.1.1");
        assert_eq!(int_decimal(&[0x10, 0x92]), "4242");
        assert_eq!(int_decimal(&[0x00]), "0");
        assert_eq!(int_decimal(&[0x01, 0, 0, 0, 0, 0, 0, 0, 0]), "18446744073709551616");
        let long = tlv(0x04, &[7u8; 300]);
        assert_eq!(&long[..4], &[0x04, 0x82, 0x01, 0x2c]);
        assert_eq!(read(&long).unwrap().0.value.len(), 300);
        assert!(read(&[0x30, 0x05, 0x00]).is_err());
    }
}
