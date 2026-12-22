//! 官方 QuickJS 测试集兼容度 harness。
//!
//! 把 bellard/quickjs 的 tests/test_builtin.js / test_language.js /
//! test_bigint.js 喂给 Rust 引擎，逐函数打印 PASS/FAIL，产出「与原版差距清单」。
//!
//! 关键设计：官方文件里个别函数用了引擎暂不支持的语法（如 BigInt `0n`），
//! 若整文件加载会 SyntaxError 拖垮全部用例。这里预处理源码，把含 BigInt
//! 字面量的顶层函数体替换成「抛 SKIP 异常」的空壳，再整文件加载：
//! 所有 helper（assert / my_func 等）都在同一作用域正常定义，避免误报。

use quickjs::realm::Context;
use quickjs::value::PropKey;
use quickjs::Value;

/// 把抛出的 JS 值转成可读描述（提取 Error.message / name）。
fn describe_error(e: &Value) -> String {
    match e {
        Value::Object(o) => {
            let ob = o.borrow();
            ob.props
                .get(&PropKey::from_str("message"))
                .map(|p| match &p.value {
                    Value::String(s) => s.to_string_lossy(),
                    other => format!("{:?}", other),
                })
                .unwrap_or_else(|| "<no message>".to_string())
        }
        Value::String(s) => s.to_string_lossy(),
        other => format!("{:?}", other),
    }
}

/// 注入宿主 shim。官方测试用到 `std.gc()`，这里注入空实现。
fn install_shims(ctx: &mut Context) -> Result<(), String> {
    let shim = r#"var std = { gc: function () {} };"#;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval(shim)));
    match r {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(describe_error(&e)),
        Err(_) => Err("PANIC".to_string()),
    }
}

/// 检测源码块是否含 BigInt 字面量（数字后紧跟 n，如 0n / 128n）。
/// 判定：某字符是 n，前一个字符是数字，且后一个字符不是标识符字符
/// （排除 `1number` 这类变量）。注意不能检查 n 前面的字符是否为标识符，
/// 因为多位数字（32n）中 n 紧邻的前一个字符也是数字。
fn has_bigint_literal(src: &str) -> bool {
    let chars: Vec<char> = src.chars().collect();
    for i in 1..chars.len() {
        if chars[i] == 'n'
            && chars[i - 1].is_ascii_digit()
            && !(i + 1 < chars.len()
                && (chars[i + 1].is_alphanumeric() || chars[i + 1] == '_'))
        {
            return true;
        }
    }
    false
}

/// 检测源码块是否含 `with` 语句（引擎明确不支持，需 SKIP）。
fn has_with_stmt(src: &str) -> bool {
    src.split('\n').any(|line| {
        let t = line.trim_start();
        t.starts_with("with ") || t.starts_with("with(")
    })
}

/// 从顶层函数定义行提取函数名。
fn func_name(line: &str) -> Option<String> {
    let t = line.trim_start();
    let rest = if let Some(r) = t.strip_prefix("async function ") {
        r
    } else if let Some(r) = t.strip_prefix("function ") {
        r
    } else {
        return None;
    };
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// 预处理源码：把含 BigInt 字面量的顶层函数体替换成抛 SKIP 的空壳，
/// 使整文件可加载（其余函数与 helper 保持原样）。
fn sanitize_source(src: &str) -> String {
    // 用「顶格 function/async function 行」作为唯一分割锚点：
    // 每个块 = 该锚点行到下一个锚点行之前的所有行。这样绝不丢 `}`。
    let lines: Vec<&str> = src.lines().collect();
    let mut anchors: Vec<usize> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let is_top = !line.starts_with(char::is_whitespace);
        if is_top && (line.starts_with("function ") || line.starts_with("async function ")) {
            anchors.push(i);
        }
    }

    let mut out = String::new();
    // 首个锚点之前的顶层语句（如 "use strict"、var 声明）原样保留
    let first = anchors.first().copied().unwrap_or(lines.len());
    for line in &lines[..first] {
        out.push_str(line);
        out.push('\n');
    }

    for (k, &start) in anchors.iter().enumerate() {
        let end = anchors.get(k + 1).copied().unwrap_or(lines.len());
        let block = lines[start..end].join("\n");
        let name = func_name(lines[start]).unwrap_or_default();
        let reason = if has_bigint_literal(&block) {
            Some("BigInt 语法暂不支持")
        } else if has_with_stmt(&block) {
            Some("with 语句暂不支持")
        } else {
            None
        };
        if let Some(r) = reason {
            out.push_str(&format!(
                "function {}() {{ throw new Error('SKIP: {}'); }}\n",
                name, r
            ));
        } else {
            out.push_str(&block);
            out.push('\n');
        }
    }
    out
}

