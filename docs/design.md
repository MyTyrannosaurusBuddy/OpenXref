# 设计文档：OpenXref — 开源代码交叉引用与检索系统

> 定位：单机可跑、可扩展到 AOSP 规模的代码搜索与交叉引用工具。
> 对标 cs.android.com / OpenGrok，补齐“语义交叉引用 + 现代 UI + 开源”的缺口。
>
> 状态（2026-12）：经多轮评审冻结。本文档区分 **【已验证】**（有代码与测试）
> 与 **【目标】**（设计已接受、尚未实现或尚未验证）。

## 1. 目标与非目标

### 目标

1. **检索**：子串、正则、隐式 AND 与路径否定、字段过滤（`file:` `lang:` `path:`），大库低延迟。（M1 不提供 OR/NOT 语法）
2. **交叉引用**：符号定义/候选/引用可跨文件跨仓库跳转，候选集显式可见。
3. **代码浏览**：文件树、语法高亮、xref 面板。
4. **增量索引**： correctness-first，见 §11。
5. **多仓库**：原生支持 AOSP repo 风格的多 git 仓库超级项目。
6. **可扩展语义**：分层索引，语法级打底，编译级精确索引可导入（SCIP）。

### 非目标（第一版）

- 不做在线代码编辑、不做代码评审（Gerrit 的职责）。
- 不做跨版本 diff/blame 的完整实现（先留接口）。
- 不在本机环境里跑完整 AOSP 构建（没有 AOSP 源码树；验证用开源仓库实测并报告，不外推 AOSP）。
- 不做 IDE 协议（LSP）服务端。
- 不做权限、多租户、分布式 fan-out（M6 之后）。

## 2. 总体架构

```
                 ┌──────────────────────────────────────────────┐
  源码树 / repo   │                索引管道 (Rust)                │
  manifest  ────▶ │ discover → detect lang → parse (tree-sitter) │
                 │      → name resolution → persist             │
                 └───────┬──────────────────────┬───────────────┘
                         │                      │
              ┌──────────▼──────────┐  ┌────────▼─────────┐
              │ SQLite 元数据/符号图 │  │ trigram 倒排文件  │
              │ files/symbols/refs  │  │ (mmap, 不可变)    │
              │ ref_targets         │  └────────┬─────────┘
              └──────────┬──────────┘           │
                         │   ┌──────────────────▼──────────┐
                         │   │ content.bin (原始字节 pack)  │
                         │   └──────────────────┬──────────┘
                         └──────────┬───────────┘
                                    │
                         ┌──────────▼──────────┐
                         │  HTTP API v1 (axum) │
                         └──────────┬──────────┘
                                    │
                         ┌──────────▼──────────┐
                         │  Web UI (TS + CM6)   │
                         └─────────────────────┘
```

**分层语义模型**（核心设计）：

| 层 | 来源 | 覆盖 | 精度 | 成本 |
|---|---|---|---|---|
| L0 文本 | 所有通过过滤的文本文件 | 被索引文件 | 子串/正则 | 低 |
| L1 语法 | tree-sitter | 常见语言 | 启发式名称解析，四态显式 | 中 |
| L2 语义 | SCIP 导入（Kythe 为未来方向） | 按项目导入 | import-exact 需显式 trusted、source manifest 文档指纹匹配和 `build_inputs` 标签；对外当前语义一律 heuristic + `confidence_scope=import`（inherited L2 保守降级 heuristic） | 高 |

UI 显示每个引用的当前状态与置信度（heuristic；import-exact 仅作导入审计），并允许查看候选定义。
**L1 的“必须准确”只适用于 §7.4 写死的最小 fixture 前提，不是对整个语言特性的保证。**

## 3. 技术栈

| 层 | 选型 | 理由 |
|---|---|---|
| 索引器/服务 | Rust（axum, rusqlite, tree-sitter, rayon, clap） | 性能、单二进制部署、本机工具链已验证 |
| 元数据/图存储 | SQLite（WAL） | 嵌入式、事务、零运维；接口抽象后可换 |
| 文本索引 | 自研 trigram 倒排（mmap，不可变快照） | 参考 Zoekt 设计；不受 Go 工具链约束；见 §5.4 |
| 内容存储 | 不可变 `content.bin` pack | 保证 snapshot 与工作树解耦（§4） |
| 解析 | tree-sitter（C/C++/Java/Python/JS/TS/Rust） | 容错、多语言、批量索引足够快 |
| 精确索引 | SCIP 导入（M5），Kythe 仅保留未来方向 | 生态活跃、协议简单 |
| 前端 | TypeScript + Vite + CodeMirror 6 | 轻量、可控、无重框架 |
| 测试 | Rust 内建 test + 集成 fixtures | TDD |

## 4. 快照与一致性模型（冻结）

一个 **generation**（快照）目录包含：

```
generations/<gen-id>/
  manifest.json     # format, generation, created_ms, root, snapshot_id,
                    # files/symbols/refs 计数, segments[], content 元信息
  index.sqlite      # 元数据与符号图
  seg-0000.xtg      # trigram 倒排 segment
  content.bin       # 原始文件字节 pack; 逻辑 pack id "content.bin" 由
                    # manifest 映射到实际 generation/pack
```

- **发布**：在临时目录完成全部写入 → SQLite checkpoint/close → manifest 校验 →
  原子替换 `CURRENT` 指针（写 `CURRENT.tmp` 后 rename）。M1 不实现旧代回收。
- **请求一致性**：每个请求开始时固定 `snapshot_id`；所有 DB id 仅在该 snapshot 内有效。
  同一 snapshot 内 offset 分页稳定；换 snapshot 后 offset 不保证。
- **内容一致性**：候选正则验证与 file API **只读 content.bin**，不读可变工作树。
  索引发布后源码树被修改不影响已发布 snapshot。
