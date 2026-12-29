//! Exact decimal values and the rounding `Intl.NumberFormat` asks of them.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Mode> {
        Some(match text {
            "ceil" => Mode::Ceil,
            "floor" => Mode::Floor,
            "expand" => Mode::Expand,
            "trunc" => Mode::Trunc,
            "halfCeil" => Mode::HalfCeil,
            "halfFloor" => Mode::HalfFloor,
            "halfExpand" => Mode::HalfExpand,
            "halfTrunc" => Mode::HalfTrunc,
            "halfEven" => Mode::HalfEven,
            _ => return None,
        })
    }
}

/// `digits` (most significant first, no leading zero) times ten to the `scale`; zero has no digits.
#[derive(Clone, Debug, PartialEq)]
pub struct Dec {
    pub negative: bool,
    pub digits: Vec<u8>,
    pub scale: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Finite(Dec),
    Infinity(bool),
    NaN,
}

fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn pow2(n: u32) -> Vec<u8> {
    let mut digits = vec![1u8];
    for _ in 0..n {
        let mut carry = 0;
        for d in digits.iter_mut().rev() {
            let v = *d * 2 + carry;
            *d = v % 10;
            carry = v / 10;
        }
        if carry > 0 {
            digits.insert(0, carry);
        }
    }
    digits
}

fn rounds_to_infinity(dec: &Dec) -> bool {
    let size = dec.digits.len() as i64 + dec.scale;
    if size != 309 {
        return size > 309;
    }
    let mut limit = pow2(1024);
    let low = pow2(970);
    let n = limit.len();
    let mut borrow = 0i8;
    for i in (0..n).rev() {
        let l = (low.len() + i).checked_sub(n).map_or(0, |at| low[at]) as i8;
        let mut v = limit[i] as i8 - l - borrow;
        borrow = 0;
        if v < 0 {
            v += 10;
            borrow = 1;
        }
        limit[i] = v as u8;
    }
    let mut mine = dec.digits.clone();
    mine.resize(309, 0);
    mine >= limit
}

impl Value {
    pub fn parse(text: &str) -> Value {
        match text.strip_suffix('n') {
            Some(exact) => Self::parse_exact(exact),
            None => match Self::parse_exact(text) {
                Value::Finite(dec) if rounds_to_infinity(&dec) => Value::Infinity(dec.negative),
                other => other,
            },
        }
    }

    fn parse_exact(text: &str) -> Value {
        let text = text.trim_matches(is_js_space);
        if text.is_empty() {
            return Value::Finite(Dec::zero());
        }
        let (negative, body) = match text.as_bytes()[0] {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        if body == "Infinity" {
            return Value::Infinity(negative);
        }
        if text.len() > 2 && !text.starts_with(['-', '+']) {
            let radix = match &text[..2] {
                "0x" | "0X" => 16,
                "0o" | "0O" => 8,
                "0b" | "0B" => 2,
                _ => 0,
            };
            if radix != 0 {
                return match radix_digits(&text[2..], radix) {
                    Some(d) => Value::Finite(d),
                    None => Value::NaN,
                };
            }
        }
        let (mantissa, exponent) = match body.find(['e', 'E']) {
            Some(at) => match body[at + 1..].parse::<i64>() {
                Ok(e) if !body[at + 1..].is_empty() && !body[at + 1..].starts_with("+-") => (&body[..at], e),
                _ => return Value::NaN,
            },
            None => (body, 0),
        };
        let (int, frac) = match mantissa.split_once('.') {
            Some((i, f)) => (i, f),
            None => (mantissa, ""),
        };
        if (int.is_empty() && frac.is_empty()) || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return Value::NaN;
        }
        let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
        let scale = exponent - frac.len() as i64;
        let lead = digits.iter().take_while(|d| **d == 0).count();
        digits.drain(..lead);
        let mut dec = Dec { negative, digits, scale };
        dec.normalize();
        Value::Finite(dec)
    }
}

