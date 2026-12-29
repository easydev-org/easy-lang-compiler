# Develop.md — 7 语言对齐项目开发者指南

> 更新日期：2026-12-29。阅读顺序：先读本文件，再读 `docs/seven-language-alignment-plan.md`（每轮进展日志 + §2 剩余缺口 + §2.1 参考特性→实现状态表）。

## 1. 总目标

让 `easy-compiler` 的 7 个 demo 前端语言（`jamo` / `chamo` / `eramo` / `jsomo` / `cimo` / `komo` / `damo`）分别对齐并“成熟”于各自的参考语言/工具链：

| 语言 | 参考语言 | 真实对照工具链 |
|---|---|---|
| jamo | Java | `javac` + `java`（另有 `jasmin` 运行 JVM 后端） |
| chamo | C# | `mcs` + `mono`（CLR 后端用 `ilasm` + `mono`） |
| eramo | Erlang/OTP | `erlc` + `erl` |
| jsomo | JavaScript | `node`（JVM/CLR/Native/Wasm 后端也用真实编译器） |
| cimo | C++20 | `g++` / `clang++` |
| komo | Kotlin + kotlinx.coroutines | `kotlinc` + `java`（kotlinx jar 从 `~/.gradle/caches` 查找） |
| damo | Dart 3.14 | `dart run`（需安装 Dart SDK，见 §3） |

验收方式：每个特性都要有**真实工具链差分测试**（解释器输出与参考编译器/运行时输出逐行比对），并且跨后端矩阵在真实目标（JVM/CLR/JS/Native/Wasm）上逐行对照。

## 2. 仓库清单（全部在 `https://github.com/easydev-org/` 下）

主仓库：
- `easy-lang-compiler`（本地 `/root/easy-compiler`，remote `easy-lang-compiler.git`）：编译器 crates（`crates/easy-lang-ir`、`easy-lang-mir`、`easy-lang-runtime`、`easy-lang-abi`、`easy-lang-jvm-sig`）、`src/`（`easy-lang-frontends` 插件宿主 + `easyc` CLI）、`tests/`、`specs/`、`docs/`。**所有 diff 测试、spec、docs 都在这里。**

共享前端核心（改一处要重建全部 7 个前端 wasm）：
- `easy-lang-frontend-core`（`/root/easy-lang-frontend-core`）：`frontend-core/src/lib.rs`（~33k 行共享 emitter，全部 7 语言扩展都在这）、`brace.rs`（Kotlin/C#/JS/Dart/C 系语法解析）、`erlang.rs`（eramo 解析器）、`ownership.rs` 等。

7 个语言前端插件（各是一层薄封装，解析后调用 `easy_frontend_core::emit_program`）：
- `easy-lang-frontend-jamo`、`-chamo`、`-eramo`、`-jsomo`、`-cimo`、`-komo`、`-damo`（本地 `/root/easy-lang-frontend-<lang>`）。
- 产物 wasm：`/root/easy-lang-frontend-<lang>/target/wasm32-unknown-unknown/release/<lang>.wasm`。
- 注意：前端 crate 名是 `easy-lang-frontend-core`（旧名 `demos-core` 已弃用），Cargo 路径 `../easy-lang-frontend-core/frontend-core`。
- `easy-lang-frontend-demos` 是历史合并仓库，仅作 fallback。

后端 leaf 仓库：
- `easy-lang-backend-core`、`easy-lang-backends`（聚合/选择）、`easy-lang-backend-jvm`（MIR→Jasmin）、`-clr`（MIR→IL）、`-wasm`（MIR→wasm）、`-js`（MIR→JS）、`-cranelift`（MIR→Native ELF）、`-beam`（MIR→Erlang）、`-llvm`（MIR→LLVM IR）。

## 3. 环境与命令

环境变量：
- `PATH=/root/.cargo/bin:$PATH`（cargo/rustc；wasm target 已安装）
- 差分/矩阵需要真实工具链在 PATH：`node`、`java`/`javac`/`jasmin`、`mcs`/`mono`/`ilasm`、`g++`/`clang++`、`erl`/`erlc`、`kotlinc`。
- **Dart SDK 3.14.5** 安装在 `/tmp/dart-sdk`（`/tmp` 可能被清理，若不存在请重装）：
  ```bash
  export https_proxy=http://mihomo.infra.svc:7890 http_proxy=http://mihomo.infra.svc:7890
  mkdir -p /tmp/dart-dl && cd /tmp/dart-dl
  curl -sSL -o dartsdk.zip https://storage.googleapis.com/dart-archive/channels/stable/release/latest/sdk/dartsdk-linux-x64-release.zip
  unzip -q dartsdk.zip -d /tmp/dart-tmp && mv /tmp/dart-tmp/dart-sdk /tmp/dart-sdk
  ```
  跑 damo 差分时 PATH 加 `/tmp/dart-sdk/bin`。