- **单 shard（M1）**：posting 中的 u32 是 generation 内 doc_id；SQLite `files.doc_id`
  保存该映射（单 shard 内唯一、不复用），`files.content_pack` 标识内容所属 pack。
  分片与 fan-out 属 M6，不提前实现。
- **M1 内容策略**：全量复制进 content.bin；不做压缩/CAS/跨代去重。M4 允许 unchanged
  文件引用旧 pack 中的区间。

## 5. 数据模型（冻结）

### 5.1 坐标约定

- **存储真值**：UTF-8 字节偏移，**0-based、半开区间** `[start_byte, end_byte)`。
- **HTTP API**：LSP 风格 `line/character`，均 **0-based**；`character` 是
  **UTF-16 code unit**；range 半开。仅 UI 展示时 line +1。
- tree-sitter（字节偏移）、SCIP（UTF-8/UTF-16 视 indexer）、CodeMirror 6（UTF-16）
  各自在边界转换。必须有 ASCII、CJK、emoji、tab、CRLF、多行 range 的转换测试。

### 5.2 SQLite schema（目标 v2）

```sql
CREATE TABLE files (
  id             INTEGER PRIMARY KEY,
  doc_id         INTEGER NOT NULL UNIQUE, -- trigram posting 中的 u32 doc id
  path           TEXT NOT NULL,          -- 原始大小写, '/' 分隔
  path_key       TEXT NOT NULL UNIQUE,   -- 查找键: 按实际文件系统配置折叠或不折叠
  repo           TEXT,
  lang           TEXT NOT NULL,
  size           INTEGER NOT NULL,
  mtime          INTEGER NOT NULL,
  hash           TEXT NOT NULL,
  is_ascii       INTEGER NOT NULL,      -- 文件内容字节是否纯 ASCII
  content_pack   TEXT NOT NULL,          -- M1 固定 'content.bin'; M4 可引用旧 pack
  content_offset INTEGER NOT NULL,      -- pack 内偏移
  content_length INTEGER NOT NULL,
  indexed_at     INTEGER NOT NULL
);

-- 逻辑符号身份: 不含位置. key 只承诺 snapshot 内唯一.
CREATE TABLE symbols (
  id        INTEGER PRIMARY KEY,
  scheme    TEXT NOT NULL,             -- l1 | scip
  key       TEXT NOT NULL,             -- L1 启发式; L2 为 SCIP symbol 或 document 限定 local key
  lang      TEXT NOT NULL,
  name      TEXT NOT NULL,
  kind      TEXT NOT NULL,
  container TEXT,
  signature TEXT,
  params    TEXT,                     -- 归一化参数列表(+cv/ref 限定)
  scope     TEXT,                     -- 无歧义编码的完整作用域路径
  raw_symbol TEXT,                    -- 原始 SCIP symbol(内部 key 之外)
  confidence TEXT NOT NULL DEFAULT 'heuristic',  -- exact | heuristic
  is_local   INTEGER NOT NULL DEFAULT 0,             -- 最近作用域是否函数
  internal_linkage INTEGER NOT NULL DEFAULT 0,       -- C/C++ static 或匿名 namespace
  origin    TEXT NOT NULL,             -- tree-sitter | scip-java | ...
  UNIQUE(scheme, key)
);
CREATE INDEX idx_symbols_name ON symbols(name);

-- 一个符号可以有多个声明/定义位置, 也可以没有本地位置(外部符号)
CREATE TABLE symbol_locations (
  id         INTEGER PRIMARY KEY,
  symbol_id  INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  start_byte INTEGER NOT NULL,
  end_byte   INTEGER NOT NULL,
  role       TEXT NOT NULL             -- definition | declaration
);
CREATE INDEX idx_symloc_symbol ON symbol_locations(symbol_id);
CREATE INDEX idx_symloc_file ON symbol_locations(file_id);

-- 引用出现位置: 不存唯一 symbol_id
CREATE TABLE refs (
  id                  INTEGER PRIMARY KEY,
  file_id             INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  start_byte          INTEGER NOT NULL,
  end_byte            INTEGER NOT NULL,
  name                TEXT NOT NULL,
  kind                TEXT NOT NULL,
  enclosing_key       TEXT,           -- 无歧义编码的作用域路径, 如 "5:Widget3:draw"
  enclosing_symbol_id INTEGER REFERENCES symbols(id) ON DELETE SET NULL,  -- 仅在能确定时回填
  resolution_status   TEXT NOT NULL DEFAULT 'unresolved',
    -- resolved | ambiguous | unresolved | unsupported
  candidate_count     INTEGER,        -- 可得时的候选总数(可大于存储上限)
  candidates_truncated INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_refs_file ON refs(file_id);
CREATE INDEX idx_refs_enclosing ON refs(enclosing_symbol_id);

-- 引用候选目标: 0 个未解析, 1 个确定, N 个歧义候选
CREATE TABLE ref_targets (
  ref_id     INTEGER NOT NULL REFERENCES refs(id) ON DELETE CASCADE,
  symbol_id  INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  rank       INTEGER NOT NULL,
  origin     TEXT NOT NULL,
  confidence TEXT NOT NULL,           -- heuristic | exact
  PRIMARY KEY (ref_id, symbol_id)
);
CREATE INDEX idx_reftargets_symbol ON ref_targets(symbol_id);

CREATE TABLE document_coverage (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  origin  TEXT NOT NULL,
  state   TEXT NOT NULL,              -- covered | skipped | failed
  PRIMARY KEY (file_id, origin)
);

CREATE TABLE includes (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  target  TEXT NOT NULL,
  quoted  INTEGER NOT NULL,
  kind    TEXT NOT NULL,
  line    INTEGER NOT NULL,
  col     INTEGER NOT NULL
);
```

