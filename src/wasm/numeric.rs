//! Numeric operators on WebAssembly values, with the spec's trapping,
//! NaN, and rounding rules.

use super::decode::ValType;

/// A WebAssembly value. Floats keep their bit patterns so NaN payloads
/// survive moves; references are store handles (`None` is null).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Val {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    /// A function reference (store function address) or an extern handle.
    Ref(Option<u32>),
}

impl Val {
    pub fn zero(ty: ValType) -> Val {
        match ty {
            ValType::I32 => Val::I32(0),
            ValType::I64 => Val::I64(0),
            ValType::F32 => Val::F32(0),
            ValType::F64 => Val::F64(0),
            ValType::FuncRef | ValType::ExternRef => Val::Ref(None),
        }
    }

    pub fn ty(self) -> ValType {
        match self {
            Val::I32(_) => ValType::I32,
            Val::I64(_) => ValType::I64,
            Val::F32(_) => ValType::F32,
            Val::F64(_) => ValType::F64,
            Val::Ref(_) => ValType::FuncRef,
        }
    }

    pub fn as_i32(self) -> i32 {
        match self {
            Val::I32(v) => v,
            other => panic!("validated code expects i32, found {other:?}"),
        }
    }

    pub fn as_i64(self) -> i64 {
        match self {
            Val::I64(v) => v,
            other => panic!("validated code expects i64, found {other:?}"),
        }
    }

    pub fn as_f32(self) -> u32 {
        match self {
            Val::F32(v) => v,
            other => panic!("validated code expects f32, found {other:?}"),
        }
    }

    pub fn as_f64(self) -> u64 {
        match self {
            Val::F64(v) => v,
            other => panic!("validated code expects f64, found {other:?}"),
        }
    }
}

/// A trap: the run stops with this message (surfaced as `WebAssembly.RuntimeError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trap {
    Unreachable,
    IntegerDivideByZero,
    IntegerOverflow,
    InvalidConversionToInteger,
    OutOfBoundsMemoryAccess,
    OutOfBoundsTableAccess,
    UninitializedElement,
    UndefinedElement,
    IndirectCallTypeMismatch,
    CallStackExhausted,
    NullReference,
    /// A host function raised this message.
    Host(String),
}

impl std::fmt::Display for Trap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Trap::Unreachable => "unreachable",
            Trap::IntegerDivideByZero => "integer divide by zero",
            Trap::IntegerOverflow => "integer overflow",
            Trap::InvalidConversionToInteger => "invalid conversion to integer",
            Trap::OutOfBoundsMemoryAccess => "memory access out of bounds",
            Trap::OutOfBoundsTableAccess => "table index is out of bounds",
            Trap::UninitializedElement => "uninitialized element",
            Trap::UndefinedElement => "undefined element",
            Trap::IndirectCallTypeMismatch => "indirect call signature mismatch",
            Trap::CallStackExhausted => "call stack exhausted",
            Trap::NullReference => "null reference",
            Trap::Host(message) => return f.write_str(message),
        })
    }
}

fn f32_of(bits: u32) -> f32 {
    f32::from_bits(bits)
}

fn f64_of(bits: u64) -> f64 {
    f64::from_bits(bits)
}

/// `min`/`max` on floats: NaN wins, and -0 orders below +0.
fn fmin32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    a.min(b)
}

fn fmax32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_positive() { a } else { b };
    }
    a.max(b)
}

fn fmin64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    a.min(b)
}

fn fmax64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_positive() { a } else { b };
    }
    a.max(b)
}

/// Round half to even, as `nearest` requires.
fn nearest32(x: f32) -> f32 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 {
        2.0 * (x / 2.0).round()
    } else {
        r
    }
}

fn nearest64(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 {
        2.0 * (x / 2.0).round()
    } else {
        r
    }
}

/// Truncation of a float to an integer of `bits` width, trapping as the spec does.
fn trunc_checked(x: f64, min: f64, max_exclusive: f64) -> Result<f64, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if t < min || t >= max_exclusive {
        return Err(Trap::IntegerOverflow);
    }
    Ok(t)
}

/// Saturating truncation: NaN becomes 0, out-of-range values clamp.
fn trunc_sat(x: f64, min: f64, max: f64) -> f64 {
    if x.is_nan() {
        return 0.0;
    }
    x.trunc().clamp(min, max)
}

