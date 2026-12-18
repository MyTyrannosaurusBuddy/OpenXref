# 真实 SCIP 索引验证（scip-typescript）

日期：2026-12-11

结论：**真实 indexer 生成的 SCIP 索引**已完成导入、source manifest 匹配、普通 build
的 L2 继承、L1/L2 alias 与 HTTP xref/refs 验证。TypeScript、C/C++、Java 与
Kotlin 均已有真实 producer fixture；Kotlin 使用 scip-java 0.14.2 内置的
scip-kotlin-analysis standalone indexer + aggregate。

## 工具与环境

| 项 | 值 |
|---|---|
| indexer | `@sourcegraph/scip-typescript` 0.6.2（npm, `npx`） |
| Node | v24.14.1 |
| Git | 2.53.0.windows.2 |
| OS | Windows x64 |

scip-java / scip-clang / scip-python 均未安装；pip 源中无 `scip-python` 可用版本，
因此本轮使用 TypeScript indexer。

## Fixture 与源码 commit

Fixture 已提交在 `tools/scip-fixture-ts/`（与临时验证副本内容一致）。

`src/foo.ts`：

```ts
export function add(a: number, b: number): number {
  return a + b;
}

export function use(): number {
  return add(1, 2);
}
```

`src/use.ts`：

```ts
import { add } from "./foo";

export function use2(): number {
  return add(3, 4);
}
```

- Git commit：`1fdb42b11f9b2390c29afd29852a3f400858c0b1`
- `src/foo.ts` BLAKE3：`9ca0f7b67eb9bec8c7ba48368c3350c2809ab05cd29c284f44623d57b7507963`
- 生成 SCIP 时临时移走 `use.ts`，使真实索引只覆盖 `foo.ts`；`use.ts` 随后回到
  snapshot，用于验证“未覆盖文件的 L1 refs 连到 L2 定义”。复现时把 `src/use.ts`
  暂移出 fixture 目录即可。
- 本轮临时副本的 commit `1fdb42b...` 是临时目录自己的 git 历史；仓库中的 fixture
  内容与之相同，但提交 hash 不同。BLAKE3 只取决于 `foo.ts` 字节，因此相同。

## 命令

```powershell
# 1. 真实索引（在 fixture 根目录）
npx --yes @sourcegraph/scip-typescript@0.6.2 index --output index.scip
# 输出：done ...\index.scip（1184 bytes）

# 2. source manifest（BLAKE3 由独立工具计算，revision 为真实 commit）
#    index.scip.source.json:
#    {"format":1,"algorithm":"blake3","revision":"1fdb42b...","build_inputs":"scip-typescript 0.6.2 + tsconfig","documents":{"src/foo.ts":"9ca0..."}}
#    build_inputs 是 exact 的必要证据；没有它，即使 trusted + 文档指纹匹配也只能 heuristic。

# 3. 建 xref 索引
xref index C:\Users\wxj\AppData\Local\Temp\scip-real-ts -o %TEMP%\scip-real-idx2
# files 5 (2 parsed), symbols 3, refs 7

# 4. 导入（strict + trusted）
xref import-scip ...\index.scip -i %TEMP%\scip-real-idx2 `
  --origin "scip-typescript@0.6.2" --trusted-indexer --strict
```

导入输出：

```
generation: gen-...
documents:  1 (covered 1, skipped 0)
source:     1fdb42b11f9b2390c29afd29852a3f400858c0b1 (manifest default, matched 1, mismatched 0, unverified 0)
external:   0
```

## 验证结果

### 普通 build 继承 L2

修改 `tsconfig.json` 触发非 no-op build 后：

```
facts: 2 hits, 0 misses
xref src/use.ts 4 10 →
status: resolved
target: method add at src/foo.ts:1:17 (rank 0, heuristic)
references: 3
  src/foo.ts:6:10 (reference, exact)
  src/use.ts:1:10 (reference, heuristic)
  src/use.ts:4:10 (call, heuristic)