- **不建 `edges` 表**。calls/extends/implements 等语义边由
  `refs(kind) + enclosing_symbol_id + ref_targets` 查询派生；确有性能需求再物化。
- `enclosing_symbol_id` **不得**按“名字+最近行”回填。提取器在 tree-sitter 作用域栈上
  记录 `enclosing_key`（完整 scope path）；resolver 仅按同一语言的作用域规则回填，
  无法确定则 NULL，必要时状态为 `unsupported`。
- `line/col` 不在存储中重复保存；展示坐标由字节区间按需换算（可加缓存列，但不是真值）。

### 5.3 符号 key

- **位置默认独立**：L1 key 总含规范化文件路径：`<lang>|<file>|<scope path>|<kind>|<name>#<params>`。
- 声明/定义按证据合并（`merge` 阶段）：只有 role 为 `declaration` 的符号，且存在**恰好一个**
  definition，并同时满足以下条件时才合并：
  - 同一 `lang`、`kind`、`params`（双方都存在且相等）；
  - `scope` 完全相等（namespace/class 不同不合并）；C++ 类外定义的 `S::f` / `n::S::f`
    限定前缀由 parser 并入定义 scope，从而与类内声明对齐；无法证明的一律不合并；
  - `internal_linkage` 相同（C/C++ `static` 或匿名 namespace）；internal 符号只允许
    **同一文件内**合并，include 连通不作为证据；internal 与 external 不合并。
  两个独立 definition 永不合并。C/C++ 合法的 `extern "C"` 跨语言声明/定义暂不合并
  （无证据，宁可漏）。
- 参数列表 + 尾部 cv/ref 限定参与 key：`f()` 与 `f() const` 不同，重载不合并。
- L2：保留 SCIP 原 symbol 字符串。SCIP `local ...` 只在 Document 内唯一，导入时用
  **映射后的规范化 workspace path** 构造内部 key（不是 SCIP 原始 relative_path），同时
  保留原 symbol；不同 `project_root` 下同名 relative_path 因此不会碰撞。SCIP 本身不保证
  exact（import 审计），`exact` 需 trusted-indexer + source manifest 文档指纹匹配 + `build_inputs`
  标签；`build_inputs` 不是当前构建输入的自动验证，HTTP/CLI 对外输出 heuristic +
  `confidence_scope=import`。仅文档 hash 不足以证明宏/生成文件/编译参数未变化。
  inherited L2 未重新验证构建输入，一律降级 heuristic。

### 5.4 trigram 索引格式

自研二进制（mmap），M1 为单 segment、不可变：

```
header: magic "XTG1", version, ngram_count, doc_count
ngram table: sorted [gram: u32, count: u32, offset: u64]
postings: 按 gram 分组、升序的 doc_id: u32 数组
```

- 查询：从模式中提取必要 trigram → posting AND/OR → 候选文件 → 用 content.bin 验证。
- 不可变性：segment 一旦发布不修改；增量（M4）通过新 segment + manifest 切换实现，
  旧 segment 在旧代回收前保持只读。M1 不支持在线合并。
- posting 目前定长 u32（无压缩）；压缩/去重属规模优化，待基准证明需要。

## 6. 索引管道

1. **发现**：`ignore` crate 遍历，尊重 `.gitignore`，排除 `.git`/`.repo`/`out`/
   `node_modules`/`target` 等；符号链接策略显式化（默认不跟随，防环）。
2. **语言检测**：扩展名 + 文件名（`Android.bp` 等）。
3. **过滤**：二进制嗅探（前 8 KiB 含 NUL）、大小上限、**M1 仅索引合法 UTF-8**
   （非 UTF-8 计数并跳过）。
4. **解析**（rayon 并行）：tree-sitter → 定义（函数/类/方法/字段/宏/命名空间/别名）、
   引用（标识符 token，按父节点分类 call/extends/implements）、include/import、
   作用域栈（仅对定义与 `enclosing_key` 计算）。
5. **名称解析**（全局两遍，见 §7）。
6. **持久化**：单写线程事务写 SQLite；内容写 content.bin；trigram 收集后写 segment；
   最后写 manifest 并原子切换 `CURRENT`。

## 7. 名称解析与精度边界

### 7.1 证据顺序（短路）

1. 同文件且同一 enclosing 作用域（`enclosing_key` 与 symbol container 按语言规则匹配）。
2. include/import 可达集合（C/C++ 头文件、Java package/import、Python module）。
3. 同目录/同包。
4. 全局同名唯一。
5. 无局部证据：保留全局候选集，状态 `ambiguous`（不猜一个定义）。

### 7.2 四态语义（冻结）

| 状态 | 含义 |
|---|---|
| `resolved` | 恰好一个目标 |
| `ambiguous` | 至少两个候选 |
| `unresolved` | 构造受支持且尝试过解析，但没有候选 |
| `unsupported` | 语言/构造未实现，或输入信息不足，不能尝试 |

动态属性访问等未实现解析的构造标 `unsupported`，不得与“找了但没有”混用。

### 7.3 置信度

`confidence` 是证据枚举：`heuristic`（L1）/ `exact`（L2）。`exact` 必须同时满足显式
trusted-indexer 配置、source manifest 中该文档的指纹匹配和 `build_inputs` 标签；无法
证明源码一致时一律 `heuristic`，`--trusted-indexer` 单独不产生 `exact`。

`build_inputs` 目前只是导入时的审计标签，不是与当前宏/生成输入/编译参数的自动比对。
因此 `exact` 只表示“可信索引器 + 导入时文档指纹匹配 + 声明了 build_inputs”的历史证据，
**不等于当前快照的已验证精确**。HTTP 与 CLI 对外统一输出 `heuristic` +
`confidence_scope=import` 来表达这一点；ambiguous span 不再继承任何候选的 `exact`。
`rank` 只用于确定性展示，不把最优候选当事实。

