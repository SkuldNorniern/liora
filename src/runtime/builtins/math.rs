use crate::runtime::JsStr;
use super::{number_to_value, random_f64, to_number};
use crate::runtime::{Heap, Value};

fn arg_number(args: &[Value], index: usize) -> f64 {
    args.get(index).map(to_number).unwrap_or(f64::NAN)
}

fn unary(args: &[Value], f: fn(f64) -> f64) -> Value {
    number_to_value(f(arg_number(args, 0)))
}

fn binary(args: &[Value], f: fn(f64, f64) -> f64) -> Value {
    number_to_value(f(arg_number(args, 0), arg_number(args, 1)))
}

/// ToUint32 for a Number value.
fn to_uint32(x: f64) -> u32 {
    if !x.is_finite() {
        return 0;
    }
    x.trunc().rem_euclid(4_294_967_296.0) as u32
}

/// Round half toward +Infinity (Math.round), keeping -0 for inputs in [-0.5, -0].
fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if x > 0.0 && x < 0.5 {
        return 0.0;
    }
    if x < 0.0 && x >= -0.5 {
        return -0.0;
    }
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// Round to the nearest IEEE 754 binary16 value, ties to even.
fn to_f16_precision(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let magnitude = x.abs();
    // Unbiased exponent of a normal binary64 value; binary16 subnormals share
    // the exponent floor of -14, so the quantum never gets finer than 2^-24.
    let biased = ((magnitude.to_bits() >> 52) & 0x7ff) as i32;
    let exponent = (biased - 1023).max(-14);
    let quantum = 2f64.powi(exponent - 10);
    let scaled = magnitude / quantum;
    let rounded = scaled.round_ties_even() * quantum;
    let result = if rounded > 65504.0 { f64::INFINITY } else { rounded };
    if x < 0.0 { -result } else { result }
}

pub fn floor(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::floor)
}

pub fn abs(args: &[Value], _heap: &mut Heap) -> Value {
    args.first()
        .map(|x| match x {
            Value::Int(i) => i.checked_abs().map_or(Value::Number(-f64::from(*i)), Value::Int),
            Value::Number(n) => Value::Number(n.abs()),
            other => number_to_value(to_number(other).abs()),
        })
        .unwrap_or(Value::Number(f64::NAN))
}

pub fn min(args: &[Value], _heap: &mut Heap) -> Value {
    let nums: Vec<f64> = args.iter().map(to_number).collect();
    let m = if nums.is_empty() {
        f64::INFINITY
    } else {
        nums.iter().fold(f64::INFINITY, |a, &b| js_min2(a, b))
    };
    number_to_value(m)
}

// NaN wins, and -0 is smaller than +0.
pub(crate) fn js_min2(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { a } else { b }
    } else {
        a.min(b)
    }
}

pub(crate) fn js_max2(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() { a } else { b }
    } else {
        a.max(b)
    }
}

pub fn max(args: &[Value], _heap: &mut Heap) -> Value {
    let nums: Vec<f64> = args.iter().map(to_number).collect();
    let m = if nums.is_empty() {
        f64::NEG_INFINITY
    } else {
        nums.iter().fold(f64::NEG_INFINITY, |a, &b| js_max2(a, b))
    };
    number_to_value(m)
}

pub fn pow(args: &[Value], _heap: &mut Heap) -> Value {
    number_to_value(crate::vm::ops::js_pow(arg_number(args, 0), arg_number(args, 1)))
}

pub fn ceil(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::ceil)
}

pub fn round(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, js_round)
}

pub fn sqrt(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::sqrt)
}

pub fn random(_args: &[Value], _heap: &mut Heap) -> Value {
    Value::Number(random_f64())
}

pub fn sign(args: &[Value], _heap: &mut Heap) -> Value {
    let n = arg_number(args, 0);
    let result = if n.is_nan() || n == 0.0 {
        n
    } else if n > 0.0 {
        1.0
    } else {
        -1.0
    };
    number_to_value(result)
}

pub fn trunc(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::trunc)
}

pub fn sin(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::sin)
}

pub fn cos(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::cos)
}

pub fn tan(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::tan)
}

pub fn asin(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::asin)
}

pub fn acos(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::acos)
}

pub fn atan(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::atan)
}

pub fn atan2(args: &[Value], _heap: &mut Heap) -> Value {
    binary(args, f64::atan2)
}

pub fn sinh(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::sinh)
}

pub fn cosh(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::cosh)
}

pub fn tanh(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::tanh)
}

pub fn asinh(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::asinh)
}

pub fn acosh(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::acosh)
}

pub fn atanh(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::atanh)
}

pub fn exp(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::exp)
}

pub fn expm1(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::exp_m1)
}

pub fn log(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::ln)
}

pub fn log1p(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::ln_1p)
}

pub fn log10(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::log10)
}

pub fn log2(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::log2)
}

pub fn cbrt(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, f64::cbrt)
}