```

### HTTP xref（0-based line/character）

`GET /api/v1/xref?path=src%2Fuse.ts&line=3&character=9`

```json
{
  "status": "resolved",
  "targets": [{
    "symbol_id": 5,
    "scheme": "scip",
    "name": "add",
    "kind": "method",
    "confidence": "heuristic",
    "via": "l1+scip",
    "raw_symbol": "scip-typescript npm scip-real-ts 1.0.0 src/`foo.ts`/add().",
    "location": { "path": "src/foo.ts", "start_line": 0, "start_character": 16 }
  }]
}
```

### HTTP refs（两个身份合并）

`GET /api/v1/refs?symbol_id=5` 与 `symbol_id=1` 返回相同 3 条：

```json
[
  { "path": "src/foo.ts", "start_line": 5, "confidence": "exact",     "status": "resolved" },
  { "path": "src/use.ts", "start_line": 0, "confidence": "heuristic", "status": "resolved" },
  { "path": "src/use.ts", "start_line": 3, "confidence": "heuristic", "status": "resolved" }
]
```

`complete: true`，两条步骤均无重复。

### 跨文档失效（真实索引）

修改 `src/foo.ts` 内容后普通 build：

```
target: function add at src/foo.ts:1:17 (rank 0, heuristic)   # 回到 L1
references: 3（全部为 L1；foo.ts 的 exact SCIP ref 消失）
```

说明：内容 hash 变化使该文档的 SCIP 覆盖失效，未覆盖文件 `use.ts` 的 L1 ref 不再获得
alias，符合普通 build 的 L2 继承契约。

## 真实 scip-clang C/C++ 验证（2026-12-15）

新增固定 fixture `tools/scip-fixture-cpp/`：共享头文件 + 3 个 TU、两个
`demo::add` 重载、`Calculator::add`、函数式宏 `DEMO_SCALE`，以及只在
`-DENABLE_EXTRA` 下可见的声明/定义/引用。fixture 会 staging 到源仓库外，
保证 SCIP `project_root` 等于 fixture 根目录；命令和 golden truth 见
`tools/scip-fixture-cpp/README.md`。

环境：

- WSL Ubuntu，`clang++ 18.1.3`，`scip-clang 0.4.3`（内置 LLVM commit
  `2078da43e25a4623cab2d0d60decddf709aaea28`）。
- OpenXref binary commit `1986176d`，index format 21。
- fixture staging：`/home/wxj/scip-cpp-stage3`。
- 真实 `compile_commands.json` 3 个 TU：`math_ops.cpp`、`extra.cpp` 带
  `-DENABLE_EXTRA`；`main.cpp` 不带；统一 `-std=c++20 -Iinclude`。
- 生成命令：`SCIP_CLANG=/home/wxj/scip-clang SCIP_CLANG_VERSION=0.4.3
  SOURCE_REVISION=fixture-cpp-20261215 bash
  tools/scip-fixture-cpp/stage-and-run.sh /home/wxj/scip-cpp-stage3`。
- producer 输出：`index.scip` 3597 bytes，
  sha256 `c655ff6b3713695a3c928cad5625ed14fd92341740dcba4f44cce425c3357e9c`；
  `index.scip.source.json` 704 bytes，
  sha256 `3a739b5c8f90f49cd51e4180d432d27e37bf46703854fe72ecdbd8f7135ac1a7`。
  4 个文档全部 BLAKE3 匹配；`build_inputs` 记录 scip-clang/clang 版本、
  compile_commands SHA256 和实际 flags。

导入输出：

```text
generation: gen-1797344578963
documents:  4 (covered 4, skipped 0)
source:     fixture-cpp-20261215 (manifest default, matched 4, mismatched 0, unverified 0)
external:   0
```

CLI golden（真实 SCIP，不是 synthetic protobuf）：

| 查询 | 结果 |
|---|---|
| `src/main.cpp:4` `demo::add(1,2)` | `resolved` → `src/math_ops.cpp:5`，refs: `include/math_ops.hpp:7`、`src/main.cpp:4` |
| `src/main.cpp:5` `demo::add(1,2,3)` | `resolved` → `src/math_ops.cpp:7`，refs: `include/math_ops.hpp:8`、`src/main.cpp:5` |
| `src/main.cpp:7` `calculator.add` | `resolved` → `src/math_ops.cpp:9:17` (`Calculator::add`)，refs: header:12、main:7 |
| `src/extra.cpp:3` `extra_bonus` | `resolved` → `src/math_ops.cpp:12`，refs: header:20、extra:3（条件宏上下文） |
| header `DEMO_SCALE` | macro symbol `include/math_ops.hpp:3`，refs in main/extra |

stale input：先构建包含修改后 header 的 L1 snapshot，再用原始 SCIP +
source manifest 做 `--strict` 导入，实际返回非零：

```text
Error: source manifest fingerprint mismatch for include/math_ops.hpp:
the SCIP index was built from different bytes
```

失败前后 `CURRENT` 均为 `gen-1797344746593`，没有发布半成品。未覆盖
scip-java/Java/Kotlin、宏展开后的类型语义、生成源码、external symbols 和
多 architecture；这些仍是后续切片。

## 真实 scip-clang 双编译配置验证（2026-12-18）

新增固定双配置 fixture `tools/scip-fixture-cpp-dual/`：同一份 `include/dual.hpp`、
`src/impl.cpp`、`src/entry.cpp` 在 `-DUSE_ALPHA` 与 `-DUSE_BETA` 两个真实
`compile_commands` 下编译；同一调用位置 `src/entry.cpp:3:22` 的 `choose(1)`
分别解析到 `choose(int)` 与 `choose(long)` 两个不同定义，实际由固定版本
`scip-clang 0.4.3`（LLVM `2078da43…`）+ `clang++ 18.1.3` 生成两份真实 SCIP
产物（未手工构造 SCIP）。命令与完整指纹见
`tools/scip-fixture-cpp-dual/README.md`：

- `index-alpha.scip` 1214 bytes sha256
  `bdd06245c745a5d4b39eb71f5644a91f3fddc08bce5f49a4d3317477e240f2d7`；
  manifest sha256 `bb11d584…`；`index-beta.scip` 1212 bytes sha256
  `ff7e9db7…`；manifest sha256 `94de8a8c…`；compile_commands alpha/beta
  sha256 `667eb5cf…` / `e23fd513…`；三份源文件 BLAKE3 写入两份 manifest，
  `build_inputs` 记录 producer/clang 版本、compile_commands 哈希与 flags。
- `crates/xref-index/tests/scip_dual_config.rs` 将 fixture 源文件 staged 到
  临时目录（仅重写 SCIP metadata `project_root` 以跨平台复放 committed
  artifact，不改 documents/occurrences/symbols），L1 基础索引后以严格
  `--trusted-indexer --strict` 导入 A/B 两个 origin（各 3/3 covered/matched、
  external 0），验证显式 origin 的 point 与 refs：
  - alpha：point `entry.cpp:3:22` → `choose` method exact，raw symbol
    `cxx . . $ choose(7864480464b09eea).`，definition `src/impl.cpp:4:5`；
    refs 为 `include/dual.hpp:4:5` + `src/entry.cpp:3:22`，全部仅带 alpha
    origin。
  - beta：同调用位置 → `choose` method exact，raw symbol
    `cxx . . $ choose(a9e4e82268fd7bfa).`，definition `src/impl.cpp:6:5`；
    refs 为 `include/dual.hpp:6:5` + 同一 `src/entry.cpp:3:22`，全部仅带 beta
    origin。
- 替换 A：把真实 beta artifact 严格重导为 alpha origin 后，A 解析到
  `impl.cpp:6:5`、旧 alpha location/refs 清除，B identity/refs 不变，A+B 保留
  generation SQLite blake3 前后不变且重新打开仍 A→line4/B→line6。
- 限制：固定 producer/compiler、两个 TU；依赖 compile_commands flags 的预处理
  上下文，不覆盖 AOSP/Soong、多模块、generated symbols、ODR/动态分派或关系图；
  fixture 不同 stage 路径的 SCIP 元数据路径字节不同，语义一致但 artifact 哈希
  不要求逐字节重现。

## 真实 scip-clang 生成头文件验证（2026-12-18）

新增固定 fixture `tools/scip-fixture-generated/`：单个 C++20 TU `src/main.cpp`
include 一个由 `gen_header.py` 确定性生成的头文件；两份固定输入
`inputs/v1.json` / `inputs/v2.json` 生成内容不同的 header（v1 187 bytes、
v2 215 bytes，`generated_value` 定义行从 `5:12` 移到 `6:12`，
`GENERATED_VERSION` 宏从 `4:9` 移到 `5:9`）。真实 producer 为
`scip-clang 0.4.3`（LLVM `2078da43…`，binary sha256 `53921e32…`）+
`clang++ 18.1.3`，在 stage `/home/wxj/scip-generated-stage2` 分别运行两次，
提交的是原始 SCIP 产物与 BLAKE3 source manifest（未手工构造 SCIP）；完整
哈希、命令与限制见 `tools/scip-fixture-generated/README.md`：

- `index-v1.scip` 1104 bytes sha256 `1ef559d0…`，manifest 817 bytes sha256
  `b4b522ef…`；`index-v2.scip` 1104 bytes sha256 `4ee1ac4d…`，manifest
  817 bytes sha256 `8e988705…`；`compile_commands.v1/v2.json` sha256
  `ee2acb04…` / `7da05535…`，生成器/输入/header SHA-256 与生成命令、
  producer/clang 版本一起记入 `build_inputs`。
- `python3 tools/scip-fixture-generated/verify-committed.py` 独立两次调用
  generator，要求输出与 committed header 快照逐字节一致、v1/v2 不同且
  固定哈希全部匹配（不依赖 `scip-clang`/`blake3`）。
- `crates/xref-index/tests/scip_generated_header.rs`（2 tests）只将 fixture
  两份源文件 staged 到临时目录并仅重写 SCIP metadata `project_root`；
  v1/v2 source manifest 的文档 BLAKE3 与 staged 字节匹配，严格导入各
  `documents 2 / covered 2 / matched 2 / mismatched 0 / unverified 0`、
  `exact_documents 2`、`external 0`。显式 origin 下：
  - `src/main.cpp:4:10` `generated_value` → SCIP method exact，v1 定义
    `include/generated_config.h:5:12`、v2 `6:12`，refs 均为
    `src/main.cpp:4:10`；
  - `src/main.cpp:4:30` `GENERATED_VERSION` → SCIP macro exact，v1 定义
    `include/generated_config.h:4:9`、v2 `5:9`（raw symbol 内含对应行号），
    refs 均为 `src/main.cpp:4:30`。
- 变更契约：切到 v2 header 并重建 L1 后，旧 v1 artifact 严格导入按既有
  contract 拒绝（`source manifest fingerprint mismatch for
  include/generated_config.h`），`CURRENT`/generation 集合不变且不发布半成品；
  非 strict 导入明确降级为 `matched 1`（未变的 `src/main.cpp`）、
  `mismatched 1`（变更的 generated header）、`covered 1`、
  `exact_documents 1`，被跳过的 header 没有 `document_coverage` 或 SCIP
  location；重新生成的 v2 artifact 严格导入后恢复 2/2 exact 与 v2 golden。
  旧 v1 imported generation 的 SQLite blake3 全程不变，
  `Searcher::open_generation` 仍能读回旧 v1 header 字节以及 `5:12`/`4:9`
  的旧 SCIP 命中/引用。
- 限制：固定单个 TU/header、固定 Linux/WSL2 producer/compiler，未在
  Windows/macOS 实跑 producer（只有 committed artifact 跨平台回放）；
  精确 stage 路径影响路径相关字节与哈希，语义/golden 行不变。不覆盖
  AOSP/Soong、任意代码生成器、多架构/多上下文、external/relationship 或
  动态分派；generated header fixture 不扩展为通用 build 系统适配。

## 真实 scip-java Java 验证（2026-12-16，2026-12-17 扩展关系证据）

固定 fixture `tools/scip-fixture-java/` 现有 8 个 Java 文档，覆盖 package/class、
`MathUtil.add` 两个重载、跨文件调用、`Animal.sound`/`Dog.sound` override 定义、
`Speaker` interface、`Cat implements Speaker`/`Cat.speak` override、同 simple name
但无关的 `other.Animal`/`sound()` 负例，以及泛型类 `Box<T>` 的构造与 `get()`。
命令和 golden truth 见 `tools/scip-fixture-java/README.md`。

环境与 producer（固定版本，实际产物已提交）：

- `scip-java 0.14.2` release（fat jar
  sha256 `4b587aef590add1c36d12c0df916c03475eec126b4023b7aac84bec8b4887891`）
  负责 `aggregate`；`scip-javac 0.14.2`
  （`1c7ad1c8361f6ea9f9758e4b55decd4869b0ac7bb8610127aca045173ff590ef`）
  作为真实 javac plugin；`scip-shared 0.14.2`
  （`8c58e069af784b178347849f9b0e127781d9070210201ac6617947ace4f895be`）。
- Temurin JDK `21.0.13.1` Linux x64，在 fixture 根目录直接 `javac` 全部
  `src/**/*.java`，再执行 `scip-java aggregate`；没有 Maven/Gradle 自动探测。
  staging：`/tmp/scip-java-stage`。
- producer 输出：`index.scip` 7478 bytes
  sha256 `6bb02d0de53acb9dc94011b57564584cca1bac487f2d99630c5ff52b7281668b`；
  `index.scip.source.json` 1074 bytes
  sha256 `5bef1dda6e3ad2c4744d7478400da55c79a4bede23c683fcf1b3647948a83817`
  （revision `fixture-java-20261217`，8 个文档 BLAKE3 全部匹配）。

严格导入与 golden（`verify-committed.sh` 实跑，8/8）：

```text
generation: ...
documents:  8 (covered 8, skipped 0)
source:     fixture-java-20261217 (manifest default, matched 8, mismatched 0, unverified 0)
external:   0
```

| 查询（1-based） | 结果 |
|---|---|
| `src/demo/Main.java:5:28` `MathUtil.add` | resolved → `src/demo/MathUtil.java:4:23` `add(int,int)` |
| `src/demo/Main.java:6:30` `MathUtil.add` | resolved → `src/demo/MathUtil.java:8:23` `add(int,int,int)` |
| `src/demo/Main.java:8:28` `dog.sound` | resolved → `src/demo/Animal.java:4:28` `sound` |
| `src/demo/Main.java:10:28` `box.get` | resolved → `src/demo/Box.java:10:14` `get` |
| `src/demo/Dog.java:5:19` | resolved → `method sound` at `src/demo/Dog.java:5:19` |
| `src/demo/Speaker.java:4:12` | resolved → `method speak` at `src/demo/Speaker.java:4:12` |
| `src/demo/Cat.java:5:19` | resolved → `method speak` at `src/demo/Cat.java:5:19` |
| `src/other/Animal.java:4:19` | resolved → `method sound` at `src/other/Animal.java:4:19` |
| `Main.java:7:16` `dog` | resolved local symbol，refs 在 Main.java:8 与 11 |

HTTP `/api/v1/xref` 对两个重载分别返回 `MathUtil.java:3/7`（0-based）目标；
`/api/v1/xref/spans` 返回 32 个 span；`/api/v1/refs` 对 2 参数重载返回 1 条真实
SCIP reference。stale source：修改 `Main.java` 后重建 L1 snapshot，再用原
`index.scip` `--strict` 导入，失败并保持 `CURRENT` 不变：

```text
Error: source manifest fingerprint mismatch for src/demo/Main.java:
the SCIP index was built from different bytes
```

### 原始 relationship 证据（#41 最小切片）

`crates/xref-scip` 现在解析 `SymbolInformation.relationships` 到
`ScipDocumentFacts.relationships`，只按显式 flags 产生 `typed_relations`；所有
flags 为 false 时 `typed_relations=[]` 且 `has_flag_evidence()==false`，明确作为
producer 缺口，绝不按 symbol name 推断边。未改 store schema、未加图 API。

`crates/xref-scip/tests/scip_fixture_java.rs` 直接读取已提交真实 `index.scip`
核对 6 条关系（完整 package-qualified 端点与 flags）：

| 源端点 | 目标端点 | raw flags | typed evidence |
|---|---|---|---|
| `demo/Cat#` | `demo/Speaker#` | `is_implementation=true` | `implementation` |
| `demo/Cat#speak().` | `demo/Speaker#speak().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |
| `demo/Speaker#speak().` | `demo/Cat#speak().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |
| `demo/Dog#` | `demo/Animal#` | `is_implementation=true` | `implementation` |
| `demo/Dog#sound().` | `demo/Animal#sound().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |
| `demo/Animal#sound().` | `demo/Dog#sound().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |

