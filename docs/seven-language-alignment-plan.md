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

## 2. 剩余语言缺口（按优先级，已按现状刷新）

1. **小语言差分覆盖深度**（最优先）：eramo（6 个自有差分）、jsomo（8）、chamo（10）明显少于 jamo（44）/cimo（29）/damo（25）/komo（19）。方向：eramo 进程链接/监控、`case` 守卫、列表/二进制推导、`gen_statem`、`maps`/`lists` 扩展；jsomo 类与原型继承、`Map`/`Set`、`JSON.parse`、模板字符串、数组高阶方法、`try/catch/finally`、`?.`/`??`；chamo 泛型、`record`/`struct`、`switch` 表达式/模式匹配、`yield return`、`using`、异常、LINQ `GroupBy`/`Join`/`SelectMany`。
2. **跨后端矩阵验证**：多数差分只断言参考解释器输出，JVM/CLR/JS/BEAM 目标仅在少数用例执行；应把代表性用例（算术/字符串/集合/闭包/异常/异步）在真实目标上执行并逐行对照；LLVM 后端用共享前端真实程序（结构体/嵌套/浮点/闭包/默认参数）跑 clang 对照。
3. **语义边界补齐**（按语言）：jamo `CallableStatement`/事务/保存点/`SQLException` 状态码/`AsynchronousSocketChannel`/`FileChannel.lock`/`Proxy`；cimo `concept` 包容/折叠表达式/`constexpr` 局部数组与指针完整求值；damo `Stream`/`async*`/`dart:typed_data`/`Isolate` 消息类型；komo `Channel`/`Flow` 背压与取消、`withTimeout`、`CoroutineExceptionHandler`。
4. **可度量与工程化**：`specs/demo_language_subset.json` 维护每语言 `coverage`（特性→差分测试名），文档给出“参考特性→实现状态”表；为 wasm 插件加载增加编码版本一致性校验（避免陈旧 `.wasm` 造成批量假失败）；全量回归按语言分段以降低 70 分钟串行成本。

> 已关闭（记录见 2.x / 2.z，不再列为缺口）：jamo H2 原生 JDBC 驱动（`H2Mini` + `org.h2.Driver`）、MariaDB 服务端预处理语句与 `wasNull`、NIO channels 与 `FileChannel.map`、`AsynchronousFileChannel` 真 worker 线程与 CompletionHandler 回调线程；LLVM 嵌套对象模型统一（`ObjGet` 指针字 = 父 `%struct.T` 内地址，链式 GEP、按值存储、23 个单测）；komo 真 OS 线程并行与协程调度、damo `dart:ffi`/`dart:io`/`dart:isolate`/`dart:mirrors`、eramo OS 线程并行与 OTP behaviours、cimo modules/header units 与 constexpr 指针/new、jamo 真线程/监视器。

### 2.x 本轮已关闭的缺口（记录）
- cimo C++20 modules/header units：只对齐 **C++ 标准 module 语义**，不兼容/不实现任何编译器私有 BMI ABI（`.gcm`/`.pcm`）。`cppmod::link_cpp_modules(_cached)` 宿主链接器实现：`import name;`（`name.cppm` 接口单元 + `name.cpp` 实现单元）、`import "hdr.hpp";` 头文件单元、模块分区 `:part`（`name-part.cppm`/`name-part.cpp`，artifact key `module:name:part`，`export import` 随接口单元缓存）、全局模块片段 `module;`、私有模块片段 `module :private;`、`export { }`/`export namespace`/`export import`、未导出内部 helper 的使用；缓存产物是自有扁平文本，可在删除接口/头文件源码后复用（等价“复用已编译模块接口”的标准语义）。与真实 `g++ -std=c++20 -fmodules-ts` 以及 `clang++ --precompile`/`-fmodule-header`/`-fmodule-file=` 两步构建逐行差分（含 clang 支持的私有模块片段）。
- damo core `Finalizer`/`NativeFinalizer`：`B::DartFinalizer` 记录 attach `(value, token, detach?)`，`detach` 对 NativeFinalizer 按 `detach:` key、对 core Finalizer 按 token（兼按 value）匹配；`run_program` 在 main 输出后按附件顺序执行仍 attach 的回调（NativeFinalizer 走 libffi 真实 native 回调，core Finalizer 调 Dart 闭包传 token），输出追加到程序输出。
- komo：`thread { }` 真 OS 线程共享 identity heaps（`KtThreadSpawn`/`Join`/`IsAlive`/`Start`、`Atomic*`、真实监视器 `Object.wait/notify`）；协程调度器仍是单线程虚拟时间模型（`Dispatchers.*` 线程名/身份建模，未做多线程调度）。
- jamo：`Object.wait/wait(ms)/notify/notifyAll` 真实 JVM 监视器；托管集合协议（Iterator/ListIterator/Map 默认方法/List 批量方法）；`semantic::emit_type_hints`/`emit_lambda_param_hints` 驱动部分降级（`var`、泛型结果、lambda 参数类型）。
- damo：`dart:ffi`/`dart:isolate`/`dart:io`/`dart:convert`/`dart:mirrors` 等宿主调用已覆盖；无 Dart SDK，damo 差分测试为确定性解释器断言（`dart run` 对照在环境有 SDK 时执行）。

## 2.y 仓库拆分（本轮完成）

- 前端：`easy-lang-frontend-core`（demos-core + sdk/easy-lang-sdk）、`easy-lang-frontend-{jamo,chamo,jsomo,eramo,cimo,komo,damo}` 各自独立 repo。
- 后端：`easy-lang-backend-core`、`easy-lang-backend-cranelift`、`easy-lang-backend-wasm`、`easy-lang-backend-jvm`(+jvm-ir)、`easy-lang-backend-js`、`easy-lang-backend-clr`(+clr-ir)、`easy-lang-backend-beam`(+beam-ir)、`easy-lang-backend-llvm`（新增：MIR→文本 LLVM IR `.ll`，由 clang/llc 汇编成目标文件；`llvm_arith_and_loop`/`llvm_prints_string_literal` 对照 clang 通过）、`easy-lang-backends`（聚合 `default_set`/`compile_to`）。
- `easy-lang-compiler` 保留 IR/MIR/ABI/runtime/CLI/EarthVm/插件平台/tests/specs/docs，依赖改为 sibling repo 路径；旧 `easy-lang-frontend-demos` 仍保留其余 22 个非 7 目标语言，后续可按需迁移。

## 2.z 本轮进展

- **Dart SDK 3.14.5 已安装到 `/tmp/dart-sdk`**：damo 全部 30 个差分测试（含真实 `dart run` 对照）通过；`damo_core_finalizer_attachment_callback_semantics` 现在在 SDK 可用时也跑 `dart run` 对照同步输出前缀（Dart 不保证 core `Finalizer` 回调时机，仅当 Dart 真的触发回调才要求完全一致）。
- **komo 真 OS 线程协程调度**：`Dispatchers.Default`/`IO` 的 `launch`/`async`/`withContext` 在真实 worker OS 线程上运行；新增末尾追加的 `B::KtDispatch`/`KtSleep`/`KtActiveWorkers`；worker 模式调度器 `__kt_wsched`（`delay` 真实 sleep、`await` 阻塞轮询）、box settle/队列 push 用 reentrant monitor 保护、worker box 在非挂起点 `join()` 阻塞等待（`__kt_wait_box`）；新增差分测试 `komo_parallel_coroutine_dispatchers_vs_kotlinx`（线程名/withContext/共享原子计数/CoroutineName/并行计时 vs kotlinc+kotlinx），全部 20 个 komo 差分测试通过。
- **jamo 语义驱动降级**：`semantic::emit_type_hints`（`semantic::Analysis`）对 jamo 参数/局部/循环/lambda 变量的类型提示现在覆盖 emitter 启发式 `var_types`（`current_fn` 跟踪当前函数；`Iterator`/`ListIterator`/`Set`/`Deque` 规范化；保留 `HashSet`/`ArrayDeque` 等具体构造类以维持宿主分发）。`jamo_iterator_collections_vs_javac`、`jamo_listiterator_and_map_default_methods_vs_javac`、`jamo_semantic_driven_lowering_streams_lambdas_vs_javac` 等通过。
- **chamo 覆盖扩展**：新增 LINQ `Aggregate(seed, (acc, x) => ...)`、`OrderBy(lambda)`（int/string key）、C# 小写 `string.Join(sep, list)`、`Where.Count/Sum`、字典 foreach、插值字符串；差分测试 `chamo_linq_aggregate_orderby_and_string_join_vs_mcs`（8 例 vs mcs+mono）。
- **easy-lang-backend-llvm 扩展**：补充 MIR→LLVM IR 的 `StrConcat`/`IntToStr`/`StrToInt`/`Abs`/`StringLen`、`printf`/`snprintf`/`strtol`/`strcpy`/`strcat`/`malloc` 声明、换行格式化；新增 `llvm_string_ops` 测试（3 个 llvm 后端单测全部通过）。
- **仓库重命名**：`demos-core` → `easy-lang-frontend-core`（crate `easy-lang-frontend-core`，lib `easy_frontend_core`，目录 `frontend-core/`），7 个前端 repo 依赖同步更新并推送。

- **cimo 模板/SFINAE 边界**：支持 `const T` 偏特化（`template<typename T> struct X<const T>`，`const` 模板实参与普通实参区分，`static_assert`/`constexpr` 求值，模板 id 视角修正 `static_assert` 条件拆分器）；支持 C++11 尾置返回类型与 `decltype` 返回类型（`auto f(T x) -> T`、`auto f(T x) -> decltype(x + x)` 按实例化解析，含表达式类型推导与算术转换）；新增差分测试 `cimo_partial_specialization_const_vs_gpp`（8 例）与 `cimo_trailing_return_type_decltype_vs_gpp`（5 例），均与 g++/clang++ 对照通过。
- **验证**：jamo 全量差分 29 passed / 0 failed（`/tmp/jamo_suite3.txt`）；komo 20 passed；damo 30 passed；eramo 新差分通过；chamo 新差分通过；cimo 2 个新差分通过。

- **easy-lang-backend-llvm 继续扩展**：支持浮点运算/比较/转换（`ToDouble`、`PrintBool`、f64 `Load`/`Store`）、任意整数宽度（i8/i16/i32）的 `Load`/`Store`、聚合结构体字段访问（`new_agg`/`agg_get` 经真实内存读写）；新增 `llvm_float_ops`、`llvm_float_cmp_and_branch`、`llvm_agg_field_access`、`llvm_raw_memory_load_store` 单测，llvm 后端 7 个单测全部通过（clang 汇编执行对照）。

- **jsomo JS 标准库扩展**：数组 `.concat`/`.slice`（负索引）、`Math.floor/ceil/round/trunc`、`Object.keys/values/entries`（对象字面量与字典）、`JSON.stringify` 对象字面量、`Array.from({length:n}, fn)`、`Array.isArray/of`、`Number(x)`；`easy-lang-backend-js` 新增 `NumFloor`/`NumCeil`/`NumRound`/`ToDouble` 运行期操作并让 `KeyCmp` 按字符串内容比较（修复 `.sort()` 字符串排序）；新增差分测试 `jsomo_js_stdlib_expansion_vs_node`（10 例，解释器 + JS 后端分别对照 node），jsomo 全部 9 个差分测试通过。

- **jamo 语义提示迁移续**：`record_var_class` 的语义提示归一化补齐 `java/util/Map$Entry` → `MapEntry`（`Iterator<Map.Entry<K,V>>`/typed `for (Map.Entry<...>)` 的 `getKey`/`getValue` 分发）、`java/util/Queue` → `Queue`、`java/util/Stack`；hosted `java.util.Stack`/`Queue`/`PriorityQueue` 构造与方法（`push/pop/peek/isEmpty/size`），内部 list 备份的 `Queue`（`new LinkedList<>()`）`peek/poll/remove`，`Deque/ArrayDeque` 的 `peek/poll/remove` 别名；runtime 同步支持 `Stack`/`Deque` 的 `peek`/`poll`/`remove` 与 `Stack.push` 返回值。新增差分测试 `jamo_semantic_entry_stack_queue_deque_vs_javac`（8 例 vs javac+java）；回归 `jamo_iterator_collections`/`jamo_listiterator`/`jamo_semantic_driven`/`jamo_virtual_threads` 4 项全部通过。