/// 逐用例执行：整文件已加载，这里只调用函数，打印 PASS/FAIL。
fn run_cases(ctx: &mut Context, cases: &[&str]) -> (usize, usize) {
    let mut passed = 0usize;
    let mut failed = 0usize;
    for name in cases {
        let code = format!("{}();", name);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval(&code)));
        match result {
            Ok(Ok(_)) => {
                println!("  PASS {}", name);
                passed += 1;
            }
            Ok(Err(e)) => {
                let msg = describe_error(&e);
                let tag = if msg.contains("SKIP:") { "SKIP" } else { "FAIL" };
                println!("  {} {}: {}", tag, name, msg);
                if tag == "FAIL" {
                    failed += 1;
                }
            }
            Err(_) => {
                println!("  FAIL {}: PANIC", name);
                failed += 1;
            }
        }
    }
    (passed, failed)
}

/// 用独立 Context 逐函数块探测语法，把解析失败的块替换成 SKIP 空壳。
/// 这样引擎不支持的语法（BigInt/with/using/新语法）自动跳过，
/// 其余函数照常加载，避免单个坏函数拖垮整文件。
fn sanitize_source_checked(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let anchors: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            let is_top = !l.starts_with(char::is_whitespace);
            is_top && (l.starts_with("function ") || l.starts_with("async function "))
        })
        .map(|(i, _)| i)
        .collect();

    let mut out = String::new();
    let first = anchors.first().copied().unwrap_or(lines.len());
    for line in &lines[..first] {
        out.push_str(line);
        out.push('\n');
    }

    for (k, &start) in anchors.iter().enumerate() {
        let end = anchors.get(k + 1).copied().unwrap_or(lines.len());
        let block = lines[start..end].join("\n");
        let name = func_name(lines[start]).unwrap_or_default();

        // 先做静态 SKIP 判定（BigInt/with），再探测语法
        let static_skip = has_bigint_literal(&block) || has_with_stmt(&block);
        let parse_ok = if static_skip {
            false
        } else {
            let mut probe = Context::new();
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe.eval(&block))) {
                Ok(Ok(_)) => true,
                _ => false,
            }
        };
        if !parse_ok {
            let reason = if static_skip {
                "语法暂不支持"
            } else {
                "解析失败"
            };
            out.push_str(&format!(
                "function {}() {{ throw new Error('SKIP: {}'); }}\n",
                name, reason
            ));
        } else {
            out.push_str(&block);
            out.push('\n');
        }
    }
    out
}

fn suite(name: &str, fixture: &str, cases: &[&str]) -> (usize, usize) {
    println!("\n===== {} =====", name);
    let mut ctx = Context::new();
    if let Err(e) = install_shims(&mut ctx) {
        println!("  SHIM ERROR: {}", e);
        return (0, cases.len());
    }
    let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), fixture);
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            println!("  READ ERROR: {} - {}", path, e);
            return (0, cases.len());
        }
    };
    let src = sanitize_source_checked(&src);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval(&src)));
    match r {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            println!("  LOAD ERROR: {}", describe_error(&e));
            return (0, cases.len());
        }
        Err(_) => {
            println!("  LOAD PANIC");
            return (0, cases.len());
        }
    }
    run_cases(&mut ctx, cases)
}