/// Math.hypot(...values): Infinity wins over NaN; zero arguments give 0.
pub fn hypot(args: &[Value], _heap: &mut Heap) -> Value {
    let nums: Vec<f64> = args.iter().map(to_number).collect();
    if nums.iter().any(|x| x.is_infinite()) {
        return Value::Number(f64::INFINITY);
    }
    if nums.iter().any(|x| x.is_nan()) {
        return Value::Number(f64::NAN);
    }
    let largest = nums.iter().fold(0.0f64, |a, &b| a.max(b.abs()));
    if largest == 0.0 {
        return Value::Int(0);
    }
    let sum: f64 = nums.iter().map(|x| (x / largest) * (x / largest)).sum();
    number_to_value(largest * sum.sqrt())
}

pub fn clz32(args: &[Value], _heap: &mut Heap) -> Value {
    let n = to_uint32(arg_number(args, 0));
    Value::Int(n.leading_zeros() as i32)
}

pub fn imul(args: &[Value], _heap: &mut Heap) -> Value {
    let a = to_uint32(arg_number(args, 0)) as i32;
    let b = to_uint32(arg_number(args, 1)) as i32;
    number_to_value(f64::from(a.wrapping_mul(b)))
}

pub fn fround(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, |x| f64::from(x as f32))
}

pub fn f16round(args: &[Value], _heap: &mut Heap) -> Value {
    unary(args, to_f16_precision)
}

/// `Math.sumPrecise(items)`: every item must be a Number, and the sum is rounded once.
pub fn sum_precise(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let items = super::native_call::Items::new(
        Vec::new(),
        |heap, state, value| match value {
            Value::Int(_) | Value::Number(_) => {
                state.push(value);
                Ok(())
            }
            _ => Err(super::error::type_error(&[Value::String(JsStr::from("Math.sumPrecise: items must be numbers".to_string()))], heap)),
        },
        |_, state| exact_sum(state.iter().map(to_number)),
    );
    let step = super::native_call::for_each_value(args.first().cloned().unwrap_or(Value::Undefined), ctx.heap, items);
    super::native_call::run(step, ctx.heap)
}

const LIMBS: usize = 72;