源位置由原始 definition/reference occurrence 的 byte/line/col 精确断言：
`Speaker#` `Speaker.java:3:18..25` bytes `32..39`、`Speaker#speak()` `4:12..17`
bytes `53..58`；`Cat#` `Cat.java:3:14..17` bytes `28..31`、`Cat#speak()`
`5:19..24` bytes `85..90`；`other/Animal#` `3:14..20` bytes `29..35`、
`other/Animal#sound()` `4:19..24` bytes `56..61`（1-based line/col）。同名不相关类
`other/Animal.java` 的关系列表为空，且无任何关系端点包含 `other/Animal#`，证明
producer 端点和 typed evidence 不靠 simple name 串连。

### 持久化 store 切片（#41 后续）

`symbol_relationships` 表随每个 snapshot 的 SQLite 存在，`apply_scip_document`
存入 producer 原始 `source_raw_symbol`/`target_raw_symbol`、全部四个原始 flags
（包括全 false 的 producer-gap 条目）、`origin`、`source_file_id` 与稳定端点
`source_symbol_id`/`target_symbol_id`。缺少本地定义的端点会物化为
`kind='external'` 占位符（无 `symbol_locations`），cleanup 只在其没有关系、
location 或 ref_target 证据时才回收；读取 API 仅做单表/端点查询
`Store::scip_relationships(origin?)` 与 `Store::scip_relationships_for_symbol`，
不提供图遍历、HTTP/UI/MCP，也不按同名推断边。