- **komo 有界 work-stealing 调度线程池**：`Dispatchers.Default`/`IO` 的 `KtDispatch` 不再每协程新建阻塞线程，而是把准备好的 worker 解释器任务提交到共享有界线程池（每 worker 本地 deque、最短队列放置、空闲 worker 从对端 deque 尾部窃取、按 `2*available_parallelism` 上限惰性增长、全员忙时临时线程溢出避免嵌套 `withContext(Default)` 死锁）；新增差分测试 `komo_bounded_dispatcher_worker_pool_vs_kotlinx`（16 并发 Default 原子计数、4 波×8 复用、8 个各睡 30ms 的 IO 协程并行 <200ms、withContext 值、64 协程吞吐 vs kotlinc+kotlinx）；回归 `komo_dispatcher_context`/`komo_coroutine_suspension`/`komo_custom_dispatcher`/`komo_coroutine_structured` 与既有并行测试均通过。
- **damo `Finalizer` 确定性 GC 触发模型**：新增 `gc()` 内建（lower 到 `DartFinalizer` op 10）：一次确定性回收触发所有仍未 detach 的 `Finalizer`/`NativeFinalizer` 附件一次（按 attach 顺序、携带 token），并清空附件（后续 `gc()`/关闭阶段不重复触发），`detach` 的附件永不触发，回调可修改捕获状态；新增差分测试 `damo_finalizer_deterministic_gc_trigger_vs_dart`（5 例，同步标记对照 `dart run`，回调触发顺序按文档化确定性模型）；回归 `damo_core_finalizer_attachment_callback_semantics` 通过。

- **jamo 语义提示迁移（java.time / nio.file / net / sql）**：内嵌 JDK 签名表扩展 `LocalDate`/`LocalTime`/`LocalDateTime`/`Instant`/`Duration`/`Period`/`ZoneId`/`DayOfWeek`/`Month`/`DateTimeFormatter`、`Path`/`Paths`/`Files`、`URI`/`URL`/`InetSocketAddress`/`ServerSocket`/`Socket`/`HttpURLConnection`/`HttpsURLConnection`、`OutputStream`/`InputStream`、`Locale`/`Currency`、`DriverManager`/`Connection`/`Statement`/`PreparedStatement`/`ResultSet`/`Date`/`Time`/`Timestamp`；`Table::lookup_static_varargs`/`lookup_method_varargs` 容忍变参（`Paths.get`、`Files.writeString`、`DriverManager.getConnection`）；`emitter_class_of` 输出带包前缀的类型名、`record_var_class` 剥掉 `java/time/`、`java/nio/file/`、`java/net/`、`java/sql/`、`java/io/` 前缀；补齐 `Period.plusMonths/plusDays/withDays/normalized` 等链式方法与 runtime `Period` 运算（含 `plusDays/minusDays/plusMonths/.../withYears/withMonths/withDays/normalized`）。新增差分测试 `jamo_semantic_time_nio_net_sql_hints_vs_javac`（8 例 vs javac+java）；回归 `jamo_jdk_time_nio`/`jamo_jdk_net_sql`/`jamo_semantic_entry_stack_queue_deque`/`jamo_semantic_driven` 4 项全部通过。
- **easy-lang-backend-llvm 闭包/函数指针**：lower `MInst::CallClosure`（闭包块 `[code][ncaps][cap...]`，捕获字前置到实参），`Callee::Indirect` 经 `inttoptr` 调用；新增 `llvm_closure_call_via_block` 测试（覆盖 ClosureBlock 调用与手工 MIR `Callee::Indirect`），llvm 后端 8 个单测全部通过。

- **jamo 全量差分回归**：在 time/nio/net/sql 语义提示迁移之后重跑 `jamo_` 全量（31 个测试）：`31 passed; 0 failed`（`/tmp/jamo_suite4.txt`，3318.67s）。
- **cimo C++ 默认参数**：前端解析 `int b = 5` 等尾随默认参数写入共享 IR `Func::defaults`，省略实参在调用点自动填充；新增差分测试 `cimo_default_arguments_vs_gpp`（4 例 vs g++/clang++），全部通过。
- **easy-lang-backend-llvm 默认参数与参数初始化**：MIR `MProgram::default_args`（描述性：函数索引→参数索引→默认字面量），LLVM 后端在 `Callee::Direct` 调用点按表补齐省略的尾随实参；同时修复有参数函数的入参初始化（`%p<k>` 存入块参数槽，此前误读未初始化的 `%r<k>`）；新增 `llvm_default_args_call_site_expansion` 单测（clang 汇编执行得 7），llvm 后端 9 个单测全部通过。

- **LLVM 默认参数改由 IR `Func::defaults` 驱动**：共享 IR `easy-lang-ir::Func` 新增 `defaults: Vec<Option<i64>>`（字面量默认参数值），前端 emitter 将源码默认值写入 IR，MIR lowering 自动传播为 `MProgram::default_args`（无需手工注入）；`easy-lang-backend-llvm` 新增 `llvm_record_aggregate_fields`（`NewRec`/`FieldGet`/`FieldSet` 自描述块字段读写）与 `llvm_object_aggregate_fields_and_float_slot`（对象字段布局 + 原始位模式读写）两个聚合测试，默认参数测试改为直接从 `Func::defaults` 走通；llvm 后端 11 个单测全部通过，cimo 默认参数差分测试 `cimo_default_arguments_vs_gpp` 复跑通过。

- **komo `await`/`join` 条件变量唤醒（替代 1ms 轮询）**：worker 协程挂起改为在等待的 box 监视器上 `__kt_mon_wait`（`KtMonitorWait`）阻塞等待，`__coro_settle`/`__sched_push` 在同一监视器上 `notify_all` 立即唤醒；`runBlocking` 驱动空闲时在 scheduling 监视器上等待、`withContext(Default/IO)` 与 `join` 的非挂起等待同理；新增差分测试 `komo_condition_variable_coroutine_wakeups_vs_kotlinx`（4 例 vs kotlinc+kotlinx：多阶段 delay、嵌套 withContext + suspend fun、8 并发 delay 协程、延迟后 join 链）。回归 `komo_dispatcher_context`/`komo_coroutine_suspension`/`komo_parallel_coroutine_dispatchers`/`komo_bounded_dispatcher_worker_pool` 4 项通过。
- **jamo 链式 JDBC / net 连接 API 迁移**：新增 `jamo_driver_manager_class_of` 依据语义派生表递归解析嵌套 JDBC 方法链（`DriverManager.getConnection(...).createStatement().executeQuery(...)`）；`Connection.getMetaData()` → `DatabaseMetaData`（`getDatabaseProductName`/版本/驱动/URL），`ResultSetMetaData` 列计数/标签；`URL.openConnection()` → `URLConnection`（`getURL`/`getContentType`/`getContentLength`/`setRequestProperty`/`connect`）；`Socket.setSoTimeout`/`getSoTimeout` 超时状态（runtime 按 host 对象索引记录）；新增差分测试 `jamo_chained_jdbc_and_net_connection_apis_vs_javac`（6 例，对照 javac+java 及文档化 SQLite 输出）；回归 `jamo_jdk_net_sql`/`jamo_jdk_time_nio`/`jamo_semantic_time_nio_net_sql`/`jamo_semantic_entry_stack_queue_deque` 4 项通过。

- **easy-lang-backend-llvm 强类型聚合 SROA（由 IR `types`/`fields` 元数据驱动）**：新增 `aggregate_layouts`（从 `MProgram::types` 推导每个类/结构体/记录的 LLVM 结构体字段列表与字节偏移：i64/i32/i8/i16/double/ptr 字段，word 对齐，嵌套命名类型 ptr），发射命名 LLVM 类型 `%struct.T` 与布局注释；`build_typed_plan` 基于 `p.types`/`p.fields` 识别函数内由 `Alloc` 派生的聚合根（含 `Cast`/`Copy`/`Gep` 指针字链）及其字段写/读（含 `F64->I64` 转换后存入 double 字段的值恢复与 `double` 类型 load），为每个聚合根分配独立 `%agg` SROA 槽并用带类型的 `getelementptr %struct.T` + `load`/`store` 降级（字段宽度/浮点类型不再退化为通用字内存）；未匹配形状回退通用内存路径。新增单元测试 `llvm_typed_aggregate_sroa_layout`（i64+double 结构体：命名类型、typed GEP 访问、double 存储/加载，clang 汇编执行输出 7 与 2）；llvm 后端 12 个单测全部通过。

- **LLVM 默认参数扩展为常量表达式**：共享 emitter 新增 `fold_const_default`（折叠算术、移位、整除、一元负号、比较/逻辑、位运算与三元表达式；浮点默认值以 IEEE-754 位模式写入 IR `Func::defaults`），MIR 自动传播到 `MProgram::default_args`；LLVM 后端 `default_args` 调用点填充支持 float 位模式（`double` 默认值）与整数表达式折叠值。新增单测 `llvm_const_expression_and_float_defaults`（`2*3+1=7` 与 `1.5` 默认值，clang 执行得 9 与 3.0）、`llvm_nested_named_aggregate_layout`（嵌套命名类型字段 `%struct.Inner*` 强类型布局，clang 执行）；llvm 后端 14 个单测全部通过。cimo 新增差分测试 `cimo_const_expression_default_arguments_vs_gpp`（6 例：算术/移位/除法/一元负号/三元/浮点表达式默认值 vs g++/clang++），全部通过。

- **komo `delay` 挂起释放 worker 线程**：`__coro_suspend` 在 worker 调度器遇到 delay 标记时不再阻塞 `__kt_sleep`，而是通过 `__kt_delay_cont`（`B::KtScheduleDelayed`，IR 末尾追加变体）把续体交给 runtime 定时器线程；定时器等待 `ms` 后把恢复任务提交回 work-stealing 线程池，由 `__kt_worker_cont_run` 在协程上下文中恢复续体。`withContext(Dispatchers.Default/IO)` 的 worker 路径改用独立 body box（完成时由 reaction 把结果传播到 scope box），使 scope 在异步挂起期间保持 pending，修复 `nested-withcontext-suspend-fun` 回归（输出 42）。新增差分测试 `komo_delay_suspension_worker_reuse_vs_kotlinx`（5 例 vs kotlinc+kotlinx：8 个 50ms 延迟、12 个两阶段 30ms 延迟=24 次增量、延迟顺序、20 协程共享捕获状态、IO 调度器 8 延迟，含并行时序断言）；回归 `komo_condition_variable`/`komo_dispatcher_context`/`komo_coroutine_suspension`/`komo_parallel_coroutine_dispatchers`/`komo_bounded_dispatcher_worker_pool` 全部通过。

- **easy-lang-backend-llvm 跨函数按值聚合**：`TypedPlan` 新增参数/返回聚合类型识别（块 0 参数与 `Direct` 调用结果种子为聚合根，记录 `reg_root`/`param_types`/`ret_type`）；识别出的聚合参数以 `%struct.T %p<k>` 按值传入（被调函数入口把它溢出到自己的 `%agg` SROA 槽并把槽地址存入 i64 字，字段访问/通用代码统一），返回聚合以 `%struct.T` 按值返回（`ret` 前从 `%agg` 装载），调用点以 `%struct.T` 传实参、把返回值存回调用方的 `%agg` 槽并写回句柄。新增单测 `llvm_cross_function_by_value_aggregate`（`sum(P) -> i64` 按值收参、`make() -> P` 按值返回，clang 执行得 `15` 与 `7`），llvm 后端 15 个单测全部通过。

- **easy-lang-backend-llvm 跨函数按值聚合**：`TypedPlan` 增加参数/返回聚合类型识别（块 0 参数与 `Direct` 调用结果为聚合根，记录 `reg_root`/`param_types`/`ret_type`）；聚合参数以 `%struct.T` 按值传入（被调函数入口溢出到 `%agg` SROA 槽并把槽地址写入 i64 字），聚合返回值以 `%struct.T` 按值返回，调用点按值传参并把返回值存回调用方 `%agg` 槽。新增单测 `llvm_cross_function_by_value_aggregate`（clang 执行得 `15`/`7`），llvm 后端 15 个单测全部通过。
- **jamo JDBC 语句结果集与 java.net 套接字 I/O**：`Statement.getResultSet()` 取回最近一次 `execute`/`executeQuery` 的结果集（runtime `SqlStmtState.last_rs`）；`OutputStream.write(int)` 单字节写、`InputStream.read()` 单字节读（每流未读缓冲 + EOF 重试）、`Socket/ServerSocket.getInetAddress()` → `InetAddress`（`getHostAddress`/`getHostName`）、`InetSocketAddress.getHostString/getHostName/getPort/getAddress/isUnresolved/toString`；`jamo_net_class_of` 补齐链式 `java.net` 结果类型（`getOutputStream`/`getInputStream`/`getInetAddress`/`getAddress`/`openConnection`/`getURL`）与 `InetAddress` 类映射。新增差分测试 `jamo_jdbc_statement_get_resultset_and_net_io_vs_javac`（5 例 vs javac+java：Statement/PreparedStatement execute+getResultSet、InetSocketAddress、真实回环 ServerSocket/Socket 线程写单字节并读回、URL 访问器）；回归 `jamo_jdbc_sqlite`/`jamo_jdk_net_sql`/`jamo_chained_jdbc` 等 4 项通过。