### 7.4 M2 最小 fixture 矩阵

每种语言至少 1 个“必须 resolved”和 2 个“必须 ambiguous/unresolved/unsupported”：

| 语言 | 必须 resolved（最小前提） | 必须 ambiguous / unresolved / unsupported |
|---|---|---|
| C | 同文件 static 函数定义 → 同文件调用；`#include "相对路径头"` 且头内唯一同名声明 | 头文件声明 + 多源文件定义 → ambiguous；include 不在索引 → unresolved；条件编译可见性未知 → ambiguous/unsupported |
| C++ | 同上 + 类内方法与定义的 enclosing 匹配 | 重载、模板、宏展开 → ambiguous/unsupported |
| Java | 同类、同 kind、唯一且**无重载/shadowing** 的字段/方法；同 package 且 import 精确到类 | 方法重载缺类型证据 → ambiguous；星号 import 同名多候选 → ambiguous |
| Python | 同模块、唯一且**已排除 shadowing/rebinding** 的函数/类引用；`from x import y` 且 x.py 已索引且 y 唯一 | 已确定遮蔽：按 §7.4 末段 resolved/unsupported；未实现的遮蔽解析 → unsupported；仅真正无法判定的动态 rebinding → ambiguous；动态属性 `x.foo` → unsupported |

遮蔽语义已确定时：若已实现则 `resolved` 到局部符号，未实现则 `unsupported`，
不故意返回 ambiguous。

其它必须覆盖的测试：一个符号多个声明位置、嵌套 enclosing、新增定义使旧“唯一”解析失效、
同尺寸同 mtime 文件改写。

### 7.5 当前能力矩阵（实现事实，不是语言级保证）

| 能力 | 状态 |
|---|---|
| C/C++ 参数与 cv/ref 重载身份 | 已实现（key 层） |
| 重载引用的多候选 | 已实现（`ambiguous` + 候选列表） |
| 声明/定义按 include 证据合并 | 已实现（同 lang/scope/linkage + params 必须完全相同；internal 仅同文件） |
| static / 匿名 namespace 文件级隔离 | 已实现 |
| enclosing 作用域回填 | 已实现（完整 scope path 精确匹配，歧义为 NULL） |
| 动态属性访问 | 已实现为 `unsupported`（不猜） |
| `.h` 的 C/C++ 判定 | 启发式内容嗅探（class/namespace/template 等标记）；注释、字符串或 C 标识符可能误判，不宣称通用 C/C++ 识别 |
| Python shadowing/rebinding | 部分：局部/参数作用域唯一时有效；闭包、global/nonlocal、动态 rebinding 未覆盖 |
| C++ 类型名→构造函数 | 已在 captured fixture（同文件、include 两条路径）修复；sampling-report 保留原始观察 |
| 跨函数/跨文件同名局部 | 已用 `is_local` + named-scope 相等约束修复；普通 block 作用域、Python 闭包/global/nonlocal 仍未建模（open） |
| 宏包裹定义的 enclosing | captured ATTR/匿名-name fixtures 已修复；匿名 identity 只隔离作用域、不恢复真实函数名；宏不展开、条件编译不建模；原 Redis 样本未重新运行 |
| SCIP 导入 | M5 已实现（streaming、staging、文档级覆盖、external placeholder、source manifest 指纹校验、trusted+指纹才 exact）；Relationship 导入与真实 SCIP 工具验证仍 open |
| Kythe | 未来方向 |

## 8. 查询语言

```
foo bar              隐式 AND 子串
"foo bar"            短语
/foo.*bar/           正则（Rust regex 方言；不支持的构造返回 400）
file:\.h$            路径过滤：未锚定 Rust regex（普通串即子串）
-path:test/          排除路径
lang:c++             语言过滤
sym:main             符号名过滤（符号端点）
case:yes             大小写敏感
```

- 布尔能力如实为：隐式 AND + `-path:` 否定；M1 不提供 OR/NOT 语法。
- 不支持的 regex 构造（look-around、backreference 等）直接返回 400，**不降级为字面量**。
- gram 定义为连续 3 个 UTF-8 字节的定长编码；模式长度 <3 字节时回退全扫描。
- 默认大小写不敏感；无法安全构造必要 gram（如非 ASCII 折叠）时扩大候选或全扫描，
  最终验证始终执行原正则并遵循其 case 语义。
- 无可用 trigram、宽泛正则：允许全扫描或返回 `broad_query` 标记，
  **不得错误返回空集**。

## 9. HTTP API v1（冻结契约）

所有端点默认绑定 `127.0.0.1`。非法路径、绝对路径、`..` 一律拒绝（400）；不存在为 404。
首次请求可缺省 `snapshot_id`（表示请求开始时解析 CURRENT）；后续分页与 DB id 请求必须携带。
snapshot_id 不匹配返回 409。