`crates/xref-index/tests/scip_relationships.rs` 用已提交真实 Java fixture
（不重做 producer，仅在临时 stage 重写 `project_root` 以跨平台严格导入 8/8）
验证：重新打开快照可读回 6 条完整 package-qualified 原始边与 flags；重复导入
幂等；同 origin 替换（清空关系的严格导入）只撤掉该 origin 旧边，另一 origin
的 6 条相同边仍在，旧快照仍是 12 条不变（A/B 各 6）；strict fingerprint 失败
不改 CURRENT/当前边；合成 fixture 覆盖外部无位置端点、全 false flags 与
cleanup，以及 L1 重建时按 source document/origin 继承 edge、文档变化时旧边
失效。

局部端点（local endpoint）身份统一走
`xref_scip::symbol_key_scoped(raw, document, origin)`（`origin + document + raw`）：
普通 descriptor/occurrence 的 qualified key 与关系端点 fallback key 使用同一
规则；若同一 scope 的 local 已有 occurrence/descriptor，关系端点复用其 symbol
ID；若仅出现在关系上（无 occurrence/descriptor），仍按 origin+document+raw
生成独立 key 并物化为无本地位置占位符。`crates/xref-index/tests/scip_relationships.rs`
新增 `relationship_local_endpoints_are_scoped_by_origin_and_document`（该文件总
4/4）覆盖：有 occurrence 的 local 与 occurrence 同 ID、无 occurrence/descriptor
的 fallback、descriptor-only local 同 ID、同路径不同 origin 不同 ID、同 origin
不同文档不同 ID、全局 source 与 external 端点跨 origin 共用 ID、单 origin
replace 后 B 与 retained 旧快照不变（旧 SQLite 文件字节哈希未变），以及原始
flags/不按同名推断回归。

