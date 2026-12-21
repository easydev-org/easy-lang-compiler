# 七语言对齐与前端语义/类型推断计划

目标：持续迭代直到 7 个 demo 语言（jamo/chamo/jsomo/eramo/cimo/komo/damo）与各自参考语言特性基本对齐、成熟；
标准库调用必须是真实宿主调用（JVM/CLR/JS/Node 等），HIR/MIR 保持目标无关（`Callee::Foreign`），
新增 IR/AST 变体一律追加在末尾保持 postcard tag 稳定，`ext/<target>/...` 只放平台绑定代码。

## 0. 进行中工作收尾（立即完成）

### 0.1 damo `dart:isolate`（已实现，待全量回归后提交）
- 前端：`ReceivePort()`、`Isolate.spawn(worker, arg)`、`rp.sendPort`/`rp.first`/`rp.close()`、
  `SendPort.send`；辅助函数 `__dart_port_send`/`__dart_rp_first`/`__dart_isolate_run`；
  Dart 大写类型参数 `SendPort port` 解析。
- 差分测试：`tests/demo_syntax_diff.rs::damo_dart_isolate_spawn_receiveport_vs_dart`（3 例 vs `dart run`）。
- 验收：单测通过 + 全量回归通过后提交推送。

### 0.2 jamo `Locale` / 区域敏感 `String.format`
- `HostObj` 追加 `JdkLocale` / `JdkCurrency` / `DoubleBox`；`Locale.*` 静态字段、
  `Locale.getDefault/forLanguageTag/getLanguage/getCountry/getDisplayName/toLanguageTag/equals`、
  `Currency.getInstance/getCurrencyCode/getSymbol/getDefaultFractionDigits`。
- `String.format(Locale, fmt, args...)`：`box-double(D)J` 处理 `%f`；`format_java_loc` 按 locale
  使用小数分隔符/千分位（`en_US` `,`/`.`；`de_DE` `.`/`,`；`fr_FR` U+202F/`,`）。
- 差分测试：`jamo_jdk_locale_format_vs_javac`（解释器 + JVM 目标 vs `javac`+`java`；断言字节码含真实
  `java/util/Locale`、`java/util/Currency`、`java/lang/String/format(Ljava/util/Locale;...)` 引用）。
- 验收：上述差分通过，spec 的 locale 项收窄。

### 0.3 参考 JVM 抖动加固
- kotlinx 差分测试参考 `java` 运行加入一次重试；`combined` 用例 `withTimeoutOrNull` 放宽。

## 1. 前端语义/类型推断层（jamo 优先，LSP 可用）

### 1.1 现状与目标
- 现状：`typecheck.rs` 仅 127 行、`CT { Int, Bool, Str, Float, Any }`；`Call/Method/Field/Index/Lambda`
  返回 `Any`；emitter 靠 `RefCell` 启发式表猜类型；AST 无 span；MIR `MTy` 只有机器宽度。
- 目标：带 span 的语义分析层，输出每个表达式/声明的 `TypeInfo` 与符号绑定，供 emitter 与 LSP 共用；
  复杂 `java.util.stream` 链与无显式类型 lambda 可自动推断。

### 1.2 阶段 A：类型表示 + Span + 符号表
- `TypeInfo`：标量、`Class(id, args)`、`Array(elem)`、参数化 `List/Set/Map/Stream/Optional/Collector`、
  `Fn(params, ret)`、`TypeVar(id)`、`Wildcard(bound)`、`Nullable`、`Unknown/Error`。
- `Span`/`NodeId`（parser 记录行列；必要时旁路表映射节点→span，减少构造点改动）。
- `SymbolTable`：作用域、声明、成员表、imports；输出只读查询接口。