```
GET /api/v1/search?q=&snapshot_id=&limit=&offset=
  → { snapshot_id, hits: [{ path, start_byte, end_byte,
        start_line, start_character, end_line, end_character, text, kind }],
      next_offset, complete, truncated, candidate_files, scanned_files,
      full_scan, degraded }
  排序: (path, start_byte, start_line). limit 按 match 计数并有服务端上限.
  total 省略或为 null. offset 仅在同一 snapshot 内稳定.
  超时或全扫描预算耗尽: complete=false / truncated=true, 不得伪装成完整空结果.

GET /api/v1/file?path=&snapshot_id=&start_line=&end_line=
  → { snapshot_id, path, lang, encoding, start_line, lines: [...] }
  有界行范围(服务端上限), 不默认返回任意超大文件.

GET /api/v1/tree?path=&snapshot_id=&depth=1
  → { snapshot_id, entries: [{ path, dir, lang }] }    每层懒加载, depth 有上限.

GET /api/v1/xref?path=&line=&character=&snapshot_id=
  → { snapshot_id, status, targets: [{ symbol_id, rank, confidence,
        name, kind, path, line, character }],
      candidate_count, candidates_truncated, refs_endpoint }
  status 取四态; 不再只有单个 definition.

GET /api/v1/xref/spans?path=&start_line=&end_line=&snapshot_id=&origin=
  → { snapshot_id, path, start_line, end_line, complete, truncated,
      spans: [{ start_line, start_character, end_line, end_character,
                name, kind, role, status, symbol_id,
                candidate_count, origins, scheme, confidence }] }
  只返回当前文件窗口内的可点击符号/引用位置；definition 优先于同字节范围的
  reference；同身份多 origin 合并；最多 20,000 spans，超出 truncated=true。
  这是浏览器的装饰/命中区域接口，不替代点查询：点击后仍以 /api/v1/xref 的
  targets/refs 为准。

GET /api/v1/symbols?name=&snapshot_id=&limit=&offset=
  → { snapshot_id, symbols: [...], next_offset }

GET /api/v1/refs?symbol_id=&snapshot_id=&limit=&offset=
  → { snapshot_id, references: [{ path, line, character, kind,
        resolution_status, confidence }], next_offset, complete }

GET /api/v1/stats?snapshot_id=
  → { snapshot_id, generation, files, symbols, refs, indexed_files }
```

schema v2 改造归属：content/doc_id/pack → M1（已完成）；symbol/ref/enclosing → M2
（已完成）；API v1 → M3（已完成）。
当前已知限制见 §7.5 能力矩阵与 §14 风险。

## 10. 前端（Web UI）

- 布局：顶部搜索框；左侧文件树；中间代码视图；右侧引用/结果面板。
- CodeMirror 6：语法高亮、行号；`/api/v1/xref/spans` 返回的窗口内符号用
  `Decoration.mark` 渲染为下划线/手型；resolved/ambiguous 可点击，
  unresolved/unsupported 只做非链接标注。
- 点击符号：唯一目标跳定义并加载 references；ambiguous 先显示候选，选定后
  跳定义并加载 references；空白/非符号不发起 xref 请求。
- 搜索结果：文件分组、上下文行、匹配高亮、键盘导航。
- 交叉引用：定义/候选/引用列表可跳转；spans、xref、refs 请求用 epoch/path
  校验，慢响应不能覆盖新文件或新点击。
- 无框架、无 CDN 依赖（vanilla TS），Vite 构建后由 axum 静态托管。

## 11. 规模、增量与多版本

- **M4 correctness-first 增量（冻结）**：只对 dirty files 重新发现、读取、解析与事实提取；
  **unchanged files 复用文件级事实**；全局 resolution 默认重跑。按名称失效/依赖闭包只有在对拍
  测试证明等价后才作为优化。
- 修改、删除、重命名必须使旧 posting、locations、refs/targets 同步失效；
  generation 内 SQLite 与 trigram 一致后才发布。
- **旧 posting 失效（M4 已实现）**：delta segment 带单调 `seq`，doc 级
  replacement/deletion 状态；查询取该 doc 最新有效 segment 的 posting，再经
  `content.bin` 精确验证。segment 数超过阈值时 compaction 为全量 base 并清空状态。
  增量与全量重建的规范化 SQLite、搜索与 xref 结果由 `incremental_matches_full_rebuild`
  对拍验证；性能见 `tools/bench-incremental.ps1`。
- 变更检测默认严格模式用内容 hash；`size+mtime` 快速模式（`--fast`）是**未来选项，尚未实现**，
  并有“同尺寸同 mtime 改写”的测试证明严格模式能发现。
- 撤回“1000 文件 <2s”的指标：在明确是否包含发现、全局重解析和发布之前不再承诺。
- **跨代 content pack 复用**：unchanged 文件引用父代不可变 pack；manifest 的
  `content.packs` 聚合所有仍被引用的 pack。旧代在 M4 不回收（GC 属 M6）。
- **真正 no-op 快速路径**：capture 完成后，若输入与父代逐文件一致（path/hash/lang/repo、
  无增删改/rename）、父代 content pack 存在且所有 range 合法、且 manifest 记录的
  `extractor_version`/`facts_schema_version` 与当前一致，则直接返回父代 generation：
  不 parse/store/resolve，不写 segment/manifest，不动 CURRENT。staging generation 目录
  由 `create_dir` 保证本次新建，no-op 时安全删除；manifest 不重写。报告显式
  `noop=true`，统计不伪造。旧代缺版本字段时先正常重建一次，之后可 no-op。
- **服务语义**：发布后**重启可见**（`CURRENT` 指针），不做热切换；后续若需要热切换另行设计。
- **格式**：`INDEX_FORMAT=22`（M4 历史版本为 7；格式 21 及更早不兼容旧索引在打开/GC/import 时明确拒绝并提示重建；22 起 `symbol_relationships` 的 UNIQUE/NOT NULL 约束内建在 DDL）。路径 identity 保留原始大小写。SQLite 使用 8 KiB 页（`page_size=8192`）。
- **性能记录**：`tools/bench-incremental.ps1` 分项记录 discover/capture/parse/store/
  resolve/trigram/publish 以及各代索引体积，只记录不下结论。

- **SCIP 导入（M5）**：streaming 解析；`project_root` 必须位于源码 root 内；staging
  generation + 事务，失败不发布；document 级覆盖（只替换该文件 refs，保留 L1
  locations）；外部符号以无 location 的 placeholder 表示。一次导入内重复 document
  报错；多 origin 时最新导入生效，coverage 按 origin 保留历史，`active_origin` 指向最新。
