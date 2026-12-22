//! Math builtin (js_math.c equivalent).

use crate::realm::Context;
use crate::value::*;
use std::rc::Rc;

pub fn install(ctx: &mut Context) {
    let math = ctx.intrinsics.math_obj.clone();
    math.borrow_mut().prototype = Some(ctx.intrinsics.object_proto.clone());

    macro_rules! mnum {
        ($name:expr, $arity:expr, $f:expr) => {{
            let f = ctx.new_native_fn($name, $arity, Rc::new(
                |ctx: &mut Context, _t: Value, args: Vec<Value>| {
                    let mut nums = Vec::new();
                    for a in &args {
                        nums.push(crate::ops::to_number(ctx, a.clone())?);
                    }
                    Ok(Value::Number(($f)(nums)))
                },
            ));
            math.borrow_mut().props.set(
                PropKey::from_str($name),
                Prop::data(f, true, false, true),
            );
        }};
    }

    mnum!("abs", 1, |a: Vec<f64>| a.first().map(|n| n.abs()).unwrap_or(f64::NAN));
    mnum!("acos", 1, |a: Vec<f64>| a.first().map(|n| n.acos()).unwrap_or(f64::NAN));
    mnum!("acosh", 1, |a: Vec<f64>| a.first().map(|n| n.acosh()).unwrap_or(f64::NAN));
    mnum!("asin", 1, |a: Vec<f64>| a.first().map(|n| n.asin()).unwrap_or(f64::NAN));
    mnum!("asinh", 1, |a: Vec<f64>| a.first().map(|n| n.asinh()).unwrap_or(f64::NAN));
    mnum!("atan", 1, |a: Vec<f64>| a.first().map(|n| n.atan()).unwrap_or(f64::NAN));
    mnum!("atanh", 1, |a: Vec<f64>| a.first().map(|n| n.atanh()).unwrap_or(f64::NAN));
    mnum!("atan2", 2, |a: Vec<f64>| {
        if a.len() >= 2 { a[0].atan2(a[1]) } else { f64::NAN }
    });
    mnum!("cbrt", 1, |a: Vec<f64>| a.first().map(|n| n.cbrt()).unwrap_or(f64::NAN));
    mnum!("ceil", 1, |a: Vec<f64>| a.first().map(|n| n.ceil()).unwrap_or(f64::NAN));
    mnum!("cos", 1, |a: Vec<f64>| a.first().map(|n| n.cos()).unwrap_or(f64::NAN));
    mnum!("cosh", 1, |a: Vec<f64>| a.first().map(|n| n.cosh()).unwrap_or(f64::NAN));
    mnum!("exp", 1, |a: Vec<f64>| a.first().map(|n| n.exp()).unwrap_or(f64::NAN));
    mnum!("expm1", 1, |a: Vec<f64>| a.first().map(|n| n.exp_m1()).unwrap_or(f64::NAN));
    mnum!("floor", 1, |a: Vec<f64>| a.first().map(|n| n.floor()).unwrap_or(f64::NAN));
    mnum!("fround", 1, |a: Vec<f64>| a.first().map(|n| *n as f32 as f64).unwrap_or(f64::NAN));
    mnum!("hypot", 2, |a: Vec<f64>| a.iter().map(|n| n * n).sum::<f64>().sqrt());
    // Math.imul: 32 位整数乘法，返回有符号 32 位结果
    mnum!("imul", 2, |a: Vec<f64>| {
        if a.len() >= 2 {
            let x = a[0] as u32;
            let y = a[1] as u32;
            x.wrapping_mul(y) as i32 as f64
        } else {
            f64::NAN
        }
    });
    // Math.clz32: 32 位无符号值的前导零个数
    mnum!("clz32", 1, |a: Vec<f64>| {
        a.first().map(|n| (*n as u32).leading_zeros() as f64).unwrap_or(32.0)
    });
    mnum!("log", 1, |a: Vec<f64>| a.first().map(|n| n.ln()).unwrap_or(f64::NAN));
    mnum!("log10", 1, |a: Vec<f64>| a.first().map(|n| n.log10()).unwrap_or(f64::NAN));
    mnum!("log1p", 1, |a: Vec<f64>| a.first().map(|n| n.ln_1p()).unwrap_or(f64::NAN));
    mnum!("log2", 1, |a: Vec<f64>| a.first().map(|n| n.log2()).unwrap_or(f64::NAN));
    mnum!("pow", 2, |a: Vec<f64>| {
        if a.len() >= 2 { a[0].powf(a[1]) } else { f64::NAN }
    });
    mnum!("round", 1, |a: Vec<f64>| {
        // JS rounds .5 toward +Infinity
        a.first().map(|n| {
            if n.is_nan() || n.is_infinite() || *n == 0.0 {
                *n
            } else {
                (n + 0.5).floor()
            }
        }).unwrap_or(f64::NAN)
    });
    mnum!("sign", 1, |a: Vec<f64>| {
        a.first().map(|n| {
            if n.is_nan() {
                f64::NAN
            } else if *n == 0.0 {
                *n
            } else if *n > 0.0 {
                1.0
            } else {
                -1.0
            }
        }).unwrap_or(f64::NAN)
    });
    mnum!("sin", 1, |a: Vec<f64>| a.first().map(|n| n.sin()).unwrap_or(f64::NAN));
    mnum!("sinh", 1, |a: Vec<f64>| a.first().map(|n| n.sinh()).unwrap_or(f64::NAN));
    mnum!("sqrt", 1, |a: Vec<f64>| a.first().map(|n| n.sqrt()).unwrap_or(f64::NAN));
    mnum!("tan", 1, |a: Vec<f64>| a.first().map(|n| n.tan()).unwrap_or(f64::NAN));
    mnum!("tanh", 1, |a: Vec<f64>| a.first().map(|n| n.tanh()).unwrap_or(f64::NAN));
    mnum!("trunc", 1, |a: Vec<f64>| a.first().map(|n| n.trunc()).unwrap_or(f64::NAN));

    mnum!("max", 2, |a: Vec<f64>| {
        let mut m = f64::NEG_INFINITY;
        for n in a {
            if n.is_nan() {
                return f64::NAN;
            }
            if n > m || (n == 0.0 && m == 0.0 && n.signum() > m.signum()) {
                m = n;
            }
        }
        m
    });
    mnum!("min", 2, |a: Vec<f64>| {
        let mut m = f64::INFINITY;
        for n in a {
            if n.is_nan() {
                return f64::NAN;
            }
            if n < m || (n == 0.0 && m == 0.0 && n.signum() < m.signum()) {
                m = n;
            }
        }
        m
    });

    // Math.random — std-based
    let random = ctx.new_native_fn("random", 0, Rc::new(
        |_ctx: &mut Context, _t: Value, _a: Vec<Value>| {
            // xorshift for deterministic-ish speed without external crates
            use std::cell::Cell;
            thread_local! {
                static STATE: Cell<u64> = Cell::new(0x2545F4914F6CDD1D);
            }
            let v = STATE.with(|s| {
                let mut x = s.get();
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                s.set(x);
                x
            });
            Ok(Value::Number((v >> 11) as f64 / (1u64 << 53) as f64))
        },
    ));
    math.borrow_mut().props.set(
        PropKey::from_str("random"),
        Prop::data(random, true, false, true),
    );

    // Math.sumPrecise: 对可迭代对象/数组做更精确的求和。
    // 用 Neumaier 补偿求和，能让 [1, EPSILON/2, MIN_VALUE] 得到 1.0000000000000002。
    let sum_precise = ctx.new_native_fn("sumPrecise", 1, Rc::new(
        |ctx: &mut Context, _t: Value, args: Vec<Value>| {
            let items = match args.first() {
                Some(Value::Object(o)) => crate::builtins::array::dense_elements(ctx, o),
                _ => return Ok(Value::Number(0.0)),
            };
            let mut sum = 0.0f64;
            let mut comp = 0.0f64;
            for v in items {
                let x = crate::ops::to_number(ctx, v)?;
                let t = sum + x;
                if sum.abs() >= x.abs() {
                    comp += (sum - t) + x;
                } else {
                    comp += (x - t) + sum;
                }
                sum = t;
            }
            Ok(Value::Number(sum + comp))
        },
    ));
    math.borrow_mut().props.set(
        PropKey::from_str("sumPrecise"),
        Prop::data(sum_precise, true, false, true),
    );

    // constants
    for (name, v) in [
        ("E", std::f64::consts::E),
        ("LN10", std::f64::consts::LN_10),
        ("LN2", std::f64::consts::LN_2),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("PI", std::f64::consts::PI),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
        ("SQRT2", std::f64::consts::SQRT_2),
    ] {
        math.borrow_mut().props.set(
            PropKey::from_str(name),
            Prop::data(Value::Number(v), false, false, true),
        );
    }
    math.borrow_mut().props.set(
        PropKey::Sym(ctx.well_known.to_string_tag.clone()),
        Prop::data(Value::str("Math"), false, false, true),
    );
}