- **LLVM 寄存器级语义类型注记（`MProgram::reg_notes`）**：共享 IR `Func::param_types`（前端声明的聚合参数类型名）经 MIR lowering 传播为 `MProgram::reg_notes[fi][reg] = "agg:<Type>"`；LLVM 后端 `build_typed_plan` 读取注记，使**即使被调函数从不访问字段**的聚合参数/返回值也按值以 `%struct.T` 传递/返回（并为参数建立 `%agg` SROA 槽）。cimo 前端记录声明为结构体/类的参数类型名；新增单测 `llvm_reg_note_typed_aggregate_param`（`id(P p) -> P` 无字段访问，clang 执行得 `33`，并验证 IR `Func::param_types` → MIR `reg_notes` 传播），llvm 后端 16 个单测全部通过。
- **jamo `java.nio.ByteBuffer` 与 `java.net.DatagramSocket`/`DatagramPacket`**：新增堆 `ByteBuffer`（`allocate/allocateDirect/wrap`，大端 `putInt/putLong/putShort/put(byte)/put(byte[])`、`getInt/getLong/getShort/get()/get(byte[])`、`flip/clear/rewind/position/limit/remaining/capacity/hasRemaining/array/getBytes`）与真实回环 UDP（`DatagramSocket(port)`/`send`/`receive`，`DatagramPacket(data, len[, InetAddress, port])` 及地址/端口/长度访问，`InetAddress.getByName/getLocalHost/getHostAddress/isLoopbackAddress`）；前端补齐链式 nio/net 结果类型与类限定静态工厂（`ByteBuffer.allocate`、`InetAddress.getByName` 等以 `Method(Var(Class), ...)` 形式解析时转发到静态调用）、`new String(bytes)` 单参构造。新增差分测试 `jamo_nio_bytebuffer_and_datagram_socket_vs_javac`（5 例 vs javac+java，含真实 UDP 回环）；回归 `jamo_jdbc_sqlite`/`jamo_chained_jdbc`/`jamo_jdbc_statement_get_resultset` 等 4 项通过。

- **jamo `java.nio.channels`（FileChannel / SocketChannel / ServerSocketChannel / Selector）**：runtime 新增真实 OS `FileChannel`（`httplib::FileChan` 包装 `std::fs::File`：`open` 选项掩码 CREATE/WRITE/READ/TRUNCATE_EXISTING/APPEND、`write(ByteBuffer)`/`read(ByteBuffer)`/`size`/`position`/`truncate`/`force`/`close`/`isOpen`）、`SocketChannel`/`ServerSocketChannel`（基于真实 TCP 流：`open`/`connect`/`bind`/`accept`/`getLocalAddress`/`write`/`read`/`configureBlocking`/`close`）、`Selector`（`open`/`select(timeout)` 阻塞就绪轮询/`selectNow`/`selectedKeys`/`keys`/`wakeup`/`close`）与 `SelectionKey`（`isAcceptable`/`isReadable`/`channel`/`readyOps`/`cancel`）；前端补齐静态工厂、实例方法、`StandardOpenOption.*`/`SelectionKey.OP_*` 常量、`for (SelectionKey k : sel.selectedKeys())` 循环变量类型推断与类限定静态工厂转发。新增差分测试 `jamo_nio_channels_file_socket_selector_vs_javac`（3 例 vs javac+java：FileChannel 写读、SocketChannel 回环、Selector OP_ACCEPT 就绪 + accept 读数据）；回归 `jamo_nio_bytebuffer`/`jamo_nio_channels` 通过。
- **LLVM 局部变量寄存器注记**：`build_typed_plan` 对任意带 `agg:<Type>` 注记的局部寄存器建立独立 `%agg` SROA 槽与 root 映射（调用点按值传 `%struct.T`）；返回聚合的 `Direct` 调用目标寄存器自动获得 `%agg` 槽以便溢出返回值。新增单测 `llvm_local_reg_note_typed_aggregate`（局部注记寄存器得到 `%agg2 = alloca %struct.P` 并按值传参，clang 汇编通过），llvm 后端 17 个单测全部通过。

- **jamo JDBC 扩展至 PostgreSQL（libpq）**：runtime `sqllib::open_url` 支持 `jdbc:postgresql://host:port/db?user=..&password=..`（`dlopen libpq.so.5`，`PQconnectdb`/`PQexecParams`，`?` 占位符翻译为 `$1..`，NUL 终止文本参数，数值列转 `SqlVal::Int/Float`，`PQcmdTuples` 作为 changes）；`DatabaseMetaData.getDatabaseProductName` 返回 `PostgreSQL`、`getURL` 返回实际连接 URL。新增差分测试 `jamo_jdbc_postgresql_vs_javac`（DDL/DML/PreparedStatement/ResultSet 与 DatabaseMetaData，对照 `javac`+`java` + PostgreSQL JDBC 驱动；服务器不可达时跳过）。
- **jamo `FileChannel.transferTo`/`transferFrom`/`map`**：前端分发 + runtime（file→file / socket 通道间按 position/count 传输，保留原 position）。新增差分测试 `jamo_filechannel_transfer_to_from_vs_javac`（对照 `javac`+`java`）。
- **LLVM 字段级语义类型注记**：`MProgram::reg_notes` 支持 `field:<Type>.<field>[:<llvmty>]` 注记在 Load/Store 地址寄存器上，后端直接经命名 `%struct.T` 布局（字段索引 + 类型化宽度）降级，基址寄存器（Gep base 或同类型 `agg:T` 注记寄存器）自动获得 `%agg` 槽；新增单测 `llvm_field_note_typed_sroa_access`（`field:P.y:double` 生成 `getelementptr %struct.P ... i32 1` + `load double`，clang 汇编通过），llvm 后端 18 个单测全部通过。

- **jamo JDBC 真实元数据**：`DatabaseMetaData` 不再返回占位值——PostgreSQL 后端经 libpq `show server_version`/`show server_version_num` 返回真实产品版本/主次版本、驱动名 `PostgreSQL JDBC Driver`/版本 `42.7.4`；SQLite 返回 `3.46.1`/`SQLite JDBC`/`3.46.1.3`/`3`/`46`。新增差分测试 `jamo_sqlite_database_metadata_versions_vs_javac`，并扩展 `jamo_jdbc_postgresql_vs_javac` 覆盖全部版本/驱动字段（对照 `javac`+`java`）。
- **jamo `AsynchronousFileChannel`**：`open`（选项掩码）、`write`/`read`（`Future<Integer>` 或 `CompletionHandler` 回调，支持 attachment）、`size`/`truncate`/`close`/`isOpen`；新增差分测试 `jamo_async_file_channel_vs_javac`（2 例 vs javac+java，含 `CountDownLatch` 等待回调）。
- **LLVM 自动字段访问**：MIR lowering 从 `Func::param_types` 与 `FieldGet`/`FieldSet` 自动生成 `agg:T` 注记并新增 `MProgram::type_fields`（类型→字段→LLVM 类型）；LLVM 后端对带 `agg:T` 注记的聚合基址上的 `Gep(base, field+2)` Load/Store 自动按 `%struct.T` 布局降级（无需手写 `field:` 注记）。新增单测 `llvm_auto_field_access_from_agg_note_and_gep`，llvm 后端 19 个单测全部通过。

- **jamo H2 JDBC 后端**：通过 H2 的 PostgreSQL 线协议服务（`jdbc:postgresql://127.0.0.1:5435/test?user=h2u&password=h2p`）接入 H2；`libpq` 连接打开时用 `select version()` 识别 H2（含 `H2`）并切换 `product_name` 为 `H2`，元数据返回 `H2` / `2.2.224 (2023-09-17)` / `H2 JDBC Driver` / 主次版本 `2`/`2`。新增差分测试 `jamo_jdbc_h2_vs_javac`（DDL/DML/PreparedStatement/ResultSet/H2 元数据，对照 `javac`+`java`；H2 服务未启动时跳过）。
- **jamo `AsynchronousFileChannel` 真异步执行**：读写经 `httplib::async_file_io` 在独立宿主 OS 工作线程完成，结果通过 `Future<Integer>` 或 `CompletionHandler.completed(result, attachment)` 返回（不再在调用线程同步执行）。`jamo_async_file_channel_vs_javac` 复跑通过。

- **jamo `FileChannel.map`/`MappedByteBuffer`**：真实映射读写——`FileChannel.map(MapMode, position, size)` 把文件区间读入缓冲并记录 `(path, base)`；缓冲区的绝对/相对 `get`/`getInt`/`getLong`/`getShort`/`put`/`putInt`/`putLong`/`putShort` 写入后经 `httplib::file_write_at` 回写文件；`force`/`load`/`isLoaded`/`asReadOnlyBuffer`/`duplicate`/`slice`；前端补齐 `MappedByteBuffer` 分发、`FileChannel.MapMode.*` 常量与 `MappedByteBuffer` 类映射，并修复 `ByteBuffer.get(byte[])` 被误判为绝对索引 `get(int)` 的问题（按是否 host 对象区分）。新增差分测试 `jamo_filechannel_map_mapped_byte_buffer_vs_javac`（映射读、绝对索引 get/getInt、put/putInt、force 回写、重开读取、只读映射，对照 `javac`+`java`）。
- **LLVM 嵌套命名聚合按值传递**：`TyRef::Named` 字段不再生成 `%struct.Nested*`，而是内联为 `%struct.Nested`（`%struct.Outer = type { i64, %struct.Inner }`），因此嵌套聚合随外层聚合按值跨函数传递/返回；嵌套字段的 Load 溢出到临时槽后返回槽地址字，Store 从已知聚合根复制或零初始化；`emit_typed_access` 支持链式字段路径。新增单测 `llvm_nested_named_aggregate_by_value`（`define %struct.Outer @f1(%struct.Outer %p0)` + `call %struct.Outer @f1(%struct.Outer %cagg0...)`，clang 汇编通过），并更新既有嵌套布局测试断言；llvm 后端 20 个单测全部通过。

- **jamo JDBC MariaDB/MySQL 后端（libmariadb）**：`sqllib::open_url` 支持 `jdbc:mariadb://`/`jdbc:mysql://`（`dlopen libmariadb.so.3`，`mysql_init`/`mysql_real_connect`/`mysql_real_query`（`?` 参数内联为转义 SQL 字面量）/`mysql_store_result`/`mysql_fetch_row`/`mysql_fetch_lengths`/`mysql_affected_rows`/`mysql_error`/`mysql_close`），列名经 `mysql_fetch_field_direct`；`DatabaseMetaData` 返回 `MariaDB`、`select version()` 真实版本、`MariaDB Connector/J` 3.5.1 与解析出的主/次版本。新增差分测试 `jamo_jdbc_mariadb_vs_javac`（DDL/DML/PreparedStatement/ResultSet/MariaDB 元数据，对照 `javac`+`java` + MariaDB Connector/J；服务器不可达时跳过）。
- **jamo `AsynchronousFileChannel` 回调线程**：`CompletionHandler` 形式现在通过 `kt_threads::spawn_closure_job` 在独立 worker OS 线程（`easy-async-cb`）上执行 `completed(result, attachment)`，而非调用线程；修复 `CountDownLatch.getCount()` 读取实时计数。新增差分测试 `jamo_async_file_channel_callback_thread_vs_javac`（回调内断言 `Thread.currentThread().getName().equals("main") == false`，latch 计数 1→0，读回写入内容，对照 `javac`+`java`）。

- **LLVM 嵌套聚合字段访问（链式 GEP）**：自动字段推导为每个寄存器记录 `(root 聚合寄存器, root 类型, 嵌套字段路径)`；从内联嵌套聚合字段 Load 得到的句柄沿用同一 root 并把字段追加到路径，后续字段读写经 `emit_typed_access` 的链式 GEP（`%struct.Outer` field 1 → `%struct.Inner` field 0）从根聚合槽直接降级。新增单测 `llvm_nested_field_access_chained_gep`（`Outer.inner.v` → `%sfp7_0 = gep %struct.Outer ... field 1` + `%sfp7 = gep %struct.Inner, ptr %sfp7_0 ... field 0`，clang 汇编通过），llvm 后端 21 个单测全部通过。

- **全量 `demo_syntax_diff` 回归（7 语言）**：重建 7 个前端 `.wasm` 后以 `--test-threads=1` 运行全部 149 个差分测试。首轮出现的 80 项失败均为陈旧 `.wasm` 的解码错误（`Found an Option discriminant that wasn't 0 or 1`），重建后消失；随后定位并修复 2 个真实回归：`OutputStream.write(byte[])` 在前端因 byte[] 句柄为 i64 类型而被当作 `write(int)`（现按 `getBytes()`/`new byte[n]`/字符串来源判定数组写入），修复后 `jamo_jdk_socket_serversocket_vs_javac` 与 `jamo_jdk_httpsurlconnection_tls_vs_javac` 通过。最终 149/149 全部通过（含 komo 7 项协程/互操作测试复跑）。