- **受限的 L1/L2 融合**：只有 L1 与 SCIP 符号的 location **精确重叠**
  （`file_id + start_byte + end_byte`）且双向唯一、kind 组兼容时，才视为同一逻辑身份。
  descriptor/name 不参与身份判定；无法证明时两层继续独立展示。不建 alias 表，查询时
  动态判断，L2 消失后映射自然消失，普通 build 继承后仍有效。
  - 未覆盖文件的 L1 ref 可展示为 L2 身份（`via="l1+scip"`），但 `status` 保持 L1 四态，
    `confidence` **保持 heuristic**：L2 只证明定义身份，不证明 L1 的名称解析关系。
  - refs 列表查询合并请求身份与其 alias：每个 ref 只出现一次，沿用 `(path,line,col,id)`
    排序与 limit/offset 分页；每行 confidence 取该 ref 自身 target 的值。
  - 歧义候选全部保留，`candidate_count`/`truncated` 不变；一对多、多对一、kind 不兼容
    均不融合。冲突用进程级原子计数聚合，不逐请求打日志。
- **多编译上下文（多 origin）**：`--origin` 唯一标识一个编译上下文；同一 origin 重复导入
  只替换该 origin 的 facts，不同 origin 并存，不再“最新覆盖”。
  - `refs` 与 `symbol_locations` 带 `origin`；`symbol_locations` 另带 per-origin
    `confidence`，因此显式查询某 origin 时不会借用另一个 origin 的 `exact`。
    `symbols` 仍是共享逻辑身份；元数据（raw_symbol/name/kind/container）跨 origin
    冲突时拒绝导入，不静默 last-wins。
  - 默认查询合并所有有效 origin：occurrence 按 `(file,start,end,name)` 合并，target 取
    并集（同一 target 的 `origins` 聚合，confidence 取支持它的最高值）。直接定义路径同样
    返回合并集合：同身份同位置去重，不同身份并存，默认多于一个 target 即 `ambiguous`；
    显式 `origin` 才单视图。status 规则：跨 origin 的 rank-0 target 唯一 → resolved；
    不同 → ambiguous；无 target 时按 unsupported/unresolved 证据。`candidate_count` 按
    唯一身份计数。
  - 显式 `origin` 是否回退 L1 只看 `document_coverage(file, origin)`：该 origin 覆盖
    文档就只用它的 locations/refs，绝不因同 span 有 L1 定义而混回 L1；未覆盖时才回退 L1。
    `/api/v1/symbols` 不支持 origin 过滤（身份跨 origin 共享），传参会返回 400 而不是
    被静默忽略。
  - 普通 build 按 `(path, origin, hash)` 独立继承/失效，依赖检查也只用同 origin 的
    locations；一个 origin 失效不会误撤另一个。
  - generation manifest 的 `import` 记录 `origins` 与逐 origin 的 `contexts`
    （sources/revision）；无法证明来源时保持 unknown，不伪造。
  - `INDEX_FORMAT=22`（path identity 保留原始大小写；格式 21 引入 origin/confidence 列，格式 22 内建 `symbol_relationships` 约束），旧索引拒绝重建。
- **SCIP 源码一致性契约**：SCIP 标准没有统一 revision，`--trusted-indexer` 只表示信任
  索引器，不证明源码版本。导入可选 source manifest（默认 `<scip>.source.json`，或用
  `--source-manifest` 指定）：`{format:1, algorithm:"blake3", revision?, documents:{path:hex}}`，
  key 是映射后的规范化 workspace path，value 是文件精确字节的 BLAKE3。判定：
  - 指纹匹配 → 允许导入；`exact` 还必须声明 `build_inputs` 标签。该标签只是导入审计，
    不是当前宏/生成输入/编译参数的验证。
  - 指纹不匹配 → 不导入该文档（保留 L1）；`strict` 下整个导入失败且不发布。
  - 文档未被 manifest 覆盖 → 不授予 `exact`；`strict` 失败，非 strict 以 `heuristic` 导入。
  - 显式指定的 manifest 缺失/不可读/格式错 → 失败；默认路径不存在才走无证据路径。
  - 无 manifest → 每个导入文档计入 `unverified`；`strict` 整体失败且不发布；非 strict 以
    `heuristic` 导入。**breaking correction**：`--trusted-indexer` 单独不再产生 `exact`
    （旧行为有意修正）。
  - HTTP 与 CLI 不把 import-time `exact` 当 current exact：统一输出 `heuristic` 并附
    `confidence_scope=import`；原始值只留在导入审计/DB 中。
  报告区分 `matched/mismatched/unverified`，并记录 manifest 来源与 revision 审计值；
  generation manifest 的 `import` 写入 `trusted_indexer`、`manifest_source`、
  `manifest_revision`、`matched/mismatched/unverified` 与 `exact_documents`（仅
  trusted 且匹配的文档）。revision 不参与置信度判定。manifest 校验路径规范化、64 位 hex、
  重复键与 16 MiB 上限。
- **普通 build 的 L2 继承**：父代存在、格式相同且 DB 可读时，只对 **path 与 content hash
  都未变化** 且父代被 SCIP 覆盖的文档继承 L2；rename/删除/hash 变化一律失效回 L1。
  依赖失效是不动点：某文档任一 SCIP target 符号若在父代拥有任何不在最终继承集合内的
  location，该文档整个 L2 覆盖失效（防跨文档 stale exact）；target 无 location 的
  external placeholder 可以继承。复制范围仅限最终继承文档的 locations、以及被保留 refs
  引用的 external placeholders，不无差别 upsert 全部旧符号。
  - `file_id` 按 path 重映射，`symbol_id` 按 `(scheme,key)` 重映射，`ref_id` 重建；
    `enclosing_symbol_id` 映射不到则 NULL；任何 target 映射缺失视为父代损坏，build 失败。
  - 继承在 L1 resolver 之后单事务执行；L2 refs 不参与 L1 解析。
  - 新代 manifest 的 `import` 写 `origin/origins/inherited_from/inherited_documents/
    invalidated_documents/sources`；来源无法从父代重建时 `origin` 为 `unknown`，不伪造
    `sources`。`active_origin` 取 `import.origin`。