/// Executes a numeric or conversion operator on `args` (in stack order).
pub fn numeric(op: u8, args: &[Val]) -> Result<Option<Val>, Trap> {
    let i32 = |i: usize| args[i].as_i32();
    let i64 = |i: usize| args[i].as_i64();
    let f32b = |i: usize| args[i].as_f32();
    let f64b = |i: usize| args[i].as_f64();
    let u32_ = |i: usize| i32(i) as u32;
    let u64_ = |i: usize| i64(i) as u64;
    let b = |v: bool| Val::I32(v as i32);
    let v = match op {
        // i32 comparisons
        0x45 => b(i32(0) == 0),
        0x46 => b(i32(0) == i32(1)),
        0x47 => b(i32(0) != i32(1)),
        0x48 => b(i32(0) < i32(1)),
        0x49 => b(u32_(0) < u32_(1)),
        0x4a => b(i32(0) > i32(1)),
        0x4b => b(u32_(0) > u32_(1)),
        0x4c => b(i32(0) <= i32(1)),
        0x4d => b(u32_(0) <= u32_(1)),
        0x4e => b(i32(0) >= i32(1)),
        0x4f => b(u32_(0) >= u32_(1)),
        // i64 comparisons
        0x50 => b(i64(0) == 0),
        0x51 => b(i64(0) == i64(1)),
        0x52 => b(i64(0) != i64(1)),
        0x53 => b(i64(0) < i64(1)),
        0x54 => b(u64_(0) < u64_(1)),
        0x55 => b(i64(0) > i64(1)),
        0x56 => b(u64_(0) > u64_(1)),
        0x57 => b(i64(0) <= i64(1)),
        0x58 => b(u64_(0) <= u64_(1)),
        0x59 => b(i64(0) >= i64(1)),
        0x5a => b(u64_(0) >= u64_(1)),
        // f32 comparisons
        0x5b => b(f32_of(f32b(0)) == f32_of(f32b(1))),
        0x5c => b(f32_of(f32b(0)) != f32_of(f32b(1))),
        0x5d => b(f32_of(f32b(0)) < f32_of(f32b(1))),
        0x5e => b(f32_of(f32b(0)) > f32_of(f32b(1))),
        0x5f => b(f32_of(f32b(0)) <= f32_of(f32b(1))),
        0x60 => b(f32_of(f32b(0)) >= f32_of(f32b(1))),
        // f64 comparisons
        0x61 => b(f64_of(f64b(0)) == f64_of(f64b(1))),
        0x62 => b(f64_of(f64b(0)) != f64_of(f64b(1))),
        0x63 => b(f64_of(f64b(0)) < f64_of(f64b(1))),
        0x64 => b(f64_of(f64b(0)) > f64_of(f64b(1))),
        0x65 => b(f64_of(f64b(0)) <= f64_of(f64b(1))),
        0x66 => b(f64_of(f64b(0)) >= f64_of(f64b(1))),
        // i32 arithmetic
        0x67 => Val::I32(u32_(0).leading_zeros() as i32),
        0x68 => Val::I32(u32_(0).trailing_zeros() as i32),
        0x69 => Val::I32(u32_(0).count_ones() as i32),
        0x6a => Val::I32(i32(0).wrapping_add(i32(1))),
        0x6b => Val::I32(i32(0).wrapping_sub(i32(1))),
        0x6c => Val::I32(i32(0).wrapping_mul(i32(1))),
        0x6d => {
            if i32(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            if i32(0) == i32::MIN && i32(1) == -1 {
                return Err(Trap::IntegerOverflow);
            }
            Val::I32(i32(0) / i32(1))
        }
        0x6e => {
            if u32_(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            Val::I32((u32_(0) / u32_(1)) as i32)
        }
        0x6f => {
            if i32(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            Val::I32(i32(0).wrapping_rem(i32(1)))
        }
        0x70 => {
            if u32_(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            Val::I32((u32_(0) % u32_(1)) as i32)
        }
        0x71 => Val::I32(i32(0) & i32(1)),
        0x72 => Val::I32(i32(0) | i32(1)),
        0x73 => Val::I32(i32(0) ^ i32(1)),
        0x74 => Val::I32(i32(0).wrapping_shl(u32_(1) & 31)),
        0x75 => Val::I32(i32(0).wrapping_shr(u32_(1) & 31)),
        0x76 => Val::I32((u32_(0).wrapping_shr(u32_(1) & 31)) as i32),
        0x77 => Val::I32(u32_(0).rotate_left(u32_(1) & 31) as i32),
        0x78 => Val::I32(u32_(0).rotate_right(u32_(1) & 31) as i32),
        // i64 arithmetic
        0x79 => Val::I64(u64_(0).leading_zeros() as i64),
        0x7a => Val::I64(u64_(0).trailing_zeros() as i64),
        0x7b => Val::I64(u64_(0).count_ones() as i64),
        0x7c => Val::I64(i64(0).wrapping_add(i64(1))),
        0x7d => Val::I64(i64(0).wrapping_sub(i64(1))),
        0x7e => Val::I64(i64(0).wrapping_mul(i64(1))),
        0x7f => {
            if i64(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            if i64(0) == i64::MIN && i64(1) == -1 {
                return Err(Trap::IntegerOverflow);
            }
            Val::I64(i64(0) / i64(1))
        }
        0x80 => {
            if u64_(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            Val::I64((u64_(0) / u64_(1)) as i64)
        }
        0x81 => {
            if i64(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            Val::I64(i64(0).wrapping_rem(i64(1)))
        }
        0x82 => {
            if u64_(1) == 0 {
                return Err(Trap::IntegerDivideByZero);
            }
            Val::I64((u64_(0) % u64_(1)) as i64)
        }
        0x83 => Val::I64(i64(0) & i64(1)),
        0x84 => Val::I64(i64(0) | i64(1)),
        0x85 => Val::I64(i64(0) ^ i64(1)),
        0x86 => Val::I64(i64(0).wrapping_shl((u64_(1) & 63) as u32)),
        0x87 => Val::I64(i64(0).wrapping_shr((u64_(1) & 63) as u32)),
        0x88 => Val::I64((u64_(0).wrapping_shr((u64_(1) & 63) as u32)) as i64),
        0x89 => Val::I64(u64_(0).rotate_left((u64_(1) & 63) as u32) as i64),
        0x8a => Val::I64(u64_(0).rotate_right((u64_(1) & 63) as u32) as i64),
        // f32 arithmetic
        0x8b => Val::F32(f32b(0) & 0x7fff_ffff),
        0x8c => Val::F32(f32b(0) ^ 0x8000_0000),
        0x8d => Val::F32(f32_of(f32b(0)).ceil().to_bits()),
        0x8e => Val::F32(f32_of(f32b(0)).floor().to_bits()),
        0x8f => Val::F32(f32_of(f32b(0)).trunc().to_bits()),
        0x90 => Val::F32(nearest32(f32_of(f32b(0))).to_bits()),
        0x91 => Val::F32(f32_of(f32b(0)).sqrt().to_bits()),
        0x92 => Val::F32((f32_of(f32b(0)) + f32_of(f32b(1))).to_bits()),
        0x93 => Val::F32((f32_of(f32b(0)) - f32_of(f32b(1))).to_bits()),
        0x94 => Val::F32((f32_of(f32b(0)) * f32_of(f32b(1))).to_bits()),
        0x95 => Val::F32((f32_of(f32b(0)) / f32_of(f32b(1))).to_bits()),
        0x96 => Val::F32(fmin32(f32_of(f32b(0)), f32_of(f32b(1))).to_bits()),
        0x97 => Val::F32(fmax32(f32_of(f32b(0)), f32_of(f32b(1))).to_bits()),
        0x98 => Val::F32(f32b(0) & 0x7fff_ffff | f32b(1) & 0x8000_0000),
        // f64 arithmetic
        0x99 => Val::F64(f64b(0) & 0x7fff_ffff_ffff_ffff),
        0x9a => Val::F64(f64b(0) ^ 0x8000_0000_0000_0000),
        0x9b => Val::F64(f64_of(f64b(0)).ceil().to_bits()),
        0x9c => Val::F64(f64_of(f64b(0)).floor().to_bits()),
        0x9d => Val::F64(f64_of(f64b(0)).trunc().to_bits()),
        0x9e => Val::F64(nearest64(f64_of(f64b(0))).to_bits()),
        0x9f => Val::F64(f64_of(f64b(0)).sqrt().to_bits()),
        0xa0 => Val::F64((f64_of(f64b(0)) + f64_of(f64b(1))).to_bits()),
        0xa1 => Val::F64((f64_of(f64b(0)) - f64_of(f64b(1))).to_bits()),
        0xa2 => Val::F64((f64_of(f64b(0)) * f64_of(f64b(1))).to_bits()),
        0xa3 => Val::F64((f64_of(f64b(0)) / f64_of(f64b(1))).to_bits()),
        0xa4 => Val::F64(fmin64(f64_of(f64b(0)), f64_of(f64b(1))).to_bits()),
        0xa5 => Val::F64(fmax64(f64_of(f64b(0)), f64_of(f64b(1))).to_bits()),
        0xa6 => Val::F64(f64b(0) & 0x7fff_ffff_ffff_ffff | f64b(1) & 0x8000_0000_0000_0000),
        // conversions
        0xa7 => Val::I32(i64(0) as i32),
        0xa8 => Val::I32(trunc_checked(f32_of(f32b(0)) as f64, -2147483648.0, 2147483648.0)? as i32),
        0xa9 => Val::I32(trunc_checked(f32_of(f32b(0)) as f64, 0.0, 4294967296.0)? as u32 as i32),
        0xaa => Val::I32(trunc_checked(f64_of(f64b(0)), -2147483648.0, 2147483648.0)? as i32),
        0xab => Val::I32(trunc_checked(f64_of(f64b(0)), 0.0, 4294967296.0)? as u32 as i32),
        0xac => Val::I64(i32(0) as i64),
        0xad => Val::I64(u32_(0) as i64),
        0xae => Val::I64(trunc_checked(f32_of(f32b(0)) as f64, -9223372036854775808.0, 9223372036854775808.0)? as i64),
        0xaf => Val::I64(trunc_checked(f32_of(f32b(0)) as f64, 0.0, 18446744073709551616.0)? as u64 as i64),
        0xb0 => Val::I64(trunc_checked(f64_of(f64b(0)), -9223372036854775808.0, 9223372036854775808.0)? as i64),
        0xb1 => Val::I64(trunc_checked(f64_of(f64b(0)), 0.0, 18446744073709551616.0)? as u64 as i64),
        0xb2 => Val::F32((i32(0) as f32).to_bits()),
        0xb3 => Val::F32((u32_(0) as f32).to_bits()),
        0xb4 => Val::F32((i64(0) as f32).to_bits()),
        0xb5 => Val::F32((u64_(0) as f32).to_bits()),
        0xb6 => Val::F32((f64_of(f64b(0)) as f32).to_bits()),
        0xb7 => Val::F64((i32(0) as f64).to_bits()),
        0xb8 => Val::F64((u32_(0) as f64).to_bits()),
        0xb9 => Val::F64((i64(0) as f64).to_bits()),
        0xba => Val::F64((u64_(0) as f64).to_bits()),
        0xbb => Val::F64((f32_of(f32b(0)) as f64).to_bits()),
        0xbc => Val::I32(f32b(0) as i32),
        0xbd => Val::I64(f64b(0) as i64),
        0xbe => Val::F32(u32_(0)),
        0xbf => Val::F64(u64_(0)),
        // sign extension
        0xc0 => Val::I32(i32(0) as i8 as i32),
        0xc1 => Val::I32(i32(0) as i16 as i32),
        0xc2 => Val::I64(i64(0) as i8 as i64),
        0xc3 => Val::I64(i64(0) as i16 as i64),
        0xc4 => Val::I64(i64(0) as i32 as i64),
        _ => return Ok(None),
    };
    Ok(Some(v))
}

/// The `0xfc` saturating truncations (0..=7).
pub fn trunc_saturating(sub: u32, arg: Val) -> Val {
    match sub {
        0 => Val::I32(trunc_sat(f32_of(arg.as_f32()) as f64, -2147483648.0, 2147483647.0) as i32),
        1 => Val::I32(trunc_sat(f32_of(arg.as_f32()) as f64, 0.0, 4294967295.0) as u32 as i32),
        2 => Val::I32(trunc_sat(f64_of(arg.as_f64()), -2147483648.0, 2147483647.0) as i32),
        3 => Val::I32(trunc_sat(f64_of(arg.as_f64()), 0.0, 4294967295.0) as u32 as i32),
        4 => Val::I64(trunc_sat(f32_of(arg.as_f32()) as f64, -9223372036854775808.0, 9223372036854775807.0) as i64),
        5 => Val::I64(trunc_sat(f32_of(arg.as_f32()) as f64, 0.0, 18446744073709551615.0) as u64 as i64),
        6 => Val::I64(trunc_sat(f64_of(arg.as_f64()), -9223372036854775808.0, 9223372036854775807.0) as i64),
        _ => Val::I64(trunc_sat(f64_of(arg.as_f64()), 0.0, 18446744073709551615.0) as u64 as i64),
    }
}