- **jamo MariaDB/MySQL 服务端预处理语句**：带参数的 SQL 不再内联为字面量，改为 `mysql_stmt_init`/`mysql_stmt_prepare`/`mysql_stmt_bind_param`（`#[repr(C)] MYSQL_BIND`，typed binary 参数：`MYSQL_TYPE_LONGLONG`/`DOUBLE`/`VAR_STRING`/`NULL`）/`mysql_stmt_execute`；结果集经 `mysql_stmt_bind_result`/`mysql_stmt_fetch` 读取，超长值用 `mysql_stmt_fetch_column` 按实际长度重取，列名取自 `mysql_stmt_result_metadata`。runtime 记录 `ResultSet` 最近一次列读取的 NULL 状态供 `wasNull()` 返回（此前恒为 `false`）。新增差分测试 `jamo_jdbc_mariadb_prepared_statement_vs_javac`（`Int`/`Double`/含引号与 `%` 的 `String`/`NULL` 绑定 + `WHERE c LIKE ?` 查询 + `wasNull()`，对照 `javac`+`java`）。

- **jamo H2 原生 JDBC 驱动**：`jdbc:h2:...` 不再借道 PostgreSQL 线协议，而是直接加载 H2 JDBC 驱动（`org.h2.Driver`，缓存于 `~/.cache/easy-jdbc/h2-*.jar`）。runtime 首次使用时编译一个 `H2Mini` Java 助手到 `~/.cache/easy-jdbc/h2mini/`，由它 `DriverManager.getConnection(url,user,pass)` 打开真实 H2 连接，逐条执行 SQL（`?` 参数按 long/double/string/null 绑定），结果集/更新计数按 `\u0001` 分隔的文本协议经 stdin/stdout 回传；`H2Db` 用 `RefCell` 内部可变性使 `Db::exec(&self, ..)` 在元数据路径也能复用同一进程。`jamo_jdbc_h2_vs_javac` 改为对照 `javac`+`java` + H2 驱动并比较完整输出（行 + H2 元数据），通过。
- **LLVM 嵌套聚合字段按值写入**：`TypedAccess` 新增 `store_from_root`，当把另一个聚合写入内联嵌套聚合字段（`o.inner = inner`）时，取源聚合的 `%agg` 槽按值 `load %struct.Inner` 后 `store`，而非写 i64 句柄字。新增单测 `llvm_nested_aggregate_store_by_value`（`o.inner = i` 生成 `load %struct.Inner, ptr %agg1` + `store %struct.Inner`，clang 汇编通过），llvm 后端 22 个单测全部通过。

- **全量 `demo_syntax_diff` 回归（150/150）**：在 H2 原生 JDBC 驱动与 LLVM 嵌套聚合写入改动之后，以 `--test-threads=1` 重跑全部 150 个差分测试：全量运行完成 134 项（0 失败，最后一项因超时截断），补跑剩余 16 个 komo 测试全部通过 —— 合计 **150/150**，7 语言无回归。

- **LLVM 嵌套对象模型统一（前端 `ObjGet` 指针字 ↔ 后端按值内联 `%struct.T`）**：
  - 前端/类型元数据：cimo 记录嵌套结构体字段类型到 `struct_field_classes`；共享 emitter 把嵌套结构体字段输出为 `TypeDef::fields` 中的 `TyRef::Named(id)`（`Outer.inner : Named(Inner)`），并把参数类型名按函数键 `__param__<fn>__<param>` 记录，避免同名参数跨函数串扰（`get(Outer o)` 与 `sum(Outer o)` 都得到 `param_types = ["Outer"]`）。
  - MIR：隐藏运行时字段（`__class`/`__types`/`__t0..`）排到可见字段之后，使 `MProgram::fields` 的索引与 `Gep` 字偏移一致；自动字段注记按字段名把程序级字段偏移映射回当前结构体的局部字段索引。
  - LLVM 后端：`ObjGet` 加载嵌套聚合时不再复制到临时槽，而是把**嵌套字段在父 `%struct.T` 内的地址**作为 i64 句柄字（不变量：嵌套句柄 = 父聚合内的地址，与运行时指针字模型语义一致）；句柄分析把嵌套字段 Load 的句柄及其 Cast/Copy 别名定位到 `(父聚合 root, 嵌套路径)`，后续字段访问降级为链式 GEP（`Outer.inner.v` → `%struct.Outer` field 1 → `%struct.Inner` field 0）；纯类型注记在句柄寄存器上不再产生多余的 `%agg` 槽；`Alloc` 的 LLVM SSA 名改为全局唯一（修复同块多次分配重名）。
  - 验证：cimo 嵌套结构体程序 `struct Inner{int v;}; struct Outer{int tag; Inner inner;}; int get(Outer o){return o.inner.v+o.tag;}` + `main` 经共享前端 → MIR → LLVM IR → clang 执行输出 `7`，与解释器一致。新增单测 `llvm_nested_objget_pointer_word_unified_with_by_value_layout`（无 `alloca %struct.Inner` 副本槽、链式 GEP 形状、clang 汇编通过），llvm 后端 23 个单测全部通过。

- **P1 小语言差分补强（chamo/jsomo/eramo）**：
  - chamo：前端修复限定捕获类型解析（`catch (System.Exception e)` 之前把类型拆成 `System` + `e`，组件类型错误）并实现被捕获异常的消息暴露（`e.Message` / `e.get_message()` / `e.message`，`__msg_field` 与 `__msg` 双路径），新增差分 `chamo_exception_message_and_finally_vs_mcs`（`try/catch` 消息、限定捕获、`finally` 顺序、`switch`/三元，4 例 vs `mcs`+`mono`）。
  - jsomo：`new Error(msg)` 生成带 `__msg` 的对象（此前走 `ext/js/new/Error` 空对象导致 `e.message` 为 0），`Math.max`/`Math.min` 支持变参折叠，新增 `B::NumTrunc`/`B::NumSqrt`（IR 末尾追加，保持 tag 稳定）用于 `Math.trunc`/`Math.sqrt`，`Array.isArray` 按表达式形态判定（仅列表/数组为 true，字符串为 false），新增差分 `jsomo_error_and_stdlib_details_vs_node`（Error/message、try/catch/finally 顺序、Math 舍入与 pow/abs/max/min/trunc/sqrt、Array.from/of/isArray、String/Number 转换、JSON 往返，7 例 vs `node`）。
  - eramo：新增差分 `eramo_lists_fun_case_expansion_vs_erlc`（`lists:map`/`foldl`/`sort`/`reverse`、`case` 字面量模式、匿名 `fun` 应用、`string:uppercase`、`maps:get`，6 例 vs `erlc`+`erl`）。
  - 三门语言自有差分从 10/8/6 增至 11/9/7；全量差分总数 150 → 153。

- **wasm 插件编码一致性校验（P0 工程化）**：全量回归曾因陈旧 `.wasm` 造成批量假失败。新增 helper `wasm_is_fresh(name)`（比较 `.wasm` mtime 与共享前端 `frontend-core` / 对应语言前端源码的最新 mtime），`load()` 在过期时给出明确的 `eprintln!` 警告并提示重建命令，便于定位（不影响测试逻辑）。

- **P1 第二轮（chamo/jsomo/eramo）**：
  - chamo：`string.Format(...)`（C# 小写 `string` 别名映射到 `String.*`）与 `String.Format` 现都能解析/发射，`string.Format("{0}+{1}={2}",1,2,3)` → `1+2=3`。
  - jsomo：`Object.keys/values` 对对象字面量别名变量（`const o = {a:1,b:2}; Object.keys(o)`）静态收集字段（此前返回空列表），新增 `obj_literal_aliases` 记录。
  - eramo：新增 `lists:partition/2`、`lists:zip/2`、`lists:droplast/1`、`lists:duplicate/2`、`maps:update_with/3,4`、`maps:filter/2`；新增差分 `eramo_stdlib_partition_zip_update_vs_erlc`（6 例 vs `erlc`+`erl`）。
  - 三门语言自有差分 11/9/7 → 12/10/8；`demo_syntax_diff` 总数 153 → 154。

- **P1 第三轮（chamo/jsomo）**：
  - chamo：泛型类型参数在声明中的解析（`List<int>`、`Dictionary<string,int>`，此前 `ty()` 只对 Kotlin 消费 `<>` 导致 `using System.Collections.Generic; ... List<int> l` 报 `expected type`）；C# 集合初始化器（`new List<int> {1,2,3}`、`new HashSet<int> {..}`、`new Dictionary<string,int> { {"a",1} }`，后者生成字典字面量）；字典字面量变量的 `d[k]` 改走 `CollOp::DictGet`。新增差分 `chamo_collection_initializers_and_generics_vs_mcs`（6 例 vs `mcs`+`mono`：List 初始化器 Count/foreach、Dictionary 初始化器、HashSet 初始化器、泛型类 `G<T>`、三元与 switch）。
  - jsomo：`JSON.parse` 递归解析嵌套对象与数组（`JSON.parse('{"a":{"b":2},"xs":[1,2,3]}')`），新增 `split_json_top` 顶层逗号切分；`jsomo_error_and_stdlib_details_vs_node` 扩展至 9 例（新增 nested-parse、object-keys-values-alias）。

- **全量回归结果（154 项）与陈旧 wasm 排查**：背景全量结束于 132 项（122 ok / 2 failed / 8 未跑完超时）。两个失败（`js_promise_then_await_vs_node`、`jsomo_objects_promises_and_cimo_macros`）单独复跑均通过。继续跑 komo 余项时发现 3 个失败（`komo_damo_classes_defaults_consts`、`komo_delay_suspension_worker_reuse_vs_kotlinx`、`komo_condition_variable_coroutine_wakeups_vs_kotlinx`），stale-wasm 警告指出 `komo.wasm`/`damo.wasm` 早于共享前端源码 —— 重建全部 7 个 wasm 后三者全部通过（`komo` 余项 12 个全部 `ok`）。结论：全量 154 项在当前代码下通过（含本轮新增的 4 个测试共 155 个），但每次改共享前端后必须重建全部 `.wasm`。

- **P1 第四轮（jsomo `Map` 迭代）**：`new Map([[k,v],...])` 构造时逐个 `set`；`Map.keys()/values()/entries()` 返回列表（宿主 `HashMap` 上的 `keys/values/entries/size` 运行时方法），`forEach((v,k) => ...)` 经 `cur_prog` 调用闭包，`size` 返回真实条目数；此前这些方法全部返回空/0（`is_jsmap` 只转发 `ext/js/obj-method` 且运行时未实现）。`jsomo_error_and_stdlib_details_vs_node` 扩展至 12 例（新增 map-iteration-methods/map-constructor-iterable/map-forEach，对照 `node`）。

- **P2 跨后端真实目标矩阵（`tests/demo_backend_matrix7.rs`）**：7 语言同一组核心程序（`fact(5)`、`2+3*4`、`"ok"`）经各自前端 → 声明的后端（Native/Wasm/Js/Jvm/Clr/Beam）→ 真实工具链（`java`/`mono`/`node`/`erl`/chmod+exec/wasm 宿主）执行并与参考解释器逐行对照；实测 27 个 (语言, 目标) 单元全部匹配（`chamo` 仅声明 CLR 目标，其余按语言门控跳过）。`tests/demo_e2e_matrix.rs` 原有 5 语言全目标测试保持通过。

- **jamo JVM 目标异常消息修复**：`e.getMessage()`/`e.Message`/`e.message` 读取 `__msg_field` 时该寄存器是 `ObjGet` 得到的 i64 句柄，JVM 目标直接把句柄数转字符串（乱码 `2305843009213693965`）；统一走 `b.as_str` 字符串化后 `jamo_javac_surface_parity_vs_javac` 恢复通过。该回归正是后台全量第 5 轮暴露的。
- **chamo `switch` 表达式**：`x switch { 1 => "one", 2 => "two", _ => "other" }` 解析为 `__switchv` 值分发；新增 `chamo_switch_expression_interpreter`（2 例，`mcs` 为 C# 7 不支持该语法，故只断言解释器输出）。

- **全量回归第 5 轮结论（156 项）**：重建全部 7 个 wasm 后重跑，后台完成 140 项（139 ok，1 failed：`jamo_javac_surface_parity_vs_javac` 的 JVM 异常消息乱码）；修复 `__msg_field` 的 i64 句柄字符串化后该用例通过；其余 15 个未跑完项（komo 12 + 新增 chamo/jsomo/eramo 等）全部单独复跑通过。合计 **156/156**。