- **真实 SCIP 索引验证**：本机没有 scip-java/scip-clang，**未验证**；当前仅用手工
  fixture 与单元/端到端测试。
- **分片**：按顶层目录/仓库分片与 fan-out 属 M6；M1 单 shard。
- **多版本**：每个快照独立索引目录；M4 起 unchanged 文件引用旧 content pack；
  旧代回收与保留策略属 M6。
- **长期目标指标**（未在 AOSP 规模验证，不作为已达成事实）：
  - 查询延迟：selective 查询（候选 < 1% 文件）P50 < 50ms；broad 查询单独报告，允许降级/超时。
  - 冷缓存与暖缓存分别报告；中型仓库结果不外推 AOSP。

## 12. 里程碑与验收（冻结）

| 里程碑 | 范围 | 验收 |
|---|---|---|
| **M0** | 调研 + 设计 + 评审 | 两份文档修订并通过最终全文复审 |
| **M1** | 发现/检测、SQLite files、content+trigram 快照、查询解析、CLI 搜索、全扫描 oracle | 固定硬件/语料/查询集；记录 selective/broad、冷/暖缓存、P50/P95、RSS、索引体积、候选数、降级数；正确性优先于任意延迟数字。tree-sitter 与 xref 不在 M1 |
| **M2** | 语法级符号/引用/能力矩阵：C/C++、Java、Python 最小 fixture | §7.4 矩阵；四态语义；多声明位置、嵌套 enclosing、新增定义使旧唯一解析失效；真实仓库抽样按语言报样本量与结果，不给无依据的总正确率 |
| **M3** | axum API v1 + vanilla TS/CM6 | 搜索、浏览、定义/候选/引用跳转；不引入 React；不做编辑、权限、多版本 |
| **M4** | repo manifest + correctness-first 增量 | 已实现：repo manifest；facts 缓存；稳定 doc_id；delta segment + tombstone；真实 compaction；跨代 content pack 复用；重启可见。严格模式默认内容 hash（`--fast` 为**未来选项**，尚未实现）。对拍测试覆盖修改/删除/新增/重命名/空文件/同尺寸同 mtime/二进制↔文本，并与全量重建逐项一致。性能记录见 `tools/bench-incremental.ps1`（只记录，不设门槛） |
| **M5** | SCIP importer + 文档级覆盖 | 已实现：streaming 解析、range/encoding 转换、`project_root` 映射、staging 导入（失败不发布）、document coverage、external placeholder、source manifest 指纹校验（`exact` 需 trusted + 匹配）、L2 优先展示、重复 document 拒绝与多 origin 策略。**真实 SCIP 工具未验证**（本机无 scip-java/scip-clang，fixture 为手工构造）；无 manifest 时一律 heuristic，不再假设源码版本匹配；Relationship 未导入（unsupported/未来项）；Kythe 仅未来方向 |
| **M6** | 分布式分片、多版本、权限 | 后续 |

## 13. 原型现状与基准

【原型链路已跑通】（有代码与测试，但存在 §16 已知 P0，尚未通过新的 correctness gate）：

- trigram 索引与查询（子串/正则/字段过滤）、查询语言解析。
- tree-sitter 解析：C、C++、Java、Python、JS/TS、Rust。
- SQLite 符号/引用存储（v2 模型已落地：content pack、字节区间、enclosing、候选目标；见 §16.7）。
- 启发式名称解析（同文件 → include 可达 → 同目录 → 全局唯一；无证据时 ambiguous）。
- axum 服务与 Web UI 端到端（搜索 → 打开文件 → 点击标识符 → 定义/引用面板）。
- 171 个 Rust 测试通过（截至 M5，以 `cargo test` 实际输出为准），clippy 零警告（工程健康，不构成搜索或解析正确性的证明）。

初步基准（开发机，**非 AOSP 验证**）：

- 硬件：Intel Core Ultra 7 255H（16 核），32GB，Windows。
- 语料：Redis 源码（`git clone --depth 1`），1899 个索引文件（908 个被解析，16 个跳过），
  9.28 万符号，53.8 万引用，trigram 10.9 MB，索引 17.4 s
  （解析 8.0s / 写库 4.6s / 名称解析 3.9s / trigram 0.8s）。
- 查询（HTTP，暖缓存，7 次中位数）：`zmalloc` 3.6ms；`int` 2.2ms；
  `/ae?sort\w+\(/` 84.4ms。
  （`ab` 数据点已删除：旧实现可能走空候选，结果不正确，性能数据无效。）
- **不能线性外推到 AOSP**（上亿行、数百万文件）。

## 14. 风险

| 风险 | 缓解 |
|---|---|
| 语法级名称解析精度有限（重载、宏、模板、shadowing） | 四态 + 候选集显式；L2 用 SCIP 精确化 |
| AOSP 全量规模验证需要代码与时间 | 用开源仓库实测并报告，不外推 AOSP；分片设计预留 |
| Windows 路径大小写/编码 | 保留原始路径；查找键按文件系统配置；UTF-8 存储 |
| SQLite 大库写入吞吐 | 批量事务、WAL、按分片拆库 |
| tree-sitter grammar 质量参差 | 语言插件化；缺失语言退回 L0 |
| 多版本索引存储膨胀 | content pack 跨代引用 + 快照引用计数（M4/M6） |
| 不可变快照与工作树漂移 | content.bin 作为唯一读取源（§4） |