### 旧关系库升级/继承收口（#41 后续）

L1 增量发布 `inherit_l2` 不再复用旧关系端点的 symbol id，而是对每条继承关系按
其自身 `origin + source document path + raw endpoint` 调用同一
`symbol_key_scoped` 重建 canonical endpoint key：若旧父代已有该 canonical
symbol 则复制其元数据/位置；缺失的 canonical endpoint 按 origin/document 物化
（优先保留旧端点 descriptor 元数据，否则 external placeholder）；关系行总是指向
新快照里 canonical key 的 symbol id。关系端点单独参与 location-inheritance
fixed-point 校验，但不会再把旧 path-only 共享占位符盲目带入新代。旧 generation
文件不回写。

`crates/xref-index/tests/scip_relationships.rs` 新增
`legacy_shared_local_relationship_endpoints_are_rebuilt_on_incremental_publish`
（该文件当时 5/5，现总 6/6）：构造与旧二进制 `bd7edea` 一致的稳定旧库 shape（A/B
两 origin 的关系端点共用 `scip|demo.c|local 0` 同 id、全局 source/external
保持），保存旧代 SQLite blake3；新版加无关文件增量发布后，新代按 A/B 各自
canonical key 分开 local endpoint ID、旧 path-only key 不再存在、全局 source
与 external 端点仍跨 origin 共用、原始 flags 保持；仅替换 origin A 后 B 仍为
正确 canonical endpoint；旧代文件哈希前后不变，重新打开旧代仍保留旧 shape
（不回写）。既有当前导入的 local/全局/外部/flags、单 origin replace、strict
失败、真实 Java fixture 与 L1 文档失效回归全部保留。