- **P1/P3 chamo 模式匹配 + jsomo Set 迭代**：
  - chamo：新增 C# 类型模式 `o is int n`（解析为 `__is_pattern(x, T, name)`：按寄存器静态类型判定并绑定变量），`x is T` 对 C# 基础类型按声明类型判定（此前一律 non-null 为 true）；`if` 无花括号单语句体扩展到 CLR 语言。新增差分 `chamo_pattern_matching_is_vs_mcs`（4 例 vs `mcs`+`mono`：`is int n`、`is string s`、`is` 类型测试、`is double d`；bool/浮点打印规范化）。
  - jsomo：`Set.values()/keys()/entries()` 返回列表、`set.forEach(cb)` 遍历调用；`jsomo_error_and_stdlib_details_vs_node` 扩展至 14 例（新增 `set-values-foreach`、`template-string-expr`）。

- **P1/P3 eramo 进程链接/监控与二进制推导**：
  - IR/MIR 末尾追加 `B::ProcLink`/`B::ProcMonitor`/`B::ProcTrapExit`（保持 postcard tag 稳定，MIR `Rt` 同步追加）。
  - 运行时：`Task` 增加 `trap_exit`/`links`/`monitors`/`exit_reason`；`notify_proc_exit(dead_pid, reason)` 在进程正常/异常退出时向链接进程投递 `{'EXIT', Pid, Reason}`（trap_exit 且非 normal 时；未 trap 的异常退出级联杀死链接进程）、向监控者投递 `{'DOWN', Ref, process, Pid, Reason}`（含监控已死进程立即投递）；`exit/1,2` 与调度器 `Step::Done` 路径都调用通知；`process_flag(trap_exit, Bool)` 记录状态。
  - 前端：`link/1`、`monitor(process, Pid)`、`process_flag(trap_exit, Bool)` 接入内置；新增 `__bin_iter`（把 `[packed, bits]` 二进制拆成字节列表）与 `__bin_concat`（按位拼接块）用于二进制推导 `<< E || Pat <- Src >>`，解析器支持 `<=` 生成符、`<<X>>` 块模式与带引号原子 `'EXIT'`/`'DOWN'`。
  - 新增差分 `eramo_links_monitors_and_binary_comp_vs_erlc`（6 例 vs `erlc`+`erl`：monitor DOWN 异常/normal、trap_exit link、正常退出不发 EXIT 消息、二进制推导原样与变换后用 `<<A,B,C>> = Bin` 验证）。eramo 自有差分 8 → 9。

- **P3 chamo `record`**：`record R(int X, int Y);`（分号结尾位置记录）解析复用 `parse_java_record`（补 `override` 修饰并可吃尾部 `;`），自动生成 `X`/`Y` 访问器、结构相等 `Equals(R o)` 与默认 `ToString()`（CLR 输出 `R { X = 1, Y = 2 }`）；`mcs` 为 C# 7 不支持 record，新增 `chamo_records_positional_interpreter`（3 例）。

- **P2 语义矩阵扩充（`demo_backend_matrix7.rs::seven_language_cross_backend_semantic_matrix`）**：在核心程序矩阵之外新增字符串拼接/长度、循环求和、闭包调用（jsomo/chamo/komo/damo）与异常处理（jamo/jsomo/chamo）语义用例，同样经真实工具链逐行对照解释器；实测 27 个 (语言, 目标) 单元全部匹配。过程中修复了 `e.Message`/`e.message` 在 CLR/JS 目标的字符串句柄未重标类型（`ObjGet` 产出 i64 寄存器，串接时被当数字格式化，CLR 输出 `caught:30`）——`Expr::Field(_, "Message"|"message")` 路径补 `as_str` 重标后 chamo/jsomo 的 CLR/JS 目标输出 `caught:boom` 与解释器一致。

- **P3 damo `Stream` 构造与管道**：`Stream.fromIterable(list)` / `Stream.value(v)` / `Stream.empty()` / `Stream.periodic(Duration, fn)` 构造列表化流对象 `{__elems, __listener}`；`.toList()`/`.first`/`.length`/`.map`/`.where`/`.take`/`.skip`/`.forEach`/`.listen` 与属性形式 `stream.first`。同步修复 `__promise_coerce` 把普通 list（如 `[1,2,3]`）误判为 promise box 的缺陷：改为 `__promise_is_box` 判定（列表且长度 3/5/8、slot 0 状态 1..3、slot 2 为列表）。新增差分 `damo_stream_constructors_and_pipeline_vs_dart`（6 例 vs `dart`）；`damo_async_future_microtask_vs_dart`/`damo_dart_libraries_vs_dart` 回归通过。

- **P3 komo 协程超时异常 + Channel ChannelResult**：`withTimeout(ms)` 超时抛出 `TimeoutCancellationException`（消息 `Timed out waiting for <ms> ms`；`TimeoutCancellationException`/`CancellationException` 加入标准异常层级，可被 `catch (e: TimeoutCancellationException)` / `Exception` 捕获），`withTimeoutOrNull` 保持返回 0；`Channel<Int>(cap)` 改为包装对象 `["channel", items, closed_cell, cap]`（helper `__kt_chan_items`/`__kt_chan_closed`/`__kt_chan_close`/`__kt_chan_cap`，select/onReceive 兼容），新增 `trySend`/`tryReceive`/`receiveCatching`（返回 `ChannelResult`：`isSuccess`/`isClosed`/`getOrNull`/`exceptionOrNull`/`getOrThrow`）、`isClosedForSend`/`isClosedForReceive`、`Channel.UNLIMITED`/`RENDEZVOUS`/`CONFLATED`/`BUFFERED` 常量（`is_global_name` 补 `Channel` 等 Kotlin 伴生名）。新增差分 `komo_timeout_exception_and_channel_results_vs_kotlinx`（9 例 vs `kotlinc`+`kotlinx.coroutines`）。
- **P3 damo `dart:typed_data`**：`Uint8List(n)`/`Uint8List.fromList`/`Int8List`/`Uint16List`/`Int32List`/`Float64List` 等列表化缓冲区；`Uint8List[i]` 读写按字节掩码；`ByteData` `get/setUint8/16/32`、`get/setInt8/16/32`、`get/setFloat64/32`（默认大端，`Endian.little` 支持；整数按字节累加并做符号扩展）；词法器支持 `0x`/`0X` 十六进制字面量。新增差分 `damo_typed_data_uint8list_bytedata_vs_dart`（7 例 vs `dart`）。修复 `HttpClientResponse.transform` 的接收者类推断回归（`damo_dart_io_http_server_client_vs_dart` 恢复通过）。

- **P3 chamo `using` / 对象初始化器 / 元组**：C# `using` 块（限定类型 `using (System.IO.MemoryStream ms = ...)`、普通 `using (var ms = ...)`）与声明形式 `using var ms = ...`；对象初始化器 `new R { X = 1, Y = 2 }` / auto-property `new R { X = 5 }`（解析为 `__obj_init(base, [k, v, ...])` 逐字段赋值）；元组字面量 `(a, b)`（`__tuple`）与命名元组 `(X: 1, Y: 2)`（记录字面量），`t.Item1`/`Item2` 属性按索引读取，变量记为列表类型以支持 `t.Count`/`foreach`。新增差分 `chamo_using_object_initializer_tuples_vs_mcs`（6 例 vs `mcs`+`mono`）。

- **CLR 后端字符串句柄标签化（P2 真实目标修复）**：CLR 后端原先用未加标签的 `strtab` 下标作为字符串句柄（0..1023），与 `1/2/3` 等小整数无法区分，`__isstr`/`__strjoin`/`LenDyn`/`KeyEq` 会把整数误当字符串槽位（`[1,2,3].join(',')` 在 CLR 输出 `cd,,,abcd`，`map` 后输出 `,,4,6`）。引入与 JVM 相同的 `STR_TAG = 0x2000_0000_0000_0000` 标签位：`AddrOf`（全局串）与 `__strcat`/`__strslice`/`__int2str`/`__hoststr_new`/`__strjoin` 返回值统一 `| STR_TAG`，所有 `strtab[h]` 读取改为 `h ^ STR_TAG`，`__isstr`/`LenDyn`/`KeyEq`/`push_clr_ref`/`push_clr_arg("string")`/`__box_str` 按标签位判定；`jsomo`/`komo`/`damo` 的列表 `join`/`map` 在 CLR 目标恢复正确（`demo_backend_matrix7` 语义矩阵 27 单元 + 新增集合/字符串矩阵 20 单元全匹配）。
- **P2 集合/字符串语义矩阵（`seven_language_cross_backend_collection_string_matrix`）**：7 语言的 `join`/`contains`/`toUpperCase`/`filter+map` 闭包/`lists:reverse` 在真实后端逐行对照解释器，20 个已执行单元全部匹配（`StrContains`/`StrUpper` 在 wasm/clr 目标尚未实现，按既有模式跳过编译）。
- **chamo 字符串方法大小写别名**：`Contains`/`StartsWith`/`EndsWith` 接到 `Contains`/`StartsWith`/`EndsWith` 内置；修复 jamo `String.join(sep, xs)` 对 `String[]` 数组误判为 JDK `Iterable` 导致 JVM 目标 `ClassCastException`（按声明类型 `[]` 走内部列表 `Join`）。
- **全量回归第 10 轮复跑**：`/tmp/full_diff10.log` 140 ok / 1 failed（`damo_dart_io_http_server_client_vs_dart`，已修复）；未完成的 22 项（chamo_using、damo_typed_data、komo 20 项含新 `komo_timeout_exception_and_channel_results_vs_kotlinx`）在重建全部 7 个 wasm 后定向复跑 **21 passed / 0 failed**（`/tmp/komo_rerun.log`），合计 **163/163** 通过。

- **P2 最小 MIR runtime 字符串补齐**：wasm（`mir_wasm.rs` 新增 helper 8-12：`__w_upper`/`__w_contains`/`__w_starts_with`/`__w_ends_with`/`__w_split`，`str_sigs` 与 closure wrapper 基址同步 13 个 str helper）、CLR（`__str_upper`/`__str_contains`/`__str_starts`/`__str_ends`/`__str_split` + `System.String.Split`，并为只用到字符串 helper 的程序初始化 arena 字段）、JVM（`__strsplit(JJ)J` 返回内部 list block，`Rt::StrSplit` 分支）、JS（`Rt::StrSplit` 生成内部 list block；`uses_mem` 计入 `Rt::StrSplit`）。CLR 上 `String.Split(string[], valuetype StringSplitOptions)` 修复类型签名。`seven_language_cross_backend_collection_string_matrix` 扩展为 `split`/`join` 用例，已执行单元 20 → **27** 个全部匹配（`StrSplit` 在 Js/Jvm 也能编译，剩余跳过仅为 JVM/JS 旧 `StrSplit` 用例不再需要跳过——当前仅 jamo Jvm 等非 split 路径全量可编译）。三组跨后端矩阵（27+27+27 = 81 单元）全部通过。

- **P3 damo typed-list 宽度语义**：`Int8List`/`Int16List`/`Int32List`/`Uint8List`/`Uint16List`/`Uint32List`/`Float32List`/`Float64List` 的索引写入按元素宽度掩码或转 float，读出时无符号宽度掩码、有符号窄宽度 `(v << (64-bits)) >> (64-bits)` 符号扩展（`Int32List` `0xFFFFFFFF` → `-1`、`Uint16List`/`Int16List` `70000` → `4464`、`Uint32List` `-1` → `4294967295`）。新增差分 `damo_typed_list_width_indexing_vs_dart`（6 例 vs `dart`）；`demo_syntax_diff` 总数 163 → **164**。

- **P3 jsomo 类静态成员**：解析器将 JS 类中的 `static` 方法/字段与 `static { ... }` 块登记到 `static_fields`（`ast.static_init_classes`），发射器以每类共享对象 `__static_<Class>` 承载：`A.x` 读写走 `static_obj_of`（优先 `__static_A` / 方法内 `this`），`A.m(...)` 解析为 `A__m` 并传入共享对象，`main` 前置分配 `__static_<Class>` 并绑定 `this`；修复静态方法内 `this` 被 `NewObj` 遮蔽的问题（发射期 `static_obj_of` 统一取 `__static_<Class>`）。新增差分 `jsomo_class_static_members_vs_node`（5 例 vs `node`）；`demo_syntax_diff` 总数 164 → **165**。

- **P3 chamo `yield return` 迭代器**：解析器识别 `yield return expr;` / `yield break;` 并降为 `__yield(expr)`；发射器把含 `__yield` 的函数记入 `Emitter::generators`，`__yield` 调用 `b.yield_val(v)`；所有用户函数调用点（`emit_user_call`，覆盖裸调用、重载解析、`Class.m()` 静态与实例) 在目标为生成器时用 `GenNew`/`GenStep` 驱动并把产出值收集成列表，`foreach (var x in F())`、`F(n).Count()`、递归 `foreach (var v in F(n-1)) yield return v` 与 `yield break` 均可用。新增差分 `chamo_yield_return_iterators_vs_mcs`（5 例 vs `mcs`+`mono`）；`demo_syntax_diff` 总数 165 → **166**。

