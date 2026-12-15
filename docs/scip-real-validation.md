# 真实 SCIP 索引验证（scip-typescript）

日期：2026-12-11

结论：**真实 indexer 生成的 SCIP 索引**已完成导入、source manifest 匹配、普通 build
的 L2 继承、L1/L2 alias 与 HTTP xref/refs 验证。此前仅由手工 fixture 证明的行为，在
真实索引上成立。C/C++/Java 的真实索引仍未验证（工具不可得）。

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

## 仍未验证

- scip-java / Java/Kotlin 真实索引尚未验证。
- C++ fixture 是单包 4 文档；未覆盖生成源码、external symbols、多 architecture。
- 多编译上下文、真实大型仓库未验证。
- 以上结论不扩展到 AOSP 规模。