fn exact_sum(numbers: impl Iterator<Item = f64>) -> Value {
    let mut limbs = [0i64; LIMBS];
    let (mut nan, mut up, mut down, mut count, mut negative_zeros) = (false, false, false, 0usize, 0usize);
    for x in numbers {
        count += 1;
        if x.is_nan() {
            nan = true;
        } else if x == f64::INFINITY {
            up = true;
        } else if x == f64::NEG_INFINITY {
            down = true;
        } else if x == 0.0 {
            negative_zeros += usize::from(x.is_sign_negative());
        } else {
            let bits = x.to_bits();
            let exponent = ((bits >> 52) & 0x7ff) as i32;
            let fraction = bits & ((1 << 52) - 1);
            let (mantissa, scale) = if exponent == 0 { (fraction, 0) } else { (fraction | (1 << 52), exponent - 1) };
            let shifted = u128::from(mantissa) << (scale % 32);
            let at = (scale / 32) as usize;
            for part in 0..3 {
                let chunk = ((shifted >> (32 * part)) & 0xffff_ffff) as i64;
                limbs[at + part] += if x < 0.0 { -chunk } else { chunk };
            }
        }
    }
    if nan || up && down {
        return Value::Number(f64::NAN);
    }
    if up {
        return Value::Number(f64::INFINITY);
    }
    if down {
        return Value::Number(f64::NEG_INFINITY);
    }
    let mut carry = 0i64;
    for limb in limbs.iter_mut() {
        let total = *limb + carry;
        *limb = total.rem_euclid(1 << 32);
        carry = total.div_euclid(1 << 32);
    }
    let negative = carry < 0;
    if negative {
        let mut borrow = 1i64;
        for limb in limbs.iter_mut() {
            let total = (1i64 << 32) - 1 - *limb + borrow;
            *limb = total & 0xffff_ffff;
            borrow = total >> 32;
        }
    }
    let Some(top) = limbs.iter().rposition(|&limb| limb != 0) else {
        let all_negative = count == 0 || negative_zeros == count;
        return number_to_value(if all_negative { -0.0 } else { 0.0 });
    };
    let high = top * 32 + 31 - (limbs[top] as u32).leading_zeros() as usize;
    let bit = |index: usize| limbs.get(index / 32).is_some_and(|limb| limb >> (index % 32) & 1 == 1);
    let magnitude = if high < 53 {
        let mut mantissa = 0u64;
        for index in (0..=high).rev() {
            mantissa = mantissa << 1 | u64::from(bit(index));
        }
        mantissa as f64 * 2f64.powi(-1074)
    } else {
        let low = high - 52;
        let mut mantissa = 0u64;
        for index in (low..=high).rev() {
            mantissa = mantissa << 1 | u64::from(bit(index));
        }
        let half = bit(low - 1);
        let sticky = (0..low - 1).any(bit);
        if half && (sticky || mantissa & 1 == 1) {
            mantissa += 1;
        }
        let power = low as i32 - 1074;
        if power > 1023 { f64::INFINITY } else { mantissa as f64 * 2f64.powi(power) }
    };
    number_to_value(if negative { -magnitude } else { magnitude })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn sign_positive_negative_zero() {
        let mut heap = Heap::new();
        assert_eq!(sign(&[Value::Int(5)], &mut heap), Value::Int(1));
        assert_eq!(sign(&[Value::Int(-3)], &mut heap), Value::Int(-1));
        assert_eq!(sign(&[Value::Int(0)], &mut heap), Value::Int(0));
    }

    #[test]
    fn trunc_fractional() {
        let mut heap = Heap::new();
        assert_eq!(trunc(&[Value::Number(3.7)], &mut heap), Value::Int(3));
        assert_eq!(trunc(&[Value::Number(-2.3)], &mut heap), Value::Int(-2));
    }

    #[test]
    fn sum_precise_basic() {
        let r = exact_sum([0.1, 0.2, 0.3].into_iter());
        assert!(matches!(r, Value::Number(n) if n == 0.6));
        assert!(matches!(exact_sum([1e308, 1e308, -1e308].into_iter()), Value::Number(n) if n == 1e308));
        assert!(matches!(exact_sum(std::iter::empty()), Value::Number(n) if n == 0.0 && n.is_sign_negative()));
        assert_eq!(exact_sum([5e-324, -5e-324].into_iter()), Value::Int(0));
    }

    #[test]
    fn min_max_propagate_nan() {
        let mut heap = Heap::new();
        let args = [Value::Int(1), Value::Number(f64::NAN)];
        assert!(matches!(max(&args, &mut heap), Value::Number(n) if n.is_nan()));
        assert!(matches!(min(&args, &mut heap), Value::Number(n) if n.is_nan()));
    }

    #[test]
    fn min_max_order_signed_zero() {
        let mut heap = Heap::new();
        let args = [Value::Number(0.0), Value::Number(-0.0)];
        assert_eq!(max(&args, &mut heap), Value::Int(0));
        assert!(matches!(min(&args, &mut heap), Value::Number(n) if n == 0.0 && n.is_sign_negative()));
    }

    #[test]
    fn abs_of_smallest_int_is_positive() {
        assert_eq!(abs(&[Value::Int(i32::MIN)], &mut Heap::new()), Value::Number(2_147_483_648.0));
    }

    #[test]
    fn floor_coerces_strings() {
        let mut heap = Heap::new();
        assert_eq!(
            floor(&[Value::String(JsStr::from("3.7".to_string()))], &mut heap),
            Value::Int(3)
        );
    }

    #[test]
    fn round_rounds_halves_toward_positive_infinity() {
        let mut heap = Heap::new();
        assert_eq!(round(&[Value::Number(2.5)], &mut heap), Value::Int(3));
        assert_eq!(round(&[Value::Number(-2.5)], &mut heap), Value::Int(-2));
        assert!(matches!(
            round(&[Value::Number(-0.4)], &mut heap),
            Value::Number(n) if n == 0.0 && n.is_sign_negative()
        ));
    }

    #[test]
    fn hypot_infinity_beats_nan() {
        let mut heap = Heap::new();
        assert_eq!(
            hypot(&[Value::Number(f64::NAN), Value::Number(f64::INFINITY)], &mut heap),
            Value::Number(f64::INFINITY)
        );
        assert_eq!(hypot(&[Value::Int(3), Value::Int(4)], &mut heap), Value::Int(5));
    }

    #[test]
    fn clz32_and_imul_use_int32_semantics() {
        let mut heap = Heap::new();
        assert_eq!(clz32(&[Value::Int(1)], &mut heap), Value::Int(31));
        assert_eq!(clz32(&[Value::Int(0)], &mut heap), Value::Int(32));
        assert_eq!(imul(&[Value::Int(0xffff_ffff_u32 as i32), Value::Int(5)], &mut heap), Value::Int(-5));
    }

    #[test]
    fn f16round_matches_half_precision() {
        assert_eq!(to_f16_precision(1.0), 1.0);
        assert_eq!(to_f16_precision(1.0 + 2f64.powi(-11)), 1.0);
        assert_eq!(to_f16_precision(1.0 + 3.0 * 2f64.powi(-11)), 1.0 + 2f64.powi(-9));
        assert_eq!(to_f16_precision(65504.0), 65504.0);
        assert_eq!(to_f16_precision(65520.0), f64::INFINITY);
        assert_eq!(to_f16_precision(2f64.powi(-24)), 2f64.powi(-24));
        assert_eq!(to_f16_precision(2f64.powi(-26)), 0.0);
    }

    #[test]
    fn functions_refuse_bigint_and_symbol() {
        let (printed, _) = crate::realm::probe::run(
            "const kind = f => { try { return f(); } catch (e) { return e.name; } };
            return [kind(() => Math.floor(2n)), kind(() => Math.max(1, Symbol())), kind(() => Math.min(1, 2))].join(' ');",
        );
        assert_eq!(printed, "TypeError TypeError 1");
    }
}