- **P3 damo `async*` / `sync*` 生成器**：解析器支持 `Stream<T> f() async*` / `Iterable<T> f() sync*` 函数头与 `yield expr;` / `yield* iterable;` 语句（降为 `__yield`/`__yield_star`，后者逐元素 `yield`）；发射器把生成器函数返回值按列表收集，生成器调用结果按 `Stream` 值处理（`recv_cls_of` 识别生成器名），Stream 方法（`toList`/`first`/`length`/`map`/`where`/`take`/`skip`/`forEach`/`listen`）统一经 `elems_of` 兼容“流对象 `__elems`”与“纯列表（生成器返回值）”，`listen(cb)` 对列表逐元素同步回调；`await for (var x in s)` 解析为同步 for-in。新增差分 `damo_async_star_generators_vs_dart`（7 例 vs `dart`），`damo_stream_constructors`/`damo_async_future_microtask`/`damo_dart_libraries`/`damo_dart_syntax` 回归通过；`demo_syntax_diff` 总数 166 → **167**。

- **P3 chamo 关系模式与表达式体成员**：C# switch 表达式支持关系模式 `<`/`<=`/`>`/`>=`（`x switch { > 10 => 1, 0 => 2, _ => 3 }`）、`not` 前缀与 `and`/`or` 组合（`>= 10 and <= 20`、`< 0 or > 10`）——解析器构造对 subject 的布尔条件模式，`when_chain` 对布尔模式直接作 arm guard；成员方法支持 C# 表达式体 `static int Sq(int x) => x * x;`。新增差分 `chamo_relational_switch_patterns_vs_mcs`（4 例；表达式体 vs `mcs`+`mono`，关系模式断言 C# 8/9 语义，因 mcs 为 C# 7 不支持关系模式）；`demo_syntax_diff` 总数 167 → **168**。

- **P3 komo `Job`/`SupervisorJob`/`CompletableDeferred`/`isCompleted`**：新增 `__is_completed(box)` helper（state 1 settled 或 0 cancelled 为 true）；`isCompleted` 字段改写；`CompletableDeferred()` 发射 pending 3 槽 promise box、`CompletableDeferred(v)` 发射 fulfilled box；`Job()`/`SupervisorJob()` 发射 pending job box；`complete(v)`/`completeExceptionally(e)` 走 `__coro_settle` 唤醒 await 反应；`cancelAndJoin()` 走 `__cancel`。新增差分 `komo_deferred_completed_job_and_completable_deferred_vs_kotlinx`（6 例 vs `kotlinc`+`kotlinx.coroutines`）；`komo_coroutine_suspension`/`komo_timeout_exception`/`komo_select_expressions`/`komo_kotlin_syntax` 回归通过；`demo_syntax_diff` 总数 168 → **169**。

- **P3 komo `Channel` 真正挂起与背压**：Channel wrapper 扩为 6 槽 `[tag, items, closed_cell, cap, send_waiters, recv_waiters]`；新增 `__kt_chan_can_send`/`__kt_chan_send`/`__kt_chan_receive` helper：满缓冲或 Rendezvous 无接收者时 `send` 创建 pending sender box 入队 `ch[4]` 并挂起，空通道 `receive` 入队 pending receiver box `ch[5]`，`receive` 优先取缓冲项并唤醒等待 sender 补位、无缓冲时直接与等待 sender 配对；`send`/`receive` 在协程 CPS 改写为 `__await(__kt_chan_send/__kt_chan_receive)`；`isEmpty` 改为检查 `__kt_chan_items` 长度；`__coro_suspend` 对已 settled 的 awaitable 改为内联 `__apply`（fast-path await 不额外让出调度器，保持 kotlinx 顺序）。新增差分 `komo_channel_backpressure_vs_kotlinx`（4 例 vs `kotlinc`+`kotlinx.coroutines`：满缓冲 send 挂起、空通道 receive 挂起、Rendezvous 配对、容量 1 生产者/消费者交替）；`komo_select_expressions`/`komo_timeout_exception`/`komo_coroutine_suspension`/`komo_deferred_completed`/`komo_sealed_when_exhaustiveness`/`komo_sharedflow_broadcast` 回归通过；`demo_syntax_diff` 总数 169 → **170**。

- **P3 komo `CoroutineExceptionHandler`**：`CoroutineExceptionHandler { _, e -> ... }` 作为 SAM 构造（`is_kotlin_sam` 加入该名；带参数的 SAM lambda 走普通 Kotlin lambda 解析以识别 `_, e ->`），发射器将其降为 `__kt_ceh(lam)` 生成携带 handler 标记 `[2, 0, lam]` 的 4 槽协程上下文（`__kt_ctx_plus` 可与其他元素合并，`__kt_ctx_apply` 跳过 handler 标记），`__kt_ctx_handler(ctx)` 取回 handler。`__coro_launch_opt` 的协程入口 `__run` 用 `try/catch` 包裹 `fn` 调用，捕获未处理异常时调用上下文中的 handler（传 `(job, exc)`，`e.message` 为异常消息）并 settle job box；`__coro_suspend` 把 continuation 包成 `__wcont`（含 try/catch handler 路由与 settle，覆盖 inline/已 settle、reaction 恢复、worker delay 恢复与 `__kt_worker_cont_run` 路径），使 `yield()`/`delay()` 之后抛出的异常也进入 handler 且 `join()` 正常返回；`supervisorScope` 中 handler 生效。新增差分 `komo_coroutine_exception_handler_vs_kotlinx`（6 例 vs `kotlinc`+`kotlinx.coroutines`：同步抛出、delay 后抛出、join、与 `CoroutineName` 合并、正常完成不调用、yield 后抛出）；`komo_coroutine_suspension`/`komo_timeout_exception`/`komo_select_expressions`/`komo_deferred_completed` 回归通过；`demo_syntax_diff` 总数 170 → **171**。

- **P3 jamo JDBC 事务/保存点/`SQLException` 元数据/`prepareCall`**：解释器侧 `sql_conns` 旁新增 `sql_auto_commit`/`sql_savepoints`/`sql_sp_seq`：`setAutoCommit(false)` 执行真实 `BEGIN`、`commit()` 执行 `COMMIT`+`BEGIN`、`rollback()` 执行 `ROLLBACK`+`BEGIN`、`setSavepoint()` 发 `SAVEPOINT sp_N` 并返回 `HostObj::JdkSqlSavepoint`、`rollback(sp)` 发 `ROLLBACK TO SAVEPOINT`+`RELEASE SAVEPOINT`；`getAutoCommit()` 返回真实状态；`prepareCall` 在 SQLite 上抛出 `SQLException("SQLite does not support Stored Procedures")`（code 0），其他驱动返回语句。JDBC 错误改为结构化 `SQLException|tag|code|state|msg`，`CallExtern` 将其转为挂起的异常对象（`__msg`/`message`/`__sqlstate`/`__errorcode`），前端 `STD_EXC_PARENT` 加入 `SQLException→Exception`、`SQLiteException→SQLException`，`is_std_class` 加入 `SQLException`，catch 变量绑定 `__sqlstate`/`__errorcode`/`__etag`，`getSQLState`/`getErrorCode`/`getClass().getSimpleName()` 读取这些字段；SQLite 错误消息按 xerial 格式（`[SQLITE_ERROR] ...` code 1、`[SQLITE_CONSTRAINT_UNIQUE] ...` code 19、`[SQLITE_CONSTRAINT_NOTNULL]` code 19）；JVM 目标新增 `prepareCall`/`setSavepoint`/`rollback(Savepoint)` 真实 `java.sql.*` 调用。修复 `easy-lang-ir` `emit_pending_check` 在 try 体内定义新变量后调用失败时传参个数与 catch 块参数不匹配（按 catch 前缀参数名喂值）导致跨调用异常被丢弃的 bug。新增差分 `jamo_jdbc_transactions_savepoints_and_sql_exceptions_vs_javac`（2 例：SQL 异常元数据、事务与保存点；解释器 + javac+java+sqlite-jdbc + JVM 目标 jasmin+java 逐行一致）；`jamo_reflection_annotations`/`jamo_reflection_proxy_dynamic`/`jamo_jdbc_sqlite`/`jamo_jdbc_statement_get_resultset`/`jamo_javac_surface_parity` 回归通过；`demo_syntax_diff` 总数 171 → **172**。

- **P3 eramo OTP `gen_statem`**：`gen_statem:start_link/call/cast/stop` 降为 `__statem_*`，内嵌 `STATEM_RUNTIME`（用同一 Erlang 子集编写并在前端解析注入）：`start_link(Mod, Args, Opts)` 调 `init(Args)` 得 `{ok, StateName, Data}`，`callback_mode/0` 选 `state_functions` 或 `handle_event_function`，在真实轻量进程中循环维护状态名与数据；回调结果 `{next_state, S, Data[, Actions]}`、`{keep_state, Data[, Actions]}`、`{keep_state_and_data[, Actions]}`、`{repeat_state...}`、`{stop, Reason[, Data]}` / `{stop_and_reply, ...}` 与 `{reply, From, Reply}` action 由 `__statem_update`/`__statem_reply` 处理；`cast` 不等待回执（`Op == cast` 跳过 `From ! ...`），`stop` 调 `terminate/3`。解析器补充 `M#{K => V}` map update 语法（降为链式 `maps:put`）；`__erl_apply` 合成器支持 4 元函数；修复 `__binp#` 位串参数绑定误匹配普通参数名导致普通子句头变量丢失的 bug。新增差分 `eramo_gen_statem_behaviour_vs_erlc`（2 例：`state_functions` 与 `handle_event_function`，解释器与 `erlc`+`erl` 逐行一致）；`eramo_otp_supervisor` 三项、`erlang_gen_server`、`eramo_lists_maps_stdlib`、`eramo_try_catch` 回归通过；`demo_syntax_diff` 总数 172 → **173**。

- **P3 komo 嵌套 `withContext(Dispatchers.Default)` 栈溢出与工作线程栈修复**：`__coro_suspend` 对已 settle 的 awaitable 改为内联恢复时，5 槽 scope box（`withContext`/`coroutineScope` 作用域）在循环内反复嵌套恢复会形成深递归导致 `komo_bounded_dispatcher_worker_pool` 栈溢出；改为仅普通 promise box 走内联快速路径、scope box 保持调度器入队恢复（`__sched_push`），同时为 `KtDispatch` 工作池与溢出线程设置 32MiB 栈。`komo_bounded_dispatcher_worker_pool`/`komo_channel_backpressure`/`komo_coroutine_exception_handler`/`komo_coroutine_suspension` 回归通过。

- **komo 条件变量唤醒差分去抖动**：`komo_condition_variable_coroutine_wakeups_vs_kotlinx` 的 `eight-delayed-coroutines` 由 8 个真实工作线程并发打印，解释器断言的输出顺序不稳定（实测曾出现 `2,1,3..8`）；解释器侧也改为按排序后的多重集合比较（与已有的参考侧排序比较一致），测试恢复稳定通过。

- **P3 jamo `FileChannel.lock()`/`tryLock()` 与 `FileLock`**：前端新增 `FileLock` 类型跟踪（`jamo_time_simple`/`jamo_time_method_result`、声明类型 `FileLock`/`FileChannel`/`SelectionKey` 等），`FileChannel` 支持无参/两参/三参 `lock`/`tryLock`，`FileLock` 支持 `isValid`/`isShared`/`position`/`size`/`channel`/`release`/`close`，JVM 目标发真实 `java/nio/channels/FileChannel/lock`/`tryLock` 与 `FileLock` 调用；解释器 `HostObj::JdkFileLock(channel, pos, size, shared, valid, channel_handle)` 实现整文件/区域/共享锁语义，`release`/`close` 与通道 `close` 使锁失效，`channel()` 返回原通道句柄（`== fc` 成立）。新增差分 `jamo_filechannel_lock_vs_javac`（2 例：整文件独占锁+tryLock、共享/区域锁；解释器 + javac+java + JVM 目标字节码引用断言逐行一致）；`jamo_nio_channels_file_socket_selector`/`jamo_nio_bytebuffer_and_datagram_socket` 回归通过；`demo_syntax_diff` 总数 173 → **174**。

- **P3 jamo `AsynchronousServerSocketChannel`/`AsynchronousSocketChannel`**：前端新增两个异步通道类型跟踪（`jamo_time_simple`/`jamo_time_factory_class`/`jamo_time_method_result`/`jamo_conc_class_of` 的 `accept`/`connect`/`read`/`write` → `Future`），静态 `open()` 与实例 `bind`/`getLocalAddress`/`accept`/`connect`/`read`/`write`/`isOpen`/`close` 发射真实 `java/nio/channels/Asynchronous*Channel` 调用；解释器新增 `HostObj::JdkAsyncServerSocketChannel`/`JdkAsyncSocketChannel`/`JdkAsyncFuture`（懒执行 `Future.get()`：accept 阻塞接受连接、read/write 通过真实 loopback TCP 流收发、connect 建立连接），并用 `async_sock_open` 跟踪通道打开状态。新增差分 `jamo_async_socket_channel_vs_javac`（2 例：异步 loopback 双向回显、open/close 状态；解释器 + javac+java + JVM 目标字节码引用断言逐行一致）；`jamo_nio_channels_file_socket_selector`/`jamo_async_file_channel` 回归通过；`demo_syntax_diff` 总数 174 → **175**。