- SQLite JDBC jar 由测试内 `find_sqlite_jdbc_jar()` 在系统/cache 里查找。

代理（访问 GitHub）：
```bash
export https_proxy=http://mihomo.infra.svc:7890 http_proxy=http://mihomo.infra.svc:7890
git -c http.version=HTTP/1.1 push
```
git 全局身份已配置为 `SilverMelon233 <dev@easydev.org>`。主仓库目录需直接在 `/root/easy-compiler` 下执行 git 命令。

常用命令：
```bash
cd /root/easy-compiler
# 单项差分（注意 --test-threads=1；约 10s~4min/项）
PATH=/tmp/dart-sdk/bin:/root/.cargo/bin:$PATH cargo test --offline --test demo_syntax_diff <test_name> -- --test-threads=1 --nocapture

# 跨后端矩阵（6 个测试，每个 27 cells，约 3.5 分钟）
cargo test --offline --test demo_backend_matrix7 -- --test-threads=1

# spec 校验（含 coverage→真实 test 映射，约 67s）
cargo test --offline --test demo_subset_spec -- --test-threads=1

# 重建共享前端库
cd /root/easy-lang-frontend-core && cargo build --offline --release

# 重建全部 7 个 wasm（必须 touch，否则 cargo 可能不重链）
for lang in jamo chamo jsomo eramo cimo komo damo; do
  (cd /root/easy-lang-frontend-$lang && touch src/lib.rs && cargo build --offline --release --target wasm32-unknown-unknown) &
done; wait

# 全量串行取证（约 155~160 分钟；后台跑）
cd /root/easy-compiler
setsid nohup env PATH=/tmp/dart-sdk/bin:/root/.cargo/bin:$PATH cargo test --offline --test demo_syntax_diff -- --test-threads=1 > /tmp/full_diffNN.log 2>&1 < /dev/null &
# 轮询/查看：
grep -c " ok$" /tmp/full_diffNN.log; grep -c FAILED /tmp/full_diffNN.log; tail -1 /tmp/full_diffNN.log
# 杀后台：pgrep -af "deps/demo_syntax_diff-746" | grep -v bash | awk '{print $1}' | xargs -r kill
# （不要 pkill -f，会误杀自己）
```

## 4. 关键约定 / 坑（务必遵守）

1. **枚举变体只能追加在末尾**（postcard 序列化 tag 稳定）：`easy_lang_ir::B`、`Inst`、`Ty`、`CollOp`、`easy_lang_mir::Rt`、`MInst`、`Callee`、`Expr`、`LambdaPat`、`JOp`、`HostObj` 等。最近追加的变体：`B::NumToStringAsPrecision`、`B::NumToStringAsExponential`、`Rt::NumToStringAsPrecision/NumToStringAsExponential/NumTrunc/ListSlice/NumToStringAsFixed`、`B::StrParsePrefixNum/Double`、`B::StrCharCodeAt/FromCharCode`。
2. **HIR/MIR 保持目标无关**：宿主标准库调用用 `Callee::Foreign`（`ext/jvm/...`、`ext/clr/...`、`ext/js/...`）与 `ext/<target>/...` 平台绑定；`ext/` 只放平台绑定，不按目标维护语言前端映射。
3. **宿主标准库调用必须是真实调用**：JVM 目标走真实 JDK（`java/lang/String`、`java/sql` 等），CLR 走真实 .NET（`System.*`），JS 走 `node`，不能表模拟。
4. **改共享前端 → 必须重建全部 7 个 wasm**（`touch src/lib.rs`），否则测试会跑旧 wasm 产生假结果。改了后端也要 `cargo build --offline --release` 对应 backend crate（`easy-compiler` 的测试通过 path 依赖各 backend 仓库）。
5. **测试必须 `--test-threads=1`**（有共享端口/临时目录/环境）。
6. **提交前清理**：`tests/_probe*.rs`、`crates/demos-core/tests/tmp_*`、`frontend-core/tests/tmp_*`、`langs/*/src/lib.rs` 临时 `#[cfg(test)] mod tmp_*`（我常临时加 `tmp_probe` 模块做 wasm 调试，测完要删）、`jdbc:*`、`core.*`、`erl_crash.dump`、3 个前端 repo 的 `src/lib.rs` 多余空行（`git checkout -- src/lib.rs`）。各 repo `git status` 必须干净。
7. **每完成一项**：新增真实工具链差分 → 重建 wasm → 单测 → 更新 `specs/demo_language_subset.json`（加 `differential_tests` 和 `coverage` 对应特性）→ 更新 `docs/seven-language-alignment-plan.md`（在 `## 3. 每轮工作流与验收` 前追加记录）→ 提交推送相关仓库 → 后台启动全量串行取证 → 全绿后把结果写入 docs 并提交推送。
8. **spec 结构**：`specs/demo_language_subset.json` 的 `languages.<lang>` 有 `supported`（特性描述数组）、`coverage`（与 `supported` 等长的 `{feature, tests[]}` 数组）、`differential_tests`（测试引用 `tests/demo_syntax_diff.rs::<fn>` 或 `tests/diff_real_languages.rs::<fn>`）、`out_of_scope`。`tests/demo_subset_spec.rs` 会校验 coverage 引用的都是真实 `#[test]` 函数；改 JSON 后必须 `json.load` 再 `json.dump(..., ensure_ascii=False, indent=2)` 加末尾换行。
9. 测试里比较参考工具链输出时要归一化：布尔（mono 打 `True/False`，Kotlin 小写）、`erl` 打印 `{...}` 转 `[...]`、Kotlin Map `{k: v}`、Dart Iterable `(1, 2)` vs List `[1, 2]` 等。
10. 偶发 `could not compile serde_core`：重试编译即可。

