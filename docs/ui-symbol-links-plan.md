# OpenXref 可点击符号与定义/引用导航（历史设计计划）

> **历史文档**：当前公开 API 契约、字段和截断语义以
> [`docs/api-v1.md`](api-v1.md) 为准。本文保留设计过程和已实现决策，不再作为
> 客户端验收依据。
>
> 状态（2026-12-11）：P0 已实现并部署到共享基准主机。P1 的 UTF-16/CRLF/emoji/
> 多行 span、origin 可见性、epoch 竞态和空白零请求已覆盖。

## 1. 问题

当前 OpenXref 打开文件后，编辑器里的标识符只是 CodeMirror 的语法高亮 span，
不是可点击的符号链接。

实测证据：

- `bsd/dev/arm/systemcalls.c` 的 `#editor a` 数量为 0；
- 编辑器只有全局 `click` 处理器：任意字符点击都会调用
  `/api/v1/xref?path=...&line=...&character=...`，只更新右侧栏；
- 点击 `panic` 后侧栏显示 `AMBIGUOUS` 和 3 个候选，不跳转定义；
- 点击空白、注释、字符串也会触发 xref。

对照：

- OpenGrok 的 `kern_shutdown.c` 有 881 个 `a.intelliWindow-symbol`；
  文件内定义用 `href="#symbol"`，外部符号用 `/source/s?defs=...`/
  `?refs=...`；
- cs.android.com 的符号是 `a.xrefs-decoration`，带 Kythe symbol id；点击后
  URL 更新并打开定义/引用详情面板。

## 1.1 关键判断：可点击只是入口，xref 分析才是核心

cs.android.com 真正强的不是“符号是 `<a>`”，而是背后的 Kythe 语义图：
每个符号有稳定身份，边覆盖 defines/refs/calls/extends/implements/overrides/
imports/documents 等。实测点击 `Activity.onCreate` 后，详情面板显示：

- Call Hierarchy (~3,097 results)
- Other References (~2,448 results)
- Documentation References (~76 results)

OpenGrok 主要是 ctags/Lucene 级链接：能看到定义和引用，但没有同等语义图
和调用层级。OpenXref 目前更弱：

- xnu 索引只有 L1：1,442,725 resolved、239,184 ambiguous、177,559
  unresolved；点击 `panic` 只有 3 个候选，而 OpenGrok 的 defs 页有 12 个定义；
- 已有 `/api/v1/xref` 点查询和 `/api/v1/refs` 引用分页，但没有 callers/
  callees、继承/实现/override、imports 等查询面；
- 当前 UI 只有“候选 + References”，没有 xref 工作区。

因此本方案只解决**入口**，不能把“可点击”当成“xref 分析完成”。路线分开：

- P0（本方案）：spans 渲染、可点击、唯一目标跳定义、歧义候选、引用展示；
- P1：xref 工作区，Definitions/References/Call Hierarchy/Imports 分栏和过滤；
  L2 数据标 exact，L1 只能标 heuristic/approximate；
- P2：xnu 的语义索引覆盖（SCIP/clang 可行性另评）和跨仓/分片；
- 任何阶段都不宣称达到 cs.android.com 水平，按测量和抽样验收。

## 2. 目标

1. 打开文件后，真实符号可见地可点击（下划线/手型/hover 提示）。
2. 点击符号后：
   - 唯一目标：跳到定义位置，并展示该符号的引用；
   - 多个目标：展示候选；用户选定后跳到该候选定义并展示引用；
   - 无目标：明确显示 unresolved/unsupported，不制造死链接。
3. 不修改源码；不破坏现有 `/api/v1/xref`、snapshot、origin、UTF-16 契约。
4. 大文件有界：只取当前加载窗口，数量有上限，失败不阻塞阅读。
5. xnu 只有 L1，语义精度限制必须如实显示，不能假装是精确语义。

## 3. 非目标

- 本次不引入 SCIP/L2，不承诺 AOSP 规模。
- 本次不做完整的浏览器前进/后退、永久符号 URL（可作为第二阶段）。
- 不重写 CodeMirror，不引入新的编辑器框架。

## 4. 方案

### 4.1 数据来源

符号/引用位置已经在索引库中：

- `symbol_locations(symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence)`
- `refs(...,name,kind,resolution_status,candidate_count)`
- `ref_targets(ref_id,symbol_id,rank)`

前端不自行分词，不使用语法高亮猜测符号；服务端按已索引的 spans 返回。

### 4.2 新接口

`GET /api/v1/xref/spans`

参数：

- `path`：文件路径
- `start_line`、`end_line`：0-based，半开区间；上限沿用文件窗口上限
- `snapshot_id`：可选，校验快照
- `origin`：可选，语义与 `/api/v1/xref` 一致

响应草案：

```json
{
  "snapshot_id": "gen-...",
  "path": "bsd/kern/kern_shutdown.c",
  "start_line": 0,
  "end_line": 1000,
  "complete": true,
  "truncated": false,
  "spans": [
    {
      "start_line": 85,
      "start_character": 32,
      "end_line": 85,
      "end_character": 37,
      "name": "panic",
      "kind": "function",
      "role": "declaration",
      "status": "resolved",
      "symbol_id": 123,
      "candidate_count": null
    }
  ]
}
```

说明：

- `span` 只负责“可点击区域 + 轻量状态”；点击后仍调用现有
  `/api/v1/xref` 获取完整 targets/refs，避免两套解析逻辑分叉。