### 旧关系库直接 import-scip 发布门槛（#41 后续）

`Store::canonicalize_relationship_endpoints` 在 `import_scip` 的 staged copy 内、
删除当前 origin 旧事实之后调用：对全部剩余 origin 的 `symbol_relationships`
逐行按自身 `origin + source document path + raw endpoint` 重新计算 canonical
key，已有 canonical symbol 复用其 ID，缺失时按该 origin 复制旧端点元数据或
物化 external placeholder；随后 `cleanup_orphan_scip_symbols` 清理旧 path-only
占位符。若关系缺少 source document（无法证明 document scope）则 fail closed
并提示重建索引或逐 origin 重导；staging 失败不替换 CURRENT，旧 generation 文件
不回写，strict fingerprint 失败仍不发布。这样即使绕过 `xref index` 增量 build、
直接从未修复 legacy 库 `import-scip` 单一 origin，其他 origin 也在发布前被修复
为独立 canonical local endpoint。

`crates/xref-index/tests/scip_relationships.rs` 新增
`direct_import_scip_from_legacy_ab_repairs_other_origin_and_strict_failure_is_safe`
（该文件 **6/6 通过**）：从未执行新版 index 的 legacy A+B 共享 key 起点直接
import A（strict + 正确 manifest）后，A/B local endpoint 立即各自 canonical、
旧 key 在新代不存在；全局 source/external 仍共用、原始 flags 保持；strict 错误
manifest 失败时 CURRENT 不变且仍是旧 shape；随后逐 origin 重导 B 仍保持 A/B
canonical；每一步旧 generation SQLite blake3 不变，重新打开旧代仍是旧 shape。