## 5. 当前进度（截至 2026-12-29）

- **差分测试 `tests/demo_syntax_diff.rs`：252 项**（每项有真实工具链对照，Dart 需 `PATH` 含 `/tmp/dart-sdk/bin`）。
- **最近一次完整全量全绿**：`/tmp/full_diff66.log` = **251/251 passed**，`finished in 9502.44s`（历史第 41 轮；更早 244/244 见 `/tmp/full_diff64.log`）。docs `docs/seven-language-alignment-plan.md` 已记录到第 41 轮。
- **当前代码状态（252 项）**：`252` 项中唯一尚未被完整全量复跑覆盖的是本轮新增的 `damo_exception_tostring_vs_dart`（已单测通过）以及最后一处修复（eramo `__str` catch 标记导致 `try ... catch ... after` 全量出现 1 项失败，已在 `frontend-core` `0e2151e` 修复并单测通过）。**下一步第一件事：跑一轮 252 项完整串行全量取证 `/tmp/full_diff68.log` 并把结果写入 docs。**
  - 注意：`/tmp/full_diff67.log` 是中途被杀掉的那次（有 1 个失败项 `eramo_try_after_and_binary_split_options_vs_erlc`，已修复），不要当作证据。
- **跨后端矩阵 `tests/demo_backend_matrix7.rs`：6 个测试 × 27 (language,target) cells = 162 cells 全绿**：
  1. `seven_language_cross_backend_matrix`（核心/循环/条件/字符串/函数）
  2. `seven_language_cross_backend_semantic_matrix`（字符串拼接/长度、集合循环、闭包、异常）
  3. `seven_language_cross_backend_collection_string_matrix`（join/split/contains/大小写/map-filter）
  4. `seven_language_cross_backend_numeric_unicode_string_matrix`（取余/乘法/字符串 slice/长度）
  5. `seven_language_cross_backend_closures_higher_order_matrix`（闭包/高阶/聚合）
  6. `seven_language_cross_backend_exceptions_matrix`（异常 throw/catch/finally，含 eramo 字符串 atom 异常载荷与 damo `Exception.toString()` 跨后端）
  - 目标约束：`jamo` 只声明 JVM、`chamo` 只声明 CLR（前端 `supported_outputs` 限制），其余 5 语言声明 JVM/CLR/Native/Wasm/JS。