- `symbol_id` 只在唯一身份时给出；多个重叠符号为 `null`，`status=ambiguous`。
- `candidate_count` 来自引用行；定义/声明可为 `null`。
- `complete=false` 或 `truncated=true` 时前端只渲染返回部分，未装饰区域仍可
  通过全局点击回退。

### 4.3 查询与合并

1. 校验快照和文件；读取文件内容，复用现有 byte→UTF-16 转换。
2. 查询与 `[start_line,end_line]` 相交的 `symbol_locations` 和 `refs`。
3. origin 过滤与 `xref_at` 保持一致：
   - 显式 origin 且文档被该 origin 覆盖：只看该 origin；
   - 否则 L1 回退；
   - 默认视图保持现有“covered 文档排除 L1、未覆盖文档用 L1”的规则。
4. 按 `(file,start_byte,end_byte)` 去重；同一 span 多身份标记 ambiguous。
5. 按 `start_byte,end_byte` 排序；限制 `MAX_SPANS`（建议 20k），
   超出设置 `truncated=true`。
6. 跳过零长度、越界或非标识符 span；多行 span 先保留，前端可只渲染首行。

### 4.4 前端

1. `openFile` 成功后并行请求 `/api/v1/file` 与 `/api/v1/xref/spans`；
   用请求序号/当前 path 防止竞态。
2. 新增 CodeMirror `StateField<DecorationSet>` + `StateEffect`：
   - 把绝对行号转换为当前窗口相对位置；
   - `Decoration.mark({class:"xref-symbol", attributes:{title:"..."}})`；
   - `.xref-symbol { cursor:pointer; text-decoration: underline dotted; }`
   - ambiguous/unresolved 可用不同样式，但不能看起来像普通文本。
3. 点击处理：
   - 只有点击落在 decoration 内才触发；不再对空白/字符串发请求；
   - 调 `/api/v1/xref`；
   - `resolved` 且有 location：`openFile(target.path, target.start_line)`
     后 `loadRefs(target.symbol_id)`；
   - `ambiguous`：显示候选；点候选后跳定义并加载引用；
   - `unresolved/unsupported`：侧栏显示原因。
4. 修复现有 `openFile` 的 `clearXref()` 与 `showXref()` 竞态：先清空，再按
   目标请求，避免面板被最后无条件清空。
5. 可选第二阶段：URL 写入 `path/line/character`，支持刷新/前进后退。

### 4.5 实测密度（当前 xnu 索引）

用只读 SQLite 查询统计每个文件已有的位置行：

| 文件 | symbol_locations | refs | 合计 |
|---|---:|---:|---:|
| `bsd/dev/arm/systemcalls.c` | 162 | 591 | 753 |
| `bsd/kern/kern_shutdown.c` | 136 | 720 | 856 |
| `osfmk/kern/debug.c` | 473 | 1,853 | 2,326 |
| `bsd/kern/bsd_init.c` | 209 | 1,160 | 1,369 |

`kern_shutdown.c` 的 856 与 OpenGrok 的 881 个符号链接量级接近，说明当前
索引并不是“没有数据”，而是前端没有渲染。一个 1,000 行窗口通常远小于整文件
总量；5k 上限大概率足够，20k 可作为硬上限兜底。

### 4.6 性能与失败

- spans 只查当前文件窗口，不查全库；
- 单个窗口最多 20k spans；超过截断；
- 请求失败只影响装饰，不阻塞文件打开；点击回退仍可用；
- 不新增每次 mousemove 的 xref 请求；
- 如现有 `(file_id)` 索引在超大文件上不够，再评估新增
  `(file_id,line)` 索引；不在本 MVP 先改索引格式。

## 5. 验收

- 打开 `bsd/dev/arm/systemcalls.c`：
  - 至少有一个 `.xref-symbol`；
  - 点击 `panic` 出现候选，不向空白处发请求；
  - 选择候选后打开对应定义文件/行，引用列表可见。
- 打开 `bsd/kern/kern_shutdown.c`：
  - 符号有下划线/手型；
  - 点击文件内定义和外部符号都能得到合理结果。
- `/api/v1/xref` 原有行为不变；`cargo test` 全绿。
- `npm run build:openxref`、TypeScript 通过。
- 真实 Chrome 通过上述交互；记录 spans 请求耗时和数量。

## 6. 已决定事项（历史）

> 本节是计划阶段的未决问题，现已按实际实现决定；当前契约见
> [`docs/api-v1.md`](api-v1.md)，不要再用本节作为验收标准。

1. 接口命名与响应：`/api/v1/xref/spans` 是否合适？span 是否应直接带 target
   location，还是点击再查 `/api/v1/xref`？
2. 定义/引用重叠时如何选 span：优先 definition、最长、最短，还是按 origin？
3. ambiguous 的交互：点击符号先列候选，还是默认跳 rank-0 并显示“其他候选”？
4. 是否必须首版就做 URL 深链/前进后退？
5. 是否要对未解析标识符也加下划线？会不会制造“可点但无结果”的挫败？
6. 大文件上限 20k 是否合理？是否需要在首版加 `(file_id,line)` 索引？
7. 现有 `clearXref()` 竞态和点击空白触发请求是否一并修复？
8. 测试范围：Rust API 单测 + Playwright E2E 是否足够？是否需要为
   UTF-16/CRLF/多行 span 加专门回归？