### 格式 22 关系约束、合并保留与端点冲突 fail closed（#41 后续）

`INDEX_FORMAT` 从 21 升到 22。`symbol_relationships` DDL 移入主 `SCHEMA` 并内建：

- `UNIQUE(origin, source_raw_symbol, target_raw_symbol, is_reference,
  is_implementation, is_type_definition, is_definition)`；同一 origin 下两文档
  报告同 raw 端点/四 flags 只存一行，`source_file_id` 采用**最小 source_file_id**
  的确定性 provenance 策略（端点 id 同取该行），不再依赖插入顺序。
- `source_file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE`；
  不再产生 NULL 行，文档删除随边级联删除，re-import/继承后 `source_file_id IS NULL`
  计数为 0。
- `Store::open_rw` 不再为旧父库补表/补约束；loader、`gc-plan` 与 `import-scip`
  对 format 21 明确报 `unsupported/incompatible index format 21 (expected 22);
  rebuild with xref index`。`import-scip` 在复制前检查 manifest format、复制后
  检查 SQLite meta format；`xref index` 对 format 21 父代按全量重建发布 22 代，
  旧代目录字节不变。

关系端点/合并/冲突：

- `merge_symbols_batch` 在删除被合并 symbol 前读取受影响的 `symbol_relationships`
  行并按 merge plan 重映射 `source_symbol_id`/`target_symbol_id`，再按唯一键确定性
  重插；不依赖 `ON DELETE CASCADE`，合并前后关系边数不变、端点 id 正确。
- descriptor、关系端点 `ensure_relationship_endpoint`、`canonical_endpoint_symbol_id`
  与 canonicalization 共用同一元数据冲突规则（placeholder 可被真实 descriptor
  物化；真实元数据/raw symbol 冲突 fail closed），真实 descriptor 物化 placeholder
  时同步更新符号行 `origin` 为真实 descriptor 的 origin。
- `symbol_file_roles()` 增加 `WHERE s.scheme='l1'`；SCIP ForwardDefinition 落入
  SCIP declaration 后不会进入 L1 声明/定义合并规划，L1 定义与 SCIP 符号保持独立，
  关系边保持。
- canonicalization / build inheritance 失败统一 fail closed 并报告受影响边数与
  最多 8 条有界样本（`origin`、`relationship_id`、`reason`）；`import_scip` 的
  `canonicalize_relationship_endpoints` 修复计数不再丢弃，写入 report 字段与
  manifest `import.relationship_endpoints_repaired`；build 继承把旧端点 key
  不在 canonical key 上的边数记入 `import.relationship_endpoints_repaired`。
- `import_scip` 在创建 staging generation 目录后任何失败（strict manifest
  失败、canonicalization 失败、publish 检查失败等）都删除 staging 目录与自建的
  `CURRENT.tmp`；CURRENT 和旧 generation 保持不变。

`crates/xref-index/tests/scip_relationships.rs` 新增回归（该文件 14/14）：
`duplicate_relationship_edges_across_documents_store_one_row_with_min_source_file`
覆盖唯一/最小 source file/NOT NULL/继承/清空；
`merge_symbols_batch_remaps_relationship_endpoints_without_losing_edges` 锁住合并
前后边数与端点 ID；`relationship_endpoint_materialization_updates_origin_and_conflicts_fail_closed`
覆盖 placeholder 物化 origin 与关系端点冲突；`symbol_file_roles_excludes_scip_forward_definitions_and_keeps_edges`
覆盖 ForwardDefinition 不合并与边保持；
`format_22_constraints_and_old_format_is_rejected_by_loader_gc_import_and_rebuilt`
覆盖 DDL 约束、format 21 拒绝与全量重建；
`canonicalization_failure_reports_counts_bounded_samples_and_cleans_import_staging`
覆盖 12 边样本上限 8、partial import 清理与 canonicalization 失败清理；
`build_inheritance_fails_closed_on_missing_relationship_source_document` 与
`canonicalization_metadata_conflict_fails_closed_and_materializes_origin` 覆盖
build/import 缺 source document、元数据冲突摘要；既有 direct-import legacy 测试
同时断言 `relationship_endpoints_repaired` 为 1→0、无静默丢弃。