- **`tests/demo_subset_spec.rs`：4 个测试全绿**（含 `spec_coverage_maps_every_supported_feature_to_real_tests`）。
- **spec 统计**：`jamo 55 / chamo 25 / eramo 34 / jsomo 20 / cimo 51 / komo 51 / damo 48` 条 differential_tests 归属（共享测试在多个语言下重复计数）；`coverage` 与 `supported` 等长（92/43/55/43/80/80/67）。
- **本轮（12-28~12-29）完成内容概要**：
  - 安装 Dart SDK 3.14.5，damo 全部差分启用真实 `dart run` 对照；
  - 矩阵扩到 6 类（162 cells）；
  - damo：`toStringAsPrecision/toStringAsExponential/toInt/gcd/sign/isNegative`、科学计数法字面量、`codeUnits/runes`、`BytesBuilder`、异常 `toString()` 的 `ClassName: message` 形状（`Exception: boom`、`StateError` → `Bad state: ...` 等）、字符串 throw 载荷保留；
  - 共享前端：`(char)` 强转 → `StrFromCharCode`、`substring/Substring/string:substr` 产出 Str 类型 Slice、浮点变量记录 + `B::NumTrunc`（`(int) d` 截断）、Kotlin `indexOf('c')` 字符查找、`(int)` 截断（cimo/chamo/jamo）、eramo 字符串 throw 捕获变量标记 `__str`（typed target 上打印为文本，且保持 catch-all 语义）；
  - 后端：JVM `StrCharCodeAt/StrFromCharCode/NumTrunc(d2l)/NumToStringAsPrecision/Exponential`；JS `NumTrunc→Math.trunc`、`NumToStringAsFixed`；CLR `__strslice` 按 `(end-start)`、`PrintVal` 字符串句柄分派；Wasm `PrintVal` 字符串指针分派到 `printstr`（并纳入 `need_printstr`）；
  - 新增差分：`jamo_scanner_stringreader_bufferedreader_twr_vs_javac`、`jamo_proxy_and_callable_statement_vs_javac`、`jamo_jdbc_prepared_params_and_bytebuffer_vs_javac`、`damo_number_precision_codeunits_bytesbuilder_vs_dart`、`damo_isolate_message_types_vs_dart`、`damo_exception_tostring_vs_dart`、`komo_timeout_and_exception_handler_boundaries_vs_kotlinc`、`komo_flow_cancellation_and_channel_edges_vs_kotlinc`、`chamo_linq_method_syntax_edges_vs_mcs`、`cimo_constexpr_pointer_evaluation_edges_vs_gpp`；
  - spec 补齐逐特性 `coverage` 映射 + 校验测试；docs 新增 §2.1“参考特性→实现状态表”。

## 6. 本轮最后提交（都已推送，工作区干净）

- `easy-lang-frontend-core`：`0e2151e`（HEAD，erlang `__str` catch-all 修复）
- `easy-compiler`：`4d2fcb7`（HEAD，矩阵/diff/spec 更新；docs 最新全量记录是 `6e01962` 的 251/251，252 全量结果待补）
- `easy-lang-backend-wasm`：`7130340`（PrintVal 字符串分派）
- `easy-lang-backend-clr`：`5b6f903`（PrintVal 字符串分派）
- `easy-lang-backend-jvm`：`a9963a8`；`easy-lang-backend-js`：`779cb41`；`easy-lang-frontend-cimo`：`3a0b040`
- 其余前端 repos：`jamo f21a9af`、`chamo eae0c3c`、`eramo 8964145`、`jsomo beac962`、`komo 0347332`、`damo 4502c0a`（均只含 Cargo 路径/文档，wasm 产物不入库）
- 7 个 wasm 均已用最新前端核心重建（`damo/chamo/cimo/jamo/jsomo/komo` 12-28 23:44，`eramo` 12-29 00:37 含 `__str` 修复）。

## 7. 开发第一步（建议顺序）

1. `cd /root/easy-compiler && git pull`（以及其它仓库 pull），确认 `/tmp/dart-sdk/bin/dart --version` 可用（不存在按 §3 重装）。
2. 跑 252 项全量串行取证 → 全绿后写入 `docs/seven-language-alignment-plan.md`（模板：在看 `## 3. 每轮工作流与验收` 前加一条“全量回归 252/252 一次性全绿（第 42 轮）……`/tmp/full_diff68.log` ……”）并提交推送。
3. 继续关闭 §2 剩余缺口（见 `docs/seven-language-alignment-plan.md` §2）：
   - 扩矩阵语义类别（还可加：浮点运算、异步/并发、switch/模式匹配、JDBC/IO 等）；
   - 从 `out_of_scope` 提升更多参考特性到 supported 并补真实工具链差分：Dart isolate 错误/序列化边界、更多 dart:io/typed_data、kotlinx Flow 取消/背压更多算子、jamo JDBC/反射边界、cimo constexpr/模板组合、chamo LINQ/async 边界、eramo OTP/stdlib 边界、jsomo 现代 API；
   - 持续保持：每项重建 7 wasm → 单测 → 全量取证 → 更新 spec coverage 与 docs。

## 8. 已知限制 / 未关闭项

- 目标语言支持仍是“演示子集 + 充分真实工具链对照”，不等于参考语言 100% 实现：Dart VM isolate 消息序列化内部格式/GC 时机、任意 C++ 模板元编程组合、JVM 结构化并发、未列出的 kotlinx.coroutines API、Roslyn-only C# 特性等记录在 `specs/demo_language_subset.json` 的 `out_of_scope` 中。
- `damo` 的 `StateError` 等 `throw StateError(...)` 目前仅部分支持（`StateError` 作为 bare call 能识别到 `toString` 前缀，但解析器对 `throw StateError(...)` 的某些组合还会报 lower 错误，需视需要补）。
- Wasm 目标仍不支持浮点（`floats` feature），矩阵用例在 Wasm 上用整数/字符串语义表达。
- 全量 252 项串行约 155-160 分钟，期间不要修改共享前端或 wasm。