## 15. 剩余开放问题

设计层面的主要决策已冻结。剩余实现级问题在对应里程碑解决：

1. trigram posting 是否压缩（delta+varint）——由基准决定，不预先承诺。
2. content pack 的压缩与跨代 GC 形式——M6。
4. 分布式分片与多版本的存储形态——M6。
5. `--fast`（size+mtime）变更检测——未来选项，未实现。

## 16. 正确性 gate、安全与资源约束（最终补充）

### 16.1 搜索正确性 gate（M1 必过）

- Candidate Planner 基于 `regex-syntax` HIR，生成保守的 `All/None/Gram/And/Or`：
  - `All` 在 AND 中是单位元、在 OR 中吸收；任何无法证明必要的约束一律返回 `All`。
  - `None` 表示可证明不匹配。
- Exact Evaluator 必须先验证**完整查询 AST**，再收集高亮；不能只验证单个 pattern。
- 回归 fixture（必须）：
  1. `ab`：literal 非空但 gram 为空 → 全扫描，不能返回空集。
  2. `abcdef|xy`：`xy` 分支没有字面量 → 不得被 `abcdef` 错约束。
  3. `foo abcd`：文件必须同时匹配两个 pattern，不能只匹配其一。
- 随机小语料对全扫描 oracle 做差分测试（同一文件集合、同一 regex/大小写语义）。

### 16.2 符号身份（M2 必过）

- 两个不同 C 文件的同名同签名 static 函数必须保持不同 SymbolId，各自调用解析到本文件。
- 声明位置默认独立，只有证据充分才合并。

### 16.3 候选截断

- 允许有界存储，但必须提供 `candidate_count`（可得时）与 `candidates_truncated=true`；
  状态只能是 `ambiguous`；API/UI 不得声称展示全部候选，不得升级为 resolved/heuristic 单跳。

### 16.4 M3 安全边界

- file/tree/xref 仅允许 snapshot 中明确收录的文件；未收录一律 404。
- content pack 是唯一内容源。
- 默认不启用 CORS；跨源访问只能显式 allowlist。loopback 不能代替授权边界。
- 保留请求大小、分页与查询预算限制。

### 16.5 M3 并发与加载路径

- 不可变 snapshot 可被只读请求共享；不得用全局互斥锁串行化所有搜索/SQLite。
- 阻塞/CPU 工作进入有并发上限的 blocking worker；SQLite 使用与 worker 匹配的只读连接。
- trigram 完整性与 range 校验在 snapshot 加载时做一次，不在每次查询重扫全 gram 表。
- 在线热切换可在 M4 实现，不要求 ArcSwap 等具体 crate。

### 16.6 资源红线（规模验收前）

- 索引管道必须有界队列/批次与可配置内存预算。
- posting 构建超预算时采用外部排序/分段写出。
- 记录峰值 RSS。
- 本轮不承诺 delta 压缩、位置 trigram、字符串字典或特定 compaction 策略。

### 16.7 v2 改造归属

content/doc_id/pack → M1（已完成）；symbol/ref/enclosing/候选 → M2（已完成）；
API v1（snapshot、0-based UTF-16 坐标、分页）→ M3（已完成）。



## 17. trigram posting v2（delta+varint）

- posting 编码：升序去重 doc_id，首值绝对值 + 后续 delta 的 LEB128 varint；表项不变。
- `TrigramIndex` `VERSION=2`；`INDEX_FORMAT=22`；旧 v1 代打开时明确拒绝并提示重建，无透明迁移。
- **严格失败**：截断、超长 varint、delta 溢出、零 delta、count 不符、未消费字节 → 结构化错误；快照加载时 `validate()` 完整校验一次，绝不返回前缀或静默漏结果。
- 多代 segment 必须同版本；manifest 标新格式但 segment 为 v1 时放弃父代复用，全量重建并保留旧代。
- 实验数据（本机 Redis）：segment 10.9MB → 3.9MB；冷启动 open+query 代理测量 189ms → 141ms（含进程启动，非精确分解）。


## 18. resolver 分桶设计(待实现原型)

目标:把 resolver 工作集从随语料线性增长改为一组可配置的有界桶。

- 按 name 批处理(默认 10k 个 name):符号、引用都从 SQLite 按批查询,批结束释放;`symbols_by_name`、`by_file`、`sym_by_scope_name`、`sym_by_path` 不再全量常驻。
- `unique_names` 在当前 name 组的 module-level 候选中直接去重 id 计算,不建全表、不做逐 name COUNT。
- `merge_declarations` 同样按 name 批流式;`include_map` 是文件级,常驻。
- 顺序契约:每批只写 `resolution_plan(ref_id, symbol_id, rank, status, candidate_count, truncated, origin, confidence)`,最终按 `ref_id, rank` 集合式写入 `ref_targets` 并更新 `refs`;候选 location 顺序固定为 `(rank, scheme, symbol_id)`;无候选/unsupported 不写 plan 行,保持原状态。
- enclosing 按 file 游标流式;超大 name/file 组需要外溢策略,原型若未实现,必须标注为剩余无界点,不得宣称完成。
- refs 需要 `(name, id)` 复合索引。实测(kernel 子集库副本):创建 3.62s、125.8MB;删除后遗留 15,355 个 freelist 页(约 120MB),checkpoint 不归还。
- 验收:feature flag 下与当前实现做完整 DB/search/xref/四态/candidate_count 对拍,同时比较峰值与总耗时;若峰值不降或成本抵消,保留现路径并转向其它瓶颈。

