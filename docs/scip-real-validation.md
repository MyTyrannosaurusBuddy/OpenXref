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

## 仍未验证

- scip-java / scip-clang 不可得：C/C++/Java 的真实索引、encoding/重载/宏行为未验证。
- 本轮 fixture 仅 TypeScript 单模块；未覆盖跨包、泛型、重载。
- 多编译上下文、真实大型仓库未验证。
- 以上结论不扩展到 AOSP 规模。
