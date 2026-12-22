//! 轻量 Uint8Array 实现（对齐 QuickJS JS_AddIntrinsicTypedArrays 的语义子集）。
//!
//! 设计：Uint8Array 实例的底层就是一个普通 JS Array（ClassTag::Array），
//! 元素裁剪到 0..=255。这样 `length` / 下标访问 / 遍历 / push 等由现有 Array
//! 原型提供，只需额外挂 `set(src, off)` 与 `subarray(start, end)` 两个方法
//! （标准 Array 没有这两个 TypedArray 专有方法）。
//!
//! 覆盖 TVBox 爬虫脚本最常见的用法：
//!   new Uint8Array(n)            -> 长度 n、元素全 0
//!   new Uint8Array(array)        -> 复制并裁剪到 0..=255
//!   new Uint8Array(arrayBuffer)  -> 同 array（本引擎无 ArrayBuffer，按数组处理）
//!   u8.set(src) / u8.set(src, off)
//!   u8.subarray(a, b)            -> 返回新的 Uint8Array（普通 Array + 方法）

use crate::error::JsResult;
use crate::realm::Context;
use crate::value::*;
use std::cell::RefCell;
use std::rc::Rc;

fn js_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => *n,
        Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Null => 0.0,
        _ => 0.0,
    }
}

/// 把一个 Value 转成 Vec<u8>（数组或类数组），元素裁剪到 0..=255
fn to_bytes(ctx: &mut Context, v: &Value) -> Vec<u8> {
    let Value::Object(o) = v else { return Vec::new(); };
    // 用 dense elements（Array 或 TypedArray 都是 ArrayElements）
    if let Slots::ArrayElements(dense) = &o.borrow().slots {
        let d = dense.borrow();
        return d.iter().map(|e| match e {
            Some(Value::Number(n)) => (n.max(0.0).min(255.0).floor()) as u8,
            Some(Value::Bool(b)) => if *b { 1 } else { 0 },
            _ => 0,
        }).collect();
    }
    // 兜底：读 length + 下标
    let len = crate::ops::get_prop(ctx, o, &PropKey::from_str("length"))
        .ok().map(|x| js_number(&x) as usize).unwrap_or(0);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let v = crate::ops::get_prop(ctx, o, &PropKey::from_str(&i.to_string()))
            .unwrap_or(Value::Undefined);
        out.push((js_number(&v).max(0.0).min(255.0).floor()) as u8);
    }
    out
}

fn make_u8_array(ctx: &mut Context, bytes: Vec<u8>) -> Value {
    let arr = ctx.new_array(bytes.iter().map(|b| Value::Number(*b as f64)).collect());
    // 挂 set(src, off)
    let set_fn = ctx.new_native_fn("set", 1, Rc::new(
        move |ctx: &mut Context, this: Value, args: Vec<Value>| -> JsResult<Value> {
            let Value::Object(target) = &this else { return Ok(Value::Undefined); };
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let off = args.get(1).map(js_number).unwrap_or(0.0).max(0.0) as usize;
            let src_bytes = to_bytes(ctx, &src);
            if let Slots::ArrayElements(dense) = &target.borrow().slots {
                let mut d = dense.borrow_mut();
                for (i, b) in src_bytes.iter().enumerate() {
                    let idx = off + i;
                    if idx >= d.len() { d.resize(idx + 1, None); }
                    d[idx] = Some(Value::Number(*b as f64));
                }
            }
            target.borrow_mut().props.set(
                PropKey::from_str("length"),
                Prop::data(Value::int(ctx_array_len(&target) as i64), true, false, false),
            );
            Ok(Value::Undefined)
        },
    ));
    // 挂 subarray(start, end)
    let sub_fn = ctx.new_native_fn("subarray", 2, Rc::new(
        move |ctx: &mut Context, this: Value, args: Vec<Value>| -> JsResult<Value> {
            let Value::Object(src_obj) = &this else { return Ok(Value::Undefined); };
            let src = to_bytes(ctx, &Value::Object(src_obj.clone()));
            let len = src.len();
            let start = args.first().map(js_number).unwrap_or(0.0);
            let start = if start < 0.0 { (len as f64 + start).max(0.0) } else { start }.min(len as f64) as usize;
            let end = args.get(1).map(js_number);
            let end = match end {
                Some(e) => {
                    let e = if e < 0.0 { (len as f64 + e).max(0.0) } else { e };
                    (e.min(len as f64) as usize).max(start)
                }
                None => len,
            };
            Ok(make_u8_array(ctx, src[start..end].to_vec()))
        },
    ));
    arr.borrow_mut().props.set(PropKey::from_str("set"), Prop::data(set_fn, true, false, true));
    arr.borrow_mut().props.set(PropKey::from_str("subarray"), Prop::data(sub_fn, true, false, true));
    Value::Object(arr)
}

fn ctx_array_len(arr: &Obj) -> usize {
    if let Slots::ArrayElements(dense) = &arr.borrow().slots {
        return dense.borrow().len();
    }
    0
}

/// 注册全局 Uint8Array 构造器
pub fn install(ctx: &mut Context, global: Obj) {
    let u8_fn = ctx.new_native_fn("Uint8Array", 1, Rc::new(
        move |ctx: &mut Context, _this: Value, args: Vec<Value>| -> JsResult<Value> {
            let first = args.first().cloned().unwrap_or(Value::Undefined);
            let bytes = match &first {
                Value::Number(n) => vec![0u8; (*n).max(0.0).floor() as usize],
                Value::Undefined | Value::Null => Vec::new(),
                _ => to_bytes(ctx, &first),
            };
            Ok(make_u8_array(ctx, bytes))
        },
    ));
    global.borrow_mut().props.set(
        PropKey::from_str("Uint8Array"),
        Prop::data(u8_fn, true, false, true),
    );
}

#[cfg(test)]
mod tests {
    use crate::realm::Context;
    use crate::Value;

    #[test]
    fn test_uint8array_basic() {
        let mut ctx = Context::new();
        let r = ctx.eval("var a = new Uint8Array(3); a.length").unwrap();
        assert!(matches!(r, Value::Number(n) if n == 3.0), "len={:?}", r);

        let r = ctx.eval("var b = new Uint8Array([1,2,3]); b[1]").unwrap();
        assert!(matches!(r, Value::Number(n) if n == 2.0), "elem={:?}", r);

        let r = ctx.eval("var c = new Uint8Array(2); c.set([7,8],0); c[1]").unwrap();
        assert!(matches!(r, Value::Number(n) if n == 8.0), "set={:?}", r);

        let r = ctx.eval("var d = new Uint8Array([1,2,3,4]); d.subarray(1,3).length").unwrap();
        assert!(matches!(r, Value::Number(n) if n == 2.0), "subarray={:?}", r);

        let r = ctx.eval("var e = new Uint8Array([300,-1,255]); e[0]+','+e[1]+','+e[2]").unwrap();
        if let Value::String(s) = r { assert_eq!(s.to_string_lossy(), "255,0,255"); }
    }

    #[test]
    fn test_function_prototype() {
        let mut ctx = Context::new();
        let r = ctx.eval("function F(){}; F.prototype.x = 42; new F().x").unwrap();
        assert!(matches!(r, Value::Number(n) if n == 42.0), "proto={:?}", r);
    }
}