fn radix_digits(text: &str, radix: u32) -> Option<Dec> {
    if text.is_empty() {
        return None;
    }
    let mut digits: Vec<u8> = Vec::new();
    for c in text.chars() {
        let mut carry = c.to_digit(radix)?;
        for d in digits.iter_mut().rev() {
            let v = u32::from(*d) * radix + carry;
            *d = (v % 10) as u8;
            carry = v / 10;
        }
        while carry > 0 {
            digits.insert(0, (carry % 10) as u8);
            carry /= 10;
        }
    }
    let mut dec = Dec { negative: false, digits, scale: 0 };
    dec.normalize();
    Some(dec)
}

#[derive(PartialEq, Clone, Copy)]
enum Rest {
    Zero,
    Below,
    Half,
    Above,
}

impl Dec {
    pub fn zero() -> Dec {
        Dec { negative: false, digits: Vec::new(), scale: 0 }
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    fn normalize(&mut self) {
        while self.digits.last() == Some(&0) {
            self.digits.pop();
            self.scale += 1;
        }
        if self.digits.is_empty() {
            self.scale = 0;
        }
    }

    /// Power of ten of the leading digit; zero counts as 0.
    pub fn magnitude(&self) -> i64 {
        if self.is_zero() { 0 } else { self.scale + self.digits.len() as i64 - 1 }
    }

    pub fn shift(&mut self, by: i64) {
        if !self.is_zero() {
            self.scale += by;
        }
    }

    /// Rounds to a multiple of `increment` times ten to the `position`.
    pub fn round(&mut self, position: i64, increment: u32, mode: Mode) {
        if self.is_zero() {
            return;
        }
        let keep = self.scale.saturating_sub(position);
        let (mut kept, rest) = if keep >= 0 {
            let mut k = self.digits.clone();
            k.extend(std::iter::repeat_n(0, keep as usize));
            (k, Rest::Zero)
        } else {
            let cut = (-keep) as usize;
            if cut > self.digits.len() {
                (Vec::new(), Rest::Below)
            } else {
                let at = self.digits.len() - cut;
                let tail = &self.digits[at..];
                let rest = if tail.iter().all(|d| *d == 0) {
                    Rest::Zero
                } else if tail[0] > 5 || (tail[0] == 5 && tail[1..].iter().any(|d| *d != 0)) {
                    Rest::Above
                } else if tail[0] == 5 {
                    Rest::Half
                } else {
                    Rest::Below
                };
                (self.digits[..at].to_vec(), rest)
            }
        };
        let (quotient_odd, a) = divmod(&kept, increment);
        let inc = u64::from(increment);
        let twice = 2 * u64::from(a);
        let exact = a == 0 && rest == Rest::Zero;
        let tie = match rest {
            Rest::Zero => twice == inc,
            Rest::Half => twice + 1 == inc,
            _ => false,
        };
        let above_half = match rest {
            Rest::Zero => twice > inc,
            Rest::Below => twice >= inc,
            Rest::Half => twice + 1 > inc,
            Rest::Above => twice + 1 >= inc,
        };
        let positive = !self.negative;
        let up = if exact {
            false
        } else {
            match mode {
                Mode::Ceil => positive,
                Mode::Floor => !positive,
                Mode::Expand => true,
                Mode::Trunc => false,
                Mode::HalfCeil => if tie { positive } else { above_half },
                Mode::HalfFloor => if tie { !positive } else { above_half },
                Mode::HalfExpand => tie || above_half,
                Mode::HalfTrunc => !tie && above_half,
                Mode::HalfEven => if tie { quotient_odd } else { above_half },
            }
        };
        let mut sub = Vec::new();
        subtract_small(&mut kept, a);
        if up {
            add_small(&mut kept, increment);
        }
        sub.append(&mut kept);
        let lead = sub.iter().take_while(|d| **d == 0).count();
        sub.drain(..lead);
        self.digits = sub;
        self.scale = position;
        self.normalize();
    }

    /// Integer digits and fraction digits as text, without a sign.
    pub fn plain(&self) -> (String, String) {
        if self.is_zero() {
            return ("0".into(), String::new());
        }
        let len = self.digits.len() as i64;
        let text: String = self.digits.iter().map(|d| (b'0' + d) as char).collect();
        if self.scale >= 0 {
            (format!("{text}{}", "0".repeat(self.scale as usize)), String::new())
        } else if -self.scale >= len {
            ("0".into(), format!("{}{text}", "0".repeat((-self.scale - len) as usize)))
        } else {
            let at = (len + self.scale) as usize;
            (text[..at].to_string(), text[at..].to_string())
        }
    }
}

fn divmod(digits: &[u8], by: u32) -> (bool, u32) {
    let mut rem = 0u64;
    let mut last = 0u64;
    for d in digits {
        let cur = rem * 10 + u64::from(*d);
        last = cur / u64::from(by);
        rem = cur % u64::from(by);
    }
    (last % 2 == 1, rem as u32)
}

fn subtract_small(digits: &mut Vec<u8>, mut by: u32) {
    if digits.is_empty() {
        return;
    }
    let mut i = digits.len();
    while by > 0 && i > 0 {
        i -= 1;
        let d = u32::from(digits[i]);
        let sub = by % 10;
        by /= 10;
        if d >= sub {
            digits[i] = (d - sub) as u8;
        } else {
            digits[i] = (d + 10 - sub) as u8;
            by += 1;
        }
    }
}

fn add_small(digits: &mut Vec<u8>, mut by: u32) {
    let mut i = digits.len();
    let mut carry = 0;
    while by > 0 || carry > 0 {
        let add = by % 10 + carry;
        by /= 10;
        if i == 0 {
            digits.insert(0, 0);
            i = 1;
        }
        i -= 1;
        let v = u32::from(digits[i]) + add;
        digits[i] = (v % 10) as u8;
        carry = v / 10;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Dec {
        match Value::parse(text) {
            Value::Finite(d) => d,
            other => panic!("{other:?}"),
        }
    }

    fn rounded(text: &str, position: i64, increment: u32, mode: Mode) -> String {
        let mut d = dec(text);
        d.round(position, increment, mode);
        let (i, f) = d.plain();
        format!("{}{i}{}{f}", if d.negative { "-" } else { "" }, if f.is_empty() { "" } else { "." })
    }

    #[test]
    fn parses_literals() {
        assert_eq!(Value::parse("NaN"), Value::NaN);
        let barely = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497792";
        let almost = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497791";
        assert_eq!(Value::parse(barely), Value::Infinity(false));
        assert!(matches!(Value::parse(almost), Value::Finite(_)));
        assert!(matches!(Value::parse(&format!("{barely}n")), Value::Finite(_)));
        assert_eq!(Value::parse("-Infinity"), Value::Infinity(true));
        assert_eq!(dec("1e3").plain().0, "1000");
        assert_eq!(dec("0x10").plain().0, "16");
        assert_eq!(dec("1.5e-1").plain(), ("0".into(), "15".into()));
        assert_eq!(Value::parse("1e"), Value::NaN);
    }

    #[test]
    fn rounds_by_mode() {
        assert_eq!(rounded("1.005", -2, 1, Mode::HalfExpand), "1.01");
        assert_eq!(rounded("2.5", 0, 1, Mode::HalfEven), "2");
        assert_eq!(rounded("3.5", 0, 1, Mode::HalfEven), "4");
        assert_eq!(rounded("-2.5", 0, 1, Mode::HalfCeil), "-2");
        assert_eq!(rounded("-2.5", 0, 1, Mode::HalfFloor), "-3");
        assert_eq!(rounded("-2.1", 0, 1, Mode::Ceil), "-2");
        assert_eq!(rounded("2.1", 0, 1, Mode::Expand), "3");
        assert_eq!(rounded("0.0009", -2, 1, Mode::Expand), "0.01");
        assert_eq!(rounded("1234", 2, 1, Mode::HalfExpand), "1200");
        assert_eq!(rounded("1.23", -2, 5, Mode::HalfExpand), "1.25");
        assert_eq!(rounded("1.22", -2, 5, Mode::HalfExpand), "1.2");
        assert_eq!(rounded("999.9", 0, 1, Mode::HalfExpand), "1000");
    }
}