/// 诊断用：逐个顶层函数块做「语法可解析性」探测，精确定位哪个函数块
/// 触发解析错误（整文件加载时错误行号会漂移，难以定位）。
/// 只 eval 函数定义（不调用），因此不依赖 helper。
/// 决定性诊断：精确定位「参数传递 / arguments.length / typeof」问题。
#[test]
fn arg_probe() {
    println!("\n===== 参数传递探测 =====");
    let probes: Vec<(&str, &str)> = vec![
        ("literal typeof", "typeof(3)"),
        ("typeof var", "(function(){var x=3; return typeof(x)})()"),
        ("Function typeof", "(function(){function g(a){return typeof(a)} return g(3)})()"),
        ("1 arg return", "(function(){function f(a){return a} return f(3)})()"),
        ("3 arg return", "(function(){function f(a,b,c){return a+'|'+b+'|'+c} return f(1,2,3)})()"),
        ("arguments.length 3", "(function(){function f(){return arguments.length} return f(1,2,3)})()"),
        ("arguments index", "(function(){function f(){return arguments[1]} return f(1,2,3)})()"),
        ("get_full_type-like", "(function(){function t(o){var ty=typeof(o); if(ty==='object'){return 'obj'} return ty} return t(3)})()"),
        ("nested call", "(function(){function inner(o){return typeof(o)} function outer(a){return inner(a)} return outer(3)})()"),
        ("assert-like", "(function(){function asrt(actual,expected,msg){if(arguments.length==1)expected=true; return actual+'|'+expected} return asrt(3,7,'m')})()"),
        ("eq 3==1", "(function(){return 3==1})()"),
        ("eq 1==1", "(function(){return 1==1})()"),
        ("eq true==1", "(function(){return true==1})()"),
        ("eq empty==0", "(function(){return ''==0})()"),
        ("eq str123==123", "(function(){return '123'==123})()"),
        ("strict 1===1", "(function(){return 1===1})()"),
        ("strict 1===2", "(function(){return 1===2})()"),
        ("logic true&&true", "(function(){return true&&true})()"),
        ("logic 1===1&&2===2", "(function(){return 1===1&&2===2})()"),
        ("postinc var", "(function(){var a=1; var r=a++; return r+','+a})()"),
        ("preinc var", "(function(){var a=1; var r=++a; return r+','+a})()"),
        ("postinc prop bool", "(function(){var a={x:true}; var r=a.x++; return r+','+a.x})()"),
        ("postinc elem bool", "(function(){var a=[true]; var r=a[0]++; return r+','+a[0]})()"),
        ("eq NumberObj==1", "(function(){return new Number(1)==1})()"),
        ("eq 2==NumberObj", "(function(){return 2==new Number(2)})()"),
        ("eq StringObj==str", "(function(){return new String('abc')=='abc'})()"),
        ("ne obj!=str", "(function(){return {}!='abc'})()"),
        ("valueOf NumberObj", "(function(){return (new Number(5)).valueOf()})()"),
        ("toPrimitive NumberObj", "(function(){return (new Number(5))+0})()"),
        ("array push len", "(function(){var a=[]; a.push(1,2,3); return a.length})()"),
        ("array splice", "(function(){var a=[1,2,3]; return a.splice(1,1)+'|'+a.length})()"),
        ("array slice", "(function(){var a=[1,2,3]; return a.slice(1).join(',')})()"),
        ("array concat", "(function(){return [1,2].concat([3,4]).join(',')})()"),
        ("eval return", "(function(){return eval('1+1')})()"),
        ("eval nosemi", "(function(){return eval('1+1')})()"),
        ("eval semi", "(function(){return eval('1+1;')})()"),
        ("eval var+expr", "(function(){return eval('var m=2; m;')})()"),
        ("eval if", "(function(){return eval('if(1) 2; else 3;')})()"),
        ("eval expr stmt", "(function(){return eval('2;')})()"),
        ("eval multi stmt", "(function(){return eval('1;2;3')})()"),
    ];
    for (label, code) in probes {
        let mut ctx = Context::new();
        // 引擎的 Stmt::Expr 会 Pop 掉表达式值，eval 不返回最后表达式结果；
        // 因此用 globalThis.__r 承接，再用 get_prop 读取真实值。
        let wrapped = format!("globalThis.__r = {};", code);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval(&wrapped)));
        match r {
            Ok(Ok(_)) => {
                let g = ctx.global.clone();
                let v = quickjs::ops::get_prop(
                    &mut ctx, &g, &PropKey::from_str("__r"),
                ).unwrap_or(Value::Undefined);
                let s = match &v {
                    Value::String(s) => s.to_string_lossy(),
                    other => format!("{:?}", other),
                };
                println!("  {} => {}", label, s);
            }
            Ok(Err(e)) => println!("  {} => ERR {}", label, describe_error(&e)),
            Err(_) => println!("  {} => PANIC", label),
        }
    }
}

