# quickjs-rust — QuickJS 的 Rust 重写

用 **纯 Rust（零第三方依赖）** 实现的 JavaScript 引擎，覆盖 TVBox 爬虫脚本所需的
ES Module、async/await、Promise、定时器、正则、JSON、Map/Set 等能力。

## 目录结构

```
quickjs-rust/
├── Cargo.toml
├── Cargo.lock
└── crates/quickjs/
    ├── Cargo.toml
    └── src/
        ├── lexer.rs
        ├── parser.rs
        ├── ast.rs
        ├── bytecode.rs
        ├── compiler.rs
        ├── interp.rs
        ├── ops.rs
        ├── realm.rs
        ├── value.rs
        ├── error.rs
        └── builtins/
```

## 构建

```bash
cargo build --release
```

## 嵌入

```rust
use quickjs::realm::Context;
use std::rc::Rc;

let mut ctx = Context::new();
ctx.eval("globalThis.answer = 1 + 2").unwrap();
ctx.set_module_loader(Rc::new(|_ctx, name| {
    Ok(std::fs::read_to_string(name).map_err(|e| e.to_string())?)
}));
ctx.run_event_loop().unwrap();
```

## 主要能力

- 词法、AST、字节码编译与栈式解释器。
- 闭包、TDZ、类、继承、getter/setter、私有字段、生成器、async/await。
- Object、Array、String、Number、Math、JSON、RegExp、Map/Set、Date、Promise 等内建库。
- 静态 ES Module、实时导出绑定、循环导入、可注入模块加载器。
- 微任务、定时器与宿主后台任务轮询。

## 与 C 版 QuickJS 的差异

- 不支持 BigInt、Proxy 完整 trap、async generators、`with`。
- 不支持正则 lookbehind 与 Unicode 属性类。
- 不提供 QuickJS 字节码持久化格式。
- 使用 `Rc<RefCell>` 管理对象，循环引用在 Context 生存期内不回收。
- 严格模式采用单一近似语义。

## 架构

1. `lexer` 与 `parser` 生成 ESTree 风格 AST。
2. `compiler` 将 AST 编译为函数模板与字节码指令。
3. `interp` 执行字节码，处理异常展开、生成器与 async 恢复。
4. `realm` 管理 Context、内建对象、模块与作业队列。