### 1.3 阶段 B：JVM 泛型签名提取（class 文件 `Signature` 属性）
- 数据源：JDK `lib/modules`（`jimage`/JRT）与 classpath jar 中的 `.class`。
- 解析器：常量池 + 类/方法/字段 `descriptor` 与 `Signature`；解析 JVMS 泛型签名
  （`<T:Ljava/lang/Object;>`、`-TT;`、`+TR;`、`*`、嵌套参数化类型）。
- 验证样例：`Stream.map` `<R> Stream<R> map(Function<? super T,? extends R>)`、
  `Stream.collect` `<R,A> R collect(Collector<? super T,A,R>)`、
  `Collection.stream() -> Stream<E>`、`Collectors.toList() -> Collector<T,?,List<T>>`、
  `Collectors.groupingBy -> Collector<T,?,Map<K,List<T>>>`。
- 位置：解析/提取在 host 侧（或 build 期预生成），wasm 前端通过 `ExternalTypeTable` 接收；
  共享纯 Rust 解析 crate。
- HIR/MIR 不承担推断；可按需附带只读语义侧表。

### 1.4 阶段 C：双向类型推断 + 约束求解
- `synth(expr)` 自底向上产生类型变量/约束；`check(expr, expected)` 处理 lambda 实参、`collect`、
  `return`、赋值等目标类型。
- 泛型实例化：类型变量上下界统一；wildcard 捕获/转换的实用子集；`var` 由初始化表达式推断；
  lambda 参数由 SAM 目标接口反推；重载按参数类型选最具体签名。
- stream/集合签名建模：`Stream<T>`/`IntStream`/`Collectors`/`Comparator`/`Optional`/`Function` 等。
- 无法推断时产生诊断（建议显式类型），不静默降级。

### 1.5 阶段 D：LSP 查询层
- wasm 前端导出 `analyze(src)`，返回 JSON：span、类型、符号、诊断、补全期望类型。
- LSP：`type_at(offset)`、hover、completion、goto-definition/references、diagnostics。
- 增量：按打开文件重跑分析遍，无需全项目。

### 1.6 阶段 E：emitter 接入
- `emit_program` 消费 `TypedAst`，替换 `receiver_class_of`/`var_types`/`record_var_class`/
  `__dart_typed` 类启发式（逐步迁移，先 jamo stream/集合/变量）。
- 保持 IR 契约与差分测试不回归。

## 2. 剩余语言缺口（按优先级）

1. jamo `java.lang.reflect.Proxy` 动态代理（`Proxy.newProxyInstance` + `InvocationHandler`）。
2. jamo 真实多线程语义（JVM 目标真实 `Thread`/`synchronized`/`volatile`/`ExecutorService`）。
3. damo `dart:ffi` 指针/结构体内存；BigInt JSON；异步 `Process.start`/stdin 流；HTTPS/TLS。
4. komo `java.*` 互操作路线（JVM 目标启用 `ext/jvm` 真实 JDK 调用，或明确 out_of_scope）；
   真 OS 线程并行、跨 dispatcher StateFlow 原子更新、自定义 `ContinuationInterceptor`。
5. eramo 真正 OS 线程并行；cimo modules/header units、完整 SFINAE/concept 包容、constexpr 堆/指针。

## 3. 每轮工作流与验收
- 实现真实宿主支持 → 差分测试逐行对照参考工具链 → 更新 `specs/demo_language_subset.json`
  → 构建 wasm（`touch crates/demos-core/src/lib.rs` 后 `cargo build --release --target wasm32-unknown-unknown --workspace`）
  → 全量回归 `--test-threads=1`（`demo_syntax_diff` + parity/programs/interop/targets/all_native/ub/subset_spec）
  → 清理探针文件（`tests/_probe.rs`、`tests/_dump.rs`、`crates/demos-core/tests/tmp_*.rs`）
  → 两仓库提交并推送（代理 `http://mihomo.infra.svc:7890`）。
- 已知可忽略的预存失败：`backend_gate_consistency`、`mir_rtlib_multi`（clr）、`gorn_collections::list_of_strings_and_split`。