未覆盖：generated/external symbols 的完整 producer 语义、多 build context；
本切片仍不提供图查询/HTTP/UI，不宣称支持 calls/动态分派、全部
override/interface 方向惯例或全量 producer。跨文档同 raw `local N` 边在唯一键下
折叠为最小 source file 的一行属于已声明存储语义；尚未实现多文件 provenance 表。

## 真实 scip-java Kotlin 验证（2026-12-16）

新增固定 fixture `tools/scip-fixture-kotlin/`：2 个 Kotlin 文档
（`src/demo/MathUtil.kt`、`src/demo/Main.kt`），覆盖 `package demo`、顶层
`add(Int, Int)` / `add(Int, Int, Int)` 两个重载、`Calculator.scale` 类方法
以及 `Main.kt` 中跨文件调用两个重载和 `calculator.scale`。命令与 golden
truth 见 `tools/scip-fixture-kotlin/README.md`。

环境与 producer：

- `scip-java 0.14.2` release fat jar（sha256
  `4b587aef590add1c36d12c0df916c03475eec126b4023b7aac84bec8b4887891`），
  内含 `scip-kotlin-analysis` standalone indexer
  （`org.scip_code.scip_java.kotlin_analysis.MainKt`，
  `scip-kotlin-bindings 0.10.0`）和 `scip-java aggregate`。
- Temurin JDK `21.0.13.1+2` Linux x64。
- 不依赖 Gradle/Maven：直接以 fixture 根为 `sourceroot`、`src` 为源码列表、
  fat jar 作为 classpath 运行 `KotlinAnalysisIndexer`，再在 fixture 根执行
  `scip-java aggregate`（使 SCIP `metadata.project_root` 为 staging 根目录）。
- staging：`/tmp/scip-kotlin-stage`；producer 输出：
  `index.scip` 4347 bytes，sha256
  `f1e40decd618116ccd3c88396e352e877826d40938e790e79743d01a3b1820cb`；
  `index.scip.source.json` 647 bytes，sha256
  `0d947cd4e19e7f994cec8dd222a832394cabdf5def431d16e02fe41f7bff811a`；
  2 个文档 BLAKE3 全部匹配，`build_inputs` 记录 fat jar sha256 与 JDK 版本。

严格导入输出：

```text
documents:  2 (covered 2, skipped 0)
source:     fixture-kotlin-20261216 (manifest default, matched 2, mismatched 0, unverified 0)
external:   0
```

CLI golden（真实 SCIP，1-based）：

| 查询 | 结果 |
|---|---|
| `src/demo/Main.kt:5:12` `add(1, 2)` | resolved → `method add` at `src/demo/MathUtil.kt:3:5` |
| `src/demo/Main.kt:5:24` `add(3, 4, 5)` | resolved → `method add` at `src/demo/MathUtil.kt:5:5` |
| `src/demo/Main.kt:5:50` `calculator.scale` | resolved → `method scale` at `src/demo/MathUtil.kt:8:9` |
| `src/demo/MathUtil.kt:8:9` | resolved → `method scale` definition at `src/demo/MathUtil.kt:8:9` |

stale source 反例：在 stage 的 `src/demo/Main.kt` 追加注释后重建 L1 snapshot，
记录 `CURRENT`，再用原始 `index.scip` 做 `--strict` 导入；实际非零退出并报
`source manifest fingerprint mismatch for src/demo/Main.kt`，前后 `CURRENT`
不变。`tools/scip-fixture-kotlin/verify-committed.sh` 与
`test-verify-cleanup.sh` 已验证 committed artifact、golden、stale 负例及失败
清理（CI package job 同步运行）；不需要 producer jar 即可复核 committed bytes。

未覆盖：Gradle/Maven 自动探测与多模块 classpath（本 fixture 直接 standalone
调用）、generated/external symbols、override/type relationship 边、多 build
context、AOSP 规模。

## 仍未验证

- 多配置/架构、真实大型仓库未验证；Kotlin 仅直接 standalone classpath。
- C++ 基础 fixture 是单包 4 文档；生成头文件仅有单 TU 小 fixture（固定
  producer/compiler、跨平台只回放 committed artifact）；未覆盖 Soong/任意
  代码生成、external symbols、多 architecture 或多编译上下文。
- Java fixture 为 5 文档直接 javac 构建；未覆盖 Maven/Gradle 自动探测、多模块 classpath。
- 多编译上下文、真实大型仓库未验证。
- 以上结论不扩展到 AOSP 规模。
