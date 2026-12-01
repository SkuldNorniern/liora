//! Arbitrary-precision integers for `BigInt`. A value is a sign and a
//! little-endian magnitude of 32-bit limbs; `Value::BigInt` keeps the
//! decimal text, so conversions go through `parse_radix` and `to_decimal`.

use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigInt {
    neg: bool,
    mag: Vec<u32>,
}

fn trim(mut m: Vec<u32>) -> Vec<u32> {
    while m.last() == Some(&0) {
        m.pop();
    }
    m
}

fn mag_cmp(a: &[u32], b: &[u32]) -> Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

fn mag_add(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let mut carry = 0u64;
    for i in 0..a.len().max(b.len()) {
        let s = *a.get(i).unwrap_or(&0) as u64 + *b.get(i).unwrap_or(&0) as u64 + carry;
        out.push(s as u32);
        carry = s >> 32;
    }
    if carry > 0 {
        out.push(carry as u32);
    }
    trim(out)
}

// Requires a >= b.
fn mag_sub(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let mut d = a[i] as i64 - *b.get(i).unwrap_or(&0) as i64 - borrow;
        borrow = 0;
        if d < 0 {
            d += 1 << 32;
            borrow = 1;
        }
        out.push(d as u32);
    }
    trim(out)
}

fn mag_mul(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = out[i + j] as u64 + x as u64 * y as u64 + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + b.len();
        while carry > 0 {
            let t = out[k] as u64 + carry;
            out[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    trim(out)
}

fn mag_shl(a: &[u32], bits: usize) -> Vec<u32> {
    if a.is_empty() {
        return Vec::new();
    }
    let (words, rem) = (bits / 32, bits % 32);
    let mut out = vec![0u32; words];
    let mut carry = 0u32;
    for &x in a {
        if rem == 0 {
            out.push(x);
        } else {
            out.push((x << rem) | carry);
            carry = x >> (32 - rem);
        }
    }
    if carry > 0 {
        out.push(carry);
    }
    trim(out)
}

fn mag_bit_len(a: &[u32]) -> usize {
    match a.last() {
        None => 0,
        Some(top) => (a.len() - 1) * 32 + (32 - top.leading_zeros() as usize),
    }
}

fn mag_bit(a: &[u32], i: usize) -> bool {
    a.get(i / 32).is_some_and(|w| (w >> (i % 32)) & 1 == 1)
}

/// Quotient and remainder of magnitudes (`b` nonzero).
fn mag_divrem(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if mag_cmp(a, b) == Ordering::Less {
        return (Vec::new(), a.to_vec());
    }
    if b.len() == 1 {
        let d = b[0] as u64;
        let mut q = vec![0u32; a.len()];
        let mut r = 0u64;
        for i in (0..a.len()).rev() {
            let cur = (r << 32) | a[i] as u64;
            q[i] = (cur / d) as u32;
            r = cur % d;
        }
        return (trim(q), trim(vec![r as u32]));
    }
    let mut q = vec![0u32; a.len()];
    let mut r: Vec<u32> = Vec::new();
    for i in (0..mag_bit_len(a)).rev() {
        r = mag_shl(&r, 1);
        if mag_bit(a, i) {
            if r.is_empty() {
                r.push(1);
            } else {
                r[0] |= 1;
            }
        }
        if mag_cmp(&r, b) != Ordering::Less {
            r = mag_sub(&r, b);
            q[i / 32] |= 1 << (i % 32);
        }
    }
    (trim(q), r)
}

impl BigInt {
    pub fn zero() -> Self {
        BigInt { neg: false, mag: Vec::new() }
    }

    fn from_parts(neg: bool, mag: Vec<u32>) -> Self {
        let mag = trim(mag);
        let neg = neg && !mag.is_empty();
        BigInt { neg, mag }
    }

    pub fn from_i128(n: i128) -> Self {
        let mut m = n.unsigned_abs();
        let mut mag = Vec::new();
        while m > 0 {
            mag.push(m as u32);
            m >>= 32;
        }
        BigInt::from_parts(n < 0, mag)
    }

    /// The integral value of a finite float; `None` otherwise.
    pub fn from_f64(x: f64) -> Option<Self> {
        if !x.is_finite() || x.fract() != 0.0 {
            return None;
        }
        let neg = x < 0.0;
        let mut m = x.abs();
        let mut limbs = Vec::new();
        let base = 4294967296.0f64;
        while m >= 1.0 {
            let limb = m % base;
            limbs.push(limb as u32);
            m = ((m - limb) / base).floor();
        }
        Some(BigInt::from_parts(neg, limbs))
    }

    /// Parses digits in `radix` with an optional sign (no prefix, no spaces).
    pub fn parse_radix(text: &str, radix: u32) -> Option<Self> {
        let (neg, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        if digits.is_empty() {
            return None;
        }
        let mut mag: Vec<u32> = Vec::new();
        for c in digits.chars() {
            let d = c.to_digit(radix)?;
            mag = mag_mul(&mag, &[radix]);
            mag = mag_add(&mag, &[d]);
        }
        Some(BigInt::from_parts(neg, mag))
    }

    /// Decimal text, as stored in `Value::BigInt`.
    pub fn to_decimal(&self) -> String {
        self.to_radix(10)
    }

    pub fn to_radix(&self, radix: u32) -> String {
        if self.mag.is_empty() {
            return "0".to_string();
        }
        let mut digits = Vec::new();
        let mut cur = self.mag.clone();
        while !cur.is_empty() {
            let (q, r) = mag_divrem(&cur, &[radix]);
            let d = r.first().copied().unwrap_or(0);
            digits.push(std::char::from_digit(d, radix).unwrap_or('0'));
            cur = q;
        }
        if self.neg {
            digits.push('-');
        }
        digits.iter().rev().collect()
    }

    pub fn is_zero(&self) -> bool {
        self.mag.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    pub fn negate(&self) -> Self {
        BigInt::from_parts(!self.neg, self.mag.clone())
    }

    pub fn add(&self, o: &Self) -> Self {
        if self.neg == o.neg {
            return BigInt::from_parts(self.neg, mag_add(&self.mag, &o.mag));
        }
        match mag_cmp(&self.mag, &o.mag) {
            Ordering::Less => BigInt::from_parts(o.neg, mag_sub(&o.mag, &self.mag)),
            _ => BigInt::from_parts(self.neg, mag_sub(&self.mag, &o.mag)),
        }
    }

    pub fn sub(&self, o: &Self) -> Self {
        self.add(&o.negate())
    }

    pub fn mul(&self, o: &Self) -> Self {
        BigInt::from_parts(self.neg != o.neg, mag_mul(&self.mag, &o.mag))
    }

    /// Truncating division and remainder (the remainder takes the sign of the dividend).
    pub fn divrem(&self, o: &Self) -> Option<(Self, Self)> {
        if o.is_zero() {
            return None;
        }
        let (q, r) = mag_divrem(&self.mag, &o.mag);
        Some((BigInt::from_parts(self.neg != o.neg, q), BigInt::from_parts(self.neg, r)))
    }

    pub fn pow(&self, mut e: u64) -> Self {
        let mut base = self.clone();
        let mut acc = BigInt::from_i128(1);
        while e > 0 {
            if e & 1 == 1 {
                acc = acc.mul(&base);
            }
            e >>= 1;
            if e > 0 {
                base = base.mul(&base);
            }
        }
        acc
    }

    pub fn cmp_value(&self, o: &Self) -> Ordering {
        match (self.neg, o.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => mag_cmp(&self.mag, &o.mag),
            (true, true) => mag_cmp(&o.mag, &self.mag),
        }
    }

    /// Multiplies by `2^bits`, or divides for negative `bits` (rounding toward negative infinity).
    pub fn shift(&self, bits: i64) -> Self {
        if bits >= 0 {
            return BigInt::from_parts(self.neg, mag_shl(&self.mag, bits as usize));
        }
        let k = bits.unsigned_abs() as usize;
        let p = BigInt::from_parts(false, mag_shl(&[1], k));
        let (q, r) = self.divrem(&p).expect("power of two is nonzero");
        if self.neg && !r.is_zero() { q.sub(&BigInt::from_i128(1)) } else { q }
    }

    /// Two's-complement limbs of `self`, sign-extended to `len` limbs.
    fn twos(&self, len: usize) -> Vec<u32> {
        let mut m = self.mag.clone();
        m.resize(len, 0);
        if !self.neg {
            return m;
        }
        // -x = !(x - 1)
        let minus_one = mag_sub(&m, &[1]);
        let mut out: Vec<u32> = minus_one.iter().map(|w| !w).collect();
        out.resize(len, u32::MAX);
        out
    }

    fn from_twos(mut limbs: Vec<u32>) -> Self {
        let negative = limbs.last().is_some_and(|w| w & 0x8000_0000 != 0);
        if !negative {
            return BigInt::from_parts(false, limbs);
        }
        for w in limbs.iter_mut() {
            *w = !*w;
        }
        BigInt::from_parts(true, mag_add(&trim(limbs), &[1]))
    }

    fn bitwise(&self, o: &Self, op: impl Fn(u32, u32) -> u32) -> Self {
        let len = self.mag.len().max(o.mag.len()) + 1;
        let a = self.twos(len);
        let b = o.twos(len);
        let out: Vec<u32> = a.iter().zip(b.iter()).map(|(x, y)| op(*x, *y)).collect();
        BigInt::from_twos(out)
    }

    pub fn and(&self, o: &Self) -> Self {
        self.bitwise(o, |x, y| x & y)
    }

    pub fn or(&self, o: &Self) -> Self {
        self.bitwise(o, |x, y| x | y)
    }

    pub fn xor(&self, o: &Self) -> Self {
        self.bitwise(o, |x, y| x ^ y)
    }

    pub fn not(&self) -> Self {
        // ~x = -x - 1
        self.negate().sub(&BigInt::from_i128(1))
    }

    /// `BigInt.asUintN(bits, self)`: the value modulo `2^bits`.
    pub fn as_uint_n(&self, bits: u64) -> Self {
        if bits == 0 {
            return BigInt::zero();
        }
        let modulus = BigInt::from_parts(false, mag_shl(&[1], bits as usize));
        let (_, r) = self.divrem(&modulus).expect("modulus is nonzero");
        if r.neg { r.add(&modulus) } else { r }
    }

    /// `BigInt.asIntN(bits, self)`: the value modulo `2^bits` in the signed range.
    pub fn as_int_n(&self, bits: u64) -> Self {
        if bits == 0 {
            return BigInt::zero();
        }
        let u = self.as_uint_n(bits);
        let half = BigInt::from_parts(false, mag_shl(&[1], (bits - 1) as usize));
        if u.cmp_value(&half) != Ordering::Less {
            u.sub(&BigInt::from_parts(false, mag_shl(&[1], bits as usize)))
        } else {
            u
        }
    }

    /// The low 64 bits in two's complement (for `BigInt64Array` and friends).
    pub fn to_u64_wrapping(&self) -> u64 {
        let mut out = 0u64;
        for (i, w) in self.twos(2).iter().take(2).enumerate() {
            out |= (*w as u64) << (32 * i);
        }
        out
    }

    pub fn from_u64(n: u64) -> Self {
        BigInt::from_i128(n as i128)
    }

    pub fn from_i64(n: i64) -> Self {
        BigInt::from_i128(n as i128)
    }

    pub fn to_f64(&self) -> f64 {
        let mut v = 0.0f64;
        for w in self.mag.iter().rev() {
            v = v * 4294967296.0 + *w as f64;
        }
        if self.neg { -v } else { v }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> BigInt {
        BigInt::parse_radix(s, 10).unwrap()
    }

    #[test]
    fn arithmetic_matches_decimal() {
        assert_eq!(b("18446744073709551616").add(&b("1")).to_decimal(), "18446744073709551617");
        assert_eq!(b("-5").sub(&b("7")).to_decimal(), "-12");
        assert_eq!(
            b("123456789012345678901234567890").mul(&b("1000000007")).to_decimal(),
            "123456789876543201987654320198641975230"
        );
        let (q, r) = b("-7").divrem(&b("3")).unwrap();
        assert_eq!((q.to_decimal(), r.to_decimal()), ("-2".to_string(), "-1".to_string()));
        assert_eq!(b("2").pow(64).to_decimal(), "18446744073709551616");
    }

    #[test]
    fn bitwise_and_int_n() {
        assert_eq!(b("-1").and(&b("255")).to_decimal(), "255");
        assert_eq!(b("-5").or(&b("2")).to_decimal(), "-5");
        assert_eq!(b("255").as_int_n(8).to_decimal(), "-1");
        assert_eq!(b("-1").as_uint_n(8).to_decimal(), "255");
        assert_eq!(b("-1").as_uint_n(64).to_decimal(), "18446744073709551615");
        assert_eq!(b("-9").shift(-1).to_decimal(), "-5");
    }
}