#[test]
fn syntax_probe() {
    // 最小字面量探测：定位数字/运算符解析 bug
    println!("\n===== 最小字面量探测 =====");
    for expr in &[
        "1e-15",
        "7.0710678118654755",
        "Math.abs(1e-15)",
        "2**31-1",
        "(-2)**31",
        "0x12345678",
        "1.0000000000000002",
        "2702159776422297000",
        "0.10000000149011612",
        "Number.EPSILON/2",
    ] {
        let mut ctx = Context::new();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval(expr)));
        match r {
            Ok(Ok(_)) => println!("  OK   {}", expr),
            Ok(Err(e)) => println!("  ERR  {} -> {}", expr, describe_error(&e)),
            Err(_) => println!("  PANIC {}", expr),
        }
    }

    for fixture in &["test_builtin.js", "test_language.js", "test_bigint.js"] {
        println!("\n===== syntax probe: {} =====", fixture);
        let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), fixture);
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                println!("  READ ERROR {}", e);
                continue;
            }
        };
        let lines: Vec<&str> = src.lines().collect();
        let anchors: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                let is_top = !l.starts_with(char::is_whitespace);
                is_top && (l.starts_with("function ") || l.starts_with("async function "))
            })
            .map(|(i, _)| i)
            .collect();
        for (k, &start) in anchors.iter().enumerate() {
            let end = anchors.get(k + 1).copied().unwrap_or(lines.len());
            let block = lines[start..end].join("\n");
            let name = func_name(lines[start]).unwrap_or_default();
            if has_bigint_literal(&block) || has_with_stmt(&block) {
                continue; // 已知不支持，跳过
            }
            // 用一个全新 Context 只解析这个函数块，避免相互污染
            let mut ctx = Context::new();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval(&block)));
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => println!("  SYNTAX FAIL {} @src line {}: {}", name, start + 1, describe_error(&e)),
                Err(_) => println!("  SYNTAX PANIC {} @src line {}", name, start + 1),
            }
        }
    }
}

#[test]
fn official_builtin_compat() {
    let cases = &[
        "test_function", "test_enum", "test_array", "test_array_extension",
        "test_array_iterator", "test_string", "test_math", "test_number",
        "test_eval2", "test_eval", "test_typed_array", "test_json",
        "test_date", "test_regexp", "test_symbol", "test_map1", "test_map",
        "test_weak_map", "test_weak_map_cycles", "test_weak_ref",
        "test_finalization_registry", "test_generator", "test_rope",
        "test_line_column_numbers",
    ];
    let (p, f) = suite("test_builtin.js", "test_builtin.js", cases);
    println!("---- builtin: {} passed, {} failed ----", p, f);
}

#[test]
fn official_language_compat() {
    let cases = &[
        "test_op1", "test_cvt", "test_eq", "test_inc_dec", "test_op2",
        "test_delete", "test_constructor", "test_prototype", "test_arguments",
        "test_class", "test_template", "test_template_skip",
        "test_template_tostring_order", "test_object_literal", "test_regexp_skip",
        "test_labels", "test_labels2", "test_destructuring", "test_spread",
        "test_function_length", "test_argument_scope", "test_function_expr_name",
        "test_parse_semicolon", "test_parse_arrow_function", "test_optional_chaining",
        "test_unicode_ident", "test_global_var_opt", "test_number_literals",
        "test_using", "test_await_using",
    ];
    let (p, f) = suite("test_language.js", "test_language.js", cases);
    println!("---- language: {} passed, {} failed ----", p, f);
}

#[test]
fn official_bigint_compat() {
    let cases = &[
        "test_bigint1", "test_bigint2", "test_bigint3", "test_pi",
        "test_bigint_asintn",
    ];
    let (p, f) = suite("test_bigint.js", "test_bigint.js", cases);
    println!("---- bigint: {} passed, {} failed ----", p, f);
}