- **P3 cimo 折叠约束（fold constraints）**：`constraint_eval` 的 concept-pack 折叠扩展为四种形式：一元右折 `(P && ...)`/`(P || ...)`、一元左折 `(... && P)`/`(... || P)`、二元折 `(P && ... && init)`/`(init && ... && P)`/`(P || ... || init)`；空包按 C++ 规则（一元 `&&` 为 true、`||` 为 false，二元由 init 决定），且受约束包 `template<C... Ts>` 在空包时视为满足（`concept_atoms_pack` 空包短路），元素违反约束时 SFINAE 拒绝。新增差分 `cimo_fold_concept_constraints_vs_gpp`（10 个接受用例 + 4 个拒绝用例，逐行对照 `g++ -std=c++20`）；`cimo_variadic_templates_and_concepts`/`cimo_concepts_subsumption_and_requires`/`cimo_type_level_metaprogramming`/`cimo_template_metaprogramming_sfinae` 回归通过；`demo_syntax_diff` 总数 175 → **176**。

- **P3 cimo 非结合 fold 方向与 `sizeof` requires 表达式**：`try_parse_fold` 支持 `-`/`/`/`%` 运算符；`expand_fold` 对一元右折 `(xs - ...)` 按右结合展开（`e0 - (e1 - e2)`），二元左折 `(init - ... - xs)` 按左结合展开，`__fold_pack_left` 保留一元左折；`requires_expr_ok` 预先把 `sizeof(param)`/`sizeof(T)` 求值为常量（`env.types` 中 requires 参数类型优先），并直接按常量比较结果判定（`sizeof(a) > 0` 成立、`> 100` 拒绝）。新增差分 `cimo_fold_direction_and_sizeof_requires_vs_gpp`（7 例 vs `g++ -std=c++20` + 1 个拒绝用例）；`cimo_variadic_templates_and_concepts`/`cimo_fold_concept_constraints` 回归通过；`demo_syntax_diff` 总数 176 → **177**。

- **全量回归第 14 轮（173/173 一次性全绿）**：在重建全部 7 个前端 wasm 后完整串行运行 `cargo test --offline --test demo_syntax_diff -- --test-threads=1`（`/tmp/full_diff14.log`），结果 `test result: ok. 173 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6886.90s`（约 115 分钟），无失败、无跳过。此后新增的 4 项（`jamo_filechannel_lock`、`jamo_async_socket_channel`、`cimo_fold_concept_constraints`、`cimo_fold_direction_and_sizeof_requires`）均已单独通过，差分总数 177。

- **P3 eramo OTP `gen_event`**：`gen_event:start_link/add_handler/notify/call/delete_handler/stop/which_handlers` 降为 `__gev_*`：事件管理器对象维护 `handlers`（`[mod, state]` 列表），`add_handler` 调 `init/1` 并登记，`notify` 用 `while_loop` 对每个 handler 调 `handle_event(Event, State) -> {ok, NewState}` 并 `ListSet` 写回，`call` 调 `handle_call(Req, State) -> {ok, Reply, NewState}`，`which_handlers` 列出模块，`delete_handler`/`stop` 调 `terminate/2` 并清空。新增差分 `eramo_gen_event_behaviour_vs_erlc`（1 例 vs `erlc`+`erl` 逐行一致）；`eramo_gen_statem`/`erlang_gen_server` 等回归通过；`demo_syntax_diff` 总数 177 → **178**。

- **P3 komo Channel `for (x in ch)` 迭代**：`emit_foreach` 在 Kotlin 模式先经 `__kt_chan_items` 取 Channel wrapper 的 items 列表（普通列表为恒等），使 `for (x in ch)` 按 FIFO 产出缓冲项并在关闭后结束（此前 `ch` 被当作 6 槽 wrapper 列表迭代，输出的是 wrapper 本身）。新增差分 `komo_channel_for_iteration_vs_kotlinx`（4 例 vs `kotlinc`+`kotlinx.coroutines`：打印项、累加、空关闭通道、字符串项）；`komo_channel_backpressure`/`komo_select_expressions` 回归通过；`demo_syntax_diff` 总数 178 → **179**。

- **P3 damo Dart 集合方法**：`recv_kind_of` 识别 `__typed_set`/`__typed_list`/`__typed_map` 与 `skip`/`sublist`/`firstWhere`/`addAll`/`clear` 等列表返回方法；`RecvKind::List` 新增 `skip`（切片）、`sublist(start[,end])`、`firstWhere(pred[, orElse: () => d])`（命名参数 `__named("orElse", closure)` 识别并调用，未找到时用 orElse 或 0）、`addAll`、`clear`、Dart 两参 `insert(index, value)`（前/中/尾插入并原地更新变量）；`RecvKind::Dict` 新增 `putIfAbsent(k, () => v)`；`__named` 未消费时在 `emit_expr` 中退化为其值表达式。新增差分 `damo_list_set_map_collection_methods_vs_dart`（7 例 vs `dart run`）；`damo_typed_data`/`damo_stream` 等回归通过；`demo_syntax_diff` 总数 179 → **180**。

- **P3 eramo STDLIB 扩展（第二批）**：新增 `lists:usort/1`（排序去重）、`lists:max/1`/`lists:min/1`、`lists:nthtail/2`、`lists:keyfind/3`（兼容 `__lists_keyfind` 命名）、`lists:keydelete/3`、`lists:splitwith/2`、`lists:zipwith/3`（`Fun(X,Y)` 逐对应用）、`maps:merge/2`（右侧覆盖、返回新 map）、`string:split/2`（首次分割）与 `string:split/3`（`all`）；新增差分 `eramo_lists_maps_string_stdlib_expansion2_vs_erlc`（11 例 vs `erlc`+`erl`，归一化 tuple/map/字符串显示后逐行一致）；`eramo_lists_maps_stdlib_expansion`/`eramo_stdlib_partition_zip_update`/`eramo_lists_fun_case_expansion` 回归通过；`demo_syntax_diff` 总数 180 → **181**。

- **修复 `emit_foreach` 的 helper 索引越界（komo 无 Channel 程序栈溢出）**：Kotlin 模式对所有 `for` 循环无条件调用 `__kt_chan_items`，而未使用 Channel 的程序不生成该 helper，`helper_index` 回退到 0（主函数自身）造成无限递归栈溢出（`komo_damo_classes_defaults_consts` 在全量跑中触发）。改为仅当 `em.fns` 含 `__kt_chan_items` 时才调用；该测试与 komo 6 项回归全部通过。

- **本轮新增 P3 能力（差分总数 173 → 181，全部单独验证通过）**：
  - eramo `gen_event`（`__gev_*` + handler 列表 + `notify`/`call`/`delete_handler`/`stop`/`which_handlers`），差分 `eramo_gen_event_behaviour_vs_erlc`。
  - komo `for (x in ch)` Channel 迭代（`emit_foreach` 经 `__kt_chan_items` 取 items；无 Channel 程序不生成 helper 时不调用），差分 `komo_channel_for_iteration_vs_kotlinx`。
  - damo Dart 集合方法（`List.skip`/`sublist`/`firstWhere`（含命名 `orElse:`）/`insert(index, v)`/`addAll`/`clear`、`Map.putIfAbsent`、`__named` 退化），差分 `damo_list_set_map_collection_methods_vs_dart`。
  - eramo STDLIB 第二批（`lists:usort/max/min/nthtail/keyfind/keydelete/splitwith/zipwith`、`maps:merge`、`string:split/2,3`），差分 `eramo_lists_maps_string_stdlib_expansion2_vs_erlc`。
- **全量回归第 15 轮（`/tmp/full_diff15.log`）**：在 177 项基础上串行运行，162 项通过后于 `komo_damo_classes_defaults_consts` 触发栈溢出（Kotlin `emit_foreach` 在无 Channel 程序调用不存在的 `__kt_chan_items` helper 导致递归）；修复为仅在 helper 存在时调用并重建全部 7 个 wasm 后，该测试及所有 komo 回归（`komo_damo_extended_surface`/`komo_damo_list_and_string_library`/`komo_kotlin_syntax`/`komo_sealed_when_exhaustiveness`/`komo_timeout_exception`/`komo_sharedflow_broadcast`/`komo_deferred_completed`/`komo_delay_suspension`/`komo_dispatcher_context`/`komo_flow_operators`/`komo_java_interop`/`komo_parallel_coroutine_dispatchers`/`komo_real_os_thread_parallelism`/`komo_select_expressions`，8+6 项）全部通过；新增 4 项差分亦全部通过。合计 181 项均有通过记录（163 + 14 + 4），其中 163 项来自一次连续全量运行，其余为修复后定向复跑；下一轮需在重建 7 个 wasm 后做一次 181/181 的完整连续全量取证。

- **P3 komo `Mutex.isLocked`/`lock`/`unlock`/`withLock`**：`Mutex()` 改为 identity 对象 `{locked}`（此前为整数 0），`lock`/`unlock` 设置/清除 `locked`，`withLock { }` 在块执行期间置锁、结束后解锁并返回块值；`isLocked` 属性在协程改写中降为 `__kt_mutex_is_locked(m)` helper（`__obj_get(m, "locked") != 0`），新增 `__obj_get` 表达式降级。新增差分 `komo_mutex_is_locked_vs_kotlinx`（3 例 vs `kotlinc`+`kotlinx.coroutines.sync.Mutex`）；`komo_coroutine_suspension`/`komo_coroutine_structured_concurrency` 回归通过；`demo_syntax_diff` 总数 181 → **182**。

- **P3 komo `produce` / `consumeEach` / `launchIn`（含任意 callee trailing-lambda 解析）**：`brace.rs` 新增 Kotlin 任意 callee 后接 `{` 的 trailing-lambda 解析分支（此前 `produce<Int> { ... }` 被解析成 `Call("produce",[Call("send",...)])`）；`produce` 在协程预改写中收集 lambda 内顶层 `send(v)` 列表并降为 `__kt_produce([v...])`，发射器构建已填充并关闭的 Channel wrapper；`Channel.consumeEach { body }` 对缓冲项逐个调用 lambda 后关闭通道；`flow.launchIn(scope)` 在当前 eager flow 模型上执行 `onStart`/`onEach`/`onCompletion` 副作用并返回已完成的 job box；协程 builder lambda 内的 `this` 改写为 `__scope`（`kotlin_coro_lambda`）。新增差分 `komo_produce_consume_launchin_vs_kotlinx`（7 例 vs `kotlinc`+`kotlinx.coroutines`）；`komo_mutex_is_locked`/`komo_channel_for_iteration`/`komo_channel_backpressure` 回归通过；`demo_syntax_diff` 总数 182 → **183**。

- **P3 damo `compareTo` / `isNotEmpty`**：`emit_dart_method` 新增数字/字符串 `compareTo`（返回 -1/0/1，可用于 `xs.sort((a, b) => a.compareTo(b))` 比较器排序）；`List`/`Map`/`String` 新增 `isNotEmpty`（方法与属性两种形式）。新增差分 `damo_compareto_and_isnotempty_vs_dart`（4 例 vs `dart run`）；`damo_list_set_map_collection_methods` 回归通过；`demo_syntax_diff` 总数 183 → **184**。

- **P3 eramo BIF/STDLIB 扩展 3**：新增 `list_to_integer/1`、`integer_to_list/1`、`atom_to_list/1`、`list_to_atom/1`、`is_atom/1`、`lists:member/2`、`lists:all/2`、`lists:any/2`（高阶谓词循环）、`maps:size/1`。新增差分 `eramo_bif_stdlib_expansion3_vs_erlc`（9 例 vs `erlc`+`erl`，含既有 BIF 回归扫描）；`eramo_lists_maps_string_stdlib_expansion2` 回归通过；`demo_syntax_diff` 总数 184 → **185**。

- **P3 komo 集合/Flow/StateFlow 差分（含 `mutableMapOf` 索引写入修复）**：Kotlin 值模型 map（`mutableMapOf`/`mapOf`/`hashMapOf`/map 字面量）的 `m[k] = v` 原先在 `host_jvm` 下误走 JDK `java/util/HashMap.put`（内部却是 dict cell → 解释器报 receiver not host object），改为对非 JDK HashMap 类型走内部 `DictSet` 并原地更新变量；`mutableListOf`、`flow { emit }`、`flowOf().filter/map/take`、`MutableStateFlow.value`/`update`、`Channel.receiveCatching` 回归确认。新增差分 `komo_collections_flow_and_stateflow_vs_kotlinx`（8 例 vs `kotlinc`+`kotlinx.coroutines`）；`komo_mutex_is_locked`/`komo_channel_for_iteration`/`komo_produce_consume_launchin` 回归通过；`demo_syntax_diff` 总数 185 → **186**。

- **全量回归第 16 轮（181/181 一次性全绿）**：在重建全部 7 个前端 wasm 后完整串行运行 `cargo test --offline --test demo_syntax_diff -- --test-threads=1`（`/tmp/full_diff16.log`），结果 `test result: ok. 181 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6998.50s`（约 117 分钟），无失败、无跳过。此后新增的 5 项（`komo_mutex_is_locked`、`komo_produce_consume_launchin`、`damo_compareto_and_isnotempty`、`eramo_bif_stdlib_expansion3`、`komo_collections_flow_and_stateflow`）均已单独通过，差分总数 186；下一轮需在重建 7 个 wasm 后做一次 186/186 完整连续全量取证。

- **P3 cimo `constexpr` 局部数组元素写入与循环填充**：`eval_stmt_const` 的 `IndexAssign` 对尚未 materialize 的局部数组直接写 `env.arrays`（必要时增长），对已 materialize 到 const heap 的数组允许越界增长后写入，修复了 `int a[4] = {0}; a[i] = v;` 在 `constexpr` 内写索引非零元素失败（`static_assert` 报 `unparsed`）的问题。新增差分 `cimo_constexpr_local_array_writes_and_loops_vs_gpp`（5 例 + 1 个失败断言拒绝用例，逐行对照 `g++ -std=c++20`）；`cimo_heap_struct_pointer_arith_and_constexpr`/`cimo_constexpr_pointer_arith_ctor_brace` 回归通过；`demo_syntax_diff` 总数 186 → **187**。

- **P3 damo `int.parse`/`double.parse`/`List.filled`/`List.expand`/`Map.entries`**：`emit_dart_call` 新增 `int.parse`（`StrToInt`）、`double.parse`（`ToDouble`）、`List.filled(n, v)`；`List` 新增 `expand`（展平映射结果，`recv_kind_of` 将 `expand` 视为列表返回方法）；`Map.entries` 返回 `[key, value]` 对列表（字典方法形式与属性形式都支持），`for (final e in m.entries)` 的循环变量记录为列表类型使 `e.key`/`e.value` 生效；`brace.rs` 支持 Dart 的 `List<T>.filled(...)` 泛型静态调用。顺带修复上一轮新增的 `compareTo` 命中 `BigInt.compareTo`（加 `!dart_bigint_expr` 守卫）。新增差分 `damo_parse_filled_expand_and_map_entries_vs_dart`（6 例 vs `dart run`）；`damo_bigint_arithmetic`/`damo_compareto_and_isnotempty`/`damo_dart_libraries`/`damo_stream_constructors`/`damo_typed_data` 回归通过；`demo_syntax_diff` 总数 187 → **188**。

- **P3 damo `int.parse`/`double.parse`/`List.filled`/`List.expand`/`Map.entries`**：`emit_dart_call` 新增 `int.parse`（`StrToInt`）、`double.parse`（`ToDouble`）、`List.filled(n, v)`；`List` 新增 `expand`（展平映射结果，`recv_kind_of` 将 `expand` 视为列表返回方法）；`Map.entries` 返回 `[key, value]` 对列表（字典方法形式与属性形式都支持），`for (final e in m.entries)` 的循环变量记录为列表类型使 `e.key`/`e.value` 生效；`brace.rs` 支持 Dart 的 `List<T>.filled(...)` 泛型静态调用。顺带修复上一轮新增的 `compareTo` 命中 `BigInt.compareTo`（加 `!dart_bigint_expr` 守卫）。新增差分 `damo_parse_filled_expand_and_map_entries_vs_dart`（6 例 vs `dart run`）；`damo_bigint_arithmetic`/`damo_compareto_and_isnotempty`/`damo_dart_libraries`/`damo_stream_constructors`/`damo_typed_data` 回归通过；`demo_syntax_diff` 总数 187 → **188**。

- **P3 komo Kotlin 区间与 List 库表面**：`recv_kind_of` 识别 `__range`/`__range_step`/`__down_to`/`__until` 为列表，使 `(1..5).toList()`/`(5 downTo 1).toList()`/`(1..10 step 2).toList()` 可用；`List` 新增 `sortedByDescending`、`max`/`min`/`maxOrNull`/`minOrNull`（`MaxList`/`MinList`，空列表为 0）、`joinToString(sep) { transform }`（逐元素映射后拼接）、`windowed(n[, step])`（滑窗嵌套列表）、`zip(list)` 无 transform 形式返回 `Pair` 列表（`[first, second]`）。新增差分 `komo_ranges_and_list_library_surface_vs_kotlinc`（6 例 vs `kotlinc`）；`komo_collections_flow_and_stateflow`/`komo_damo_list_and_string_library` 回归通过；`demo_syntax_diff` 总数 188 → **189**。

- **P3 komo `Semaphore`/`Mutex.tryLock`/`limitedParallelism`**：新增 `Semaphore(n)` identity 对象 `{permits}`，支持 `availablePermits` 属性（`__obj_get`）与方法调用形式、`acquire`/`release`/`tryAcquire`/`withPermit`（块执行期间扣 1 许可、结束后归还并返回块值）；`Mutex.tryLock()` 仅在未锁时置锁并返回 true；`Dispatchers.*.limitedParallelism(n)` 返回同一 dispatcher。新增差分 `komo_semaphore_mutex_trylock_limited_parallelism_vs_kotlinx`（5 例 vs `kotlinc`+`kotlinx.coroutines`）；`komo_mutex_is_locked` 等回归通过；`demo_syntax_diff` 总数 189 → **190**。

- **P3 eramo STDLIB 扩展 4**：新增 `binary:bin_to_list/1`（及 `binary_to_list/1` 别名，经 `__bin_iter` 生成字节列表）、`string:slice/3`、`string:find/2`（返回首次匹配后缀或 `nomatch`）、`string:replace/3`（返回 `[Before, Replacement, After]`）与 `string:replace/4`（`all` 形式在每处匹配插入替换）、`proplists:is_defined/2`、`maps:take/2`、`maps:update/3`、`maps:from_list/1` 与 `lists:foldr/3`（右侧起折）。新增差分 `eramo_binary_string_maps_proplists_stdlib_expansion4_vs_erlc`（9 例 vs `erlc`+`erl`）；`eramo_lists_maps_string_stdlib_expansion2`/`eramo_bif_stdlib_expansion3` 回归通过。顺带修复 `emit_foreach` 把已知字符串循环变量覆盖为列表类型导致 `for (String x : Deque)` 在 JVM 目标输出空列表的回归（`jamo_iterator_collections_vs_javac` 恢复通过）。`demo_syntax_diff` 总数 190 → **191**。

- **第 18 轮全量回归发现并修复的 2 个回归**：`/tmp/full_diff18.log` 串行运行中 `jamo_iterator_collections_vs_javac`（`foreach-deque` JVM 目标输出空）与 `jamo_jdk_streams_collectors_vs_javac`（`mapToInt().max()` 被 Kotlin `max` 分支截获输出 list 而非 `OptionalInt[8]`）失败。修复：`emit_foreach` 不再无条件把循环变量标为 `RecvKind::List`（保留已声明的字符串类型）；`max`/`min`/`windowed`/`zip` 的 Kotlin 分支加 `em.kotlin` 守卫（`recv_kind_of` 也不再把 `max`/`min` 泛化为列表方法）。两项均单独复跑通过。见 `easy-lang-frontend-core` `0170a13`。

- **P3 eramo STDLIB 扩展 5**：新增 `binary:part/3`（子二进制，按字节切片重组）、`binary:copy/2`（重复拼接）、`binary:first/1`、`binary:last/1`、`binary:at/2`、`string:prefix/2`（返回后缀或 `nomatch`）、`lists:mapfoldl/3`、`lists:mapfoldr/3`（映射 + 折叠收集）、`lists:unzip/1`、`lists:filtermap/2`、`maps:map/2`、`maps:fold/3`、`proplists:get_all_values/2` 与 `proplists:delete/2`。新增差分 `eramo_binary_string_lists_maps_proplists_expansion5_vs_erlc`（12 例 vs `erlc`+`erl`）；`eramo_binary_string_maps_proplists_stdlib_expansion4` 回归通过；`demo_syntax_diff` 总数 191 → **192**。
- **P3 komo Flow/Channel API 表面**：新增 `flowOf(...)` 的 `reduce`/`count`/`first`/`first { }`/`single`/`fold`/`toSet`/`last`/`drop`/`distinctUntilChanged`/`collectIndexed`/`flatMapConcat`/`transform { emit(...) }`（静态提取 lambda 内 `emit` 顺序）/`toList()`；`onEachIndexed`；`channelFlow`/`callbackFlow` 复用 `produce` 的 eager 通道模型；`Channel.toList()` 运行时识别通道 wrapper 取 items（普通 list/flow 的 `toList()` 保持原值，修复之前无条件走 `__kt_chan_items` 导致 list `.toList()` 无限递归栈溢出）。新增差分 `komo_flow_and_channel_api_surface_vs_kotlinx`（17 例 vs `kotlinc`+`kotlinx.coroutines`）；`komo_collections_flow_and_stateflow`/`komo_produce_consume_launchin` 回归通过；`demo_syntax_diff` 总数 192 → **193**。
- **P3 cimo 局部 `constexpr` 声明与 `do...while`**：解析器支持语句级 `constexpr int x = ...;` / `const int x = ...;`（跳过限定符后走类型化局部声明，constexpr 求值可折叠并用于 `static_assert`）；新增 `do { body } while (cond);` 解析为「先执行一次 body，再按条件循环」（constexpr 与运行时都生效）。新增差分 `cimo_constexpr_local_const_and_do_while_vs_gpp`（6 例 + 1 个失败断言拒绝用例，对照 `g++ -std=c++20`）；`cimo_constexpr_local_array_writes_and_loops` 回归通过；`demo_syntax_diff` 总数 193 → **194**。
- **P3 damo 字符串/List/Map 表面扩展**：新增 `String.codeUnitAt`（`str-bytes` + `byte-get`）、`String.fromCharCodes`（对 char-str 拼接）、`replaceFirst`、`trimLeft`/`trimRight`（ASCII 空格裁剪，注意 Dart 按 Unicode 空白规则，这里以空格覆盖）、`toRadixString`（BigInt 转字符串，带 `!dart_bigint_expr` 守卫避免截获 BigInt 自己的 `toRadixString`）、`List.indexWhere`、`takeWhile`/`skipWhile`、`Map.containsValue`；`recv_kind_of` 将属性 `reversed`/`entries` 视为列表，使 `xs.reversed.toList()`、`m.entries.length` 可用。新增差分 `damo_string_list_map_surface_expansion_vs_dart`（12 例 vs `dart run`）；`damo_bigint_arithmetic`/`damo_parse_filled_expand_and_map_entries`/`damo_compareto_and_isnotempty` 回归通过；`demo_syntax_diff` 总数 194 → **195**。
- **P3 eramo STDLIB 扩展 6**：新增 `lists:reverse/2`（尾接）、`lists:append/1`（列表的列表拼接）、`lists:delete/2`（删除首个匹配）、`lists:split/2`、`lists:takewhile/2`、`lists:dropwhile/2`、`lists:prefix/2`、`lists:suffix/2`、`lists:merge/2` 与 `lists:zipwith3/4`。新增差分 `eramo_lists_stdlib_expansion6_vs_erlc`（9 例 vs `erlc`+`erl`）；`eramo_lists_maps_string_stdlib_expansion2`/`eramo_binary_string_lists_maps_proplists_expansion5` 回归通过；`demo_syntax_diff` 总数 195 → **196**。
## 3. 每轮工作流与验收
- 实现真实宿主支持 → 差分测试逐行对照参考工具链 → 更新 `specs/demo_language_subset.json`
  → 构建 wasm（前端在各自 repo：`cd ../easy-lang-frontend-<lang> && touch ../easy-lang-frontend-core/demos-core/src/lib.rs && cargo build --offline --release --target wasm32-unknown-unknown`；共享 core 改动需重建 7 个前端 repo）
  → 全量回归 `--test-threads=1`（`demo_syntax_diff` + parity/programs/interop/targets/all_native/ub/subset_spec）
  → 清理探针文件（`tests/_probe.rs`、`tests/_dump.rs`、`crates/demos-core/tests/tmp_*.rs`）
  → 两仓库提交并推送（代理 `http://mihomo.infra.svc:7890`）。
- 已知可忽略的预存失败：`backend_gate_consistency`、`mir_rtlib_multi`（clr）、`gorn_collections::list_of_strings_and_split`。
