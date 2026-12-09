# 设计文档：xref — 开源代码交叉引用与检索系统

> 定位：单机可跑、可扩展到 AOSP 规模的代码搜索与交叉引用工具。
> 对标 cs.android.com / OpenGrok，补齐“语义交叉引用 + 现代 UI + 开源”的缺口。

## 1. 目标与非目标

### 目标

1. **检索**：子串、正则、布尔查询、字段过滤（`file:` `lang:` `path:`），百万文件毫秒级。
2. **交叉引用**：符号定义/引用/实现/继承/调用关系，可跨文件跨仓库跳转。
3. **代码浏览**：文件树、语法高亮、面包屑、引用计数、行内跳转。
4. **增量索引**：按文件内容 hash 只重索引变化文件。
5. **多仓库**：原生支持 AOSP repo 风格的多 git 仓库超级项目。
6. **可扩展语义**：分层索引，语法级打底，编译级精确索引可导入（SCIP/Kythe）。

### 非目标（第一版）

- 不做在线代码编辑、不做代码评审（Gerrit 的职责）。
- 不做跨版本 diff/blame 的完整实现（先留接口）。
- 不在本机环境里跑完整 AOSP 构建（没有 AOSP 源码树，验证用开源仓库 + 基准外推）。
- 不做 IDE 协议（LSP）服务端。

## 2. 总体架构

```
                 ┌──────────────────────────────────────────────┐
  源码树 / repo   │                索引管道 (Rust)                │
  manifest  ────▶ │ discover → detect lang → parse (tree-sitter) │
                 │      → name resolution → persist             │
                 └───────┬──────────────────────┬───────────────┘
                         │                      │
                 ┌───────▼────────┐    ┌────────▼─────────┐
                 │  SQLite 元数据  │    │ trigram 倒排文件  │
                 │  files/symbols  │    │ (mmap, 可增量合并) │
                 │  refs/edges     │    └────────┬─────────┘
                 └───────┬────────┘             │
                         └──────────┬───────────┘
                                    │
                         ┌──────────▼──────────┐
                         │  HTTP 服务 (axum)    │
                         │  search / file /     │
                         │  tree / xref API     │
                         └──────────┬──────────┘
                                    │
                         ┌──────────▼──────────┐
                         │  Web UI (TS + CM6)   │
                         └─────────────────────┘
```

**分层语义模型**（核心设计）：

| 层 | 来源 | 覆盖 | 精度 | 成本 |
|---|---|---|---|---|
| L0 文本 | 所有文件 | 100% | 子串/正则 | 低 |
| L1 语法 | tree-sitter | 常见语言 | 启发式名称解析 | 中 |
| L2 语义 | SCIP / Kythe / clangd | 按项目导入 | 编译级精确 | 高 |

UI 对每个引用显示置信度（L1 启发式 vs L2 精确），并允许用户查看候选定义。

## 3. 技术栈

| 层 | 选型 | 理由 |
|---|---|---|
| 索引器/服务 | Rust（axum, rusqlite, tree-sitter, rayon, clap） | 性能、单二进制部署、本机工具链已验证 |
| 元数据/图存储 | SQLite（WAL） | 嵌入式、事务、零运维；接口抽象后可换 |
| 文本索引 | 自研 trigram 倒排（mmap） | 参考 Zoekt 设计；不受 Go 工具链约束；增量友好 |
| 解析 | tree-sitter（C/C++/Java/Kotlin/Python/TS 等） | 增量、容错、多语言 |
| 精确索引 | SCIP 导入（后续），Kythe/Kzip 兼容 | 生态活跃、协议简单 |
| 前端 | TypeScript + Vite + CodeMirror 6 | 轻量、可控、无重框架 |
| 测试 | Rust 内建 test + 集成 fixtures | TDD |

## 4. 数据模型

> 经评审冻结（M2）：符号身份、位置、引用、候选目标分离；坐标以字节区间为存储真值。

SQLite 主库（每个索引快照一个目录）：

```sql
CREATE TABLE files (
  id       INTEGER PRIMARY KEY,
  path     TEXT NOT NULL,            -- 原始大小写, '/' 分隔
  path_key TEXT NOT NULL UNIQUE,     -- 查找键: Linux 区分大小写; Windows/macOS 可折叠
  repo     TEXT,
  lang     TEXT NOT NULL,
  size     INTEGER NOT NULL,
  mtime    INTEGER NOT NULL,
  hash     TEXT NOT NULL,
  indexed_at INTEGER NOT NULL
);

-- 逻辑符号身份: 不含位置
CREATE TABLE symbols (
  id        INTEGER PRIMARY KEY,
  scheme    TEXT NOT NULL,          -- l1 | scip | kythe
  key       TEXT NOT NULL,          -- scheme 内唯一键(snapshot 内唯一)
  lang      TEXT NOT NULL,
  name      TEXT NOT NULL,
  kind      TEXT NOT NULL,
  container TEXT,
  signature TEXT,
  origin    TEXT NOT NULL,          -- tree-sitter | scip-java | clangd ...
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
  line       INTEGER NOT NULL,
  col        INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  end_col    INTEGER NOT NULL,
  role       TEXT NOT NULL          -- definition | declaration
);
CREATE INDEX idx_symloc_symbol ON symbol_locations(symbol_id);
CREATE INDEX idx_symloc_file ON symbol_locations(file_id);

-- 引用出现位置: 不存唯一 symbol_id
CREATE TABLE refs (
  id         INTEGER PRIMARY KEY,
  file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  start_byte INTEGER NOT NULL,
  end_byte   INTEGER NOT NULL,
  line       INTEGER NOT NULL,
  col        INTEGER NOT NULL,
  end_line   INTEGER NOT NULL,
  end_col    INTEGER NOT NULL,
  name       TEXT NOT NULL,
  kind       TEXT NOT NULL,
  resolution_status TEXT NOT NULL DEFAULT 'unresolved'  -- unresolved|resolved|ambiguous|unsupported
);
CREATE INDEX idx_refs_file ON refs(file_id);
CREATE INDEX idx_refs_name ON refs(name);

-- 引用候选目标: 0 个未解析, 1 个确定, N 个歧义候选
CREATE TABLE ref_targets (
  ref_id     INTEGER NOT NULL REFERENCES refs(id) ON DELETE CASCADE,
  symbol_id  INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  rank       INTEGER NOT NULL,
  origin     TEXT NOT NULL,
  confidence TEXT NOT NULL,        -- heuristic | exact
  PRIMARY KEY (ref_id, symbol_id)
);
CREATE INDEX idx_reftargets_symbol ON ref_targets(symbol_id);

CREATE TABLE edges (
  src   INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  dst   INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  kind  TEXT NOT NULL,
  layer INTEGER NOT NULL DEFAULT 1,
  UNIQUE(src, dst, kind)
);
CREATE INDEX idx_edges_dst ON edges(dst, kind);

CREATE TABLE includes (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  target  TEXT NOT NULL,
  quoted  INTEGER NOT NULL,
  kind    TEXT NOT NULL,
  line    INTEGER NOT NULL,
  col     INTEGER NOT NULL
);
```

**trigram 索引格式**（自研二进制，mmap）：

```
header: magic "XTG1", version, ngrams, total_postings, files_count
ngram table: sorted [gram: u32, offset: u64, count: u32]
postings: 按 gram 分组、升序的 file_id: u32 数组
```

- 查询：从模式中提取必要 trigram → 取 posting list → AND/OR 合并 → 候选文件 → 逐文件正则验证。
- 增量：新文件写入新 segment；查询时合并 segment；后台 LSM 式合并（第一版先支持重建）。

## 5. 索引管道

1. **发现**：`walkdir` 遍历，尊重 `.gitignore` / 内置排除（二进制、超大文件、`out/`）。
2. **语言检测**：扩展名 + shebang + 文件名（`Android.bp` 等）。
3. **变更检测**：`size + mtime` 快速判断，变化时算内容 hash。
4. **解析**（rayon 并行）：tree-sitter 语法树 → 提取
   - 定义：函数、类、方法、字段、宏、命名空间、类型别名、模块
   - 引用：标识符 token、调用、继承/实现、include/import
   - 结构：所在作用域栈、容器符号
5. **名称解析**（全局两遍）：
   - 第一遍收集全部定义，建立 `name → [symbol]` 倒排。
   - 第二遍对每个引用做候选筛选：
     a. 同文件作用域链（最近声明优先）；
     b. include/import 可达集合（C/C++ 头文件、Java import、Python import）；
     c. 同包/同目录优先；
     d. 全局同名唯一 → 直接链接；
     e. 多候选 → 记录候选集合，`symbol_id` 取最优，UI 显示“N 个候选”。
6. **持久化**：单写线程批量事务写 SQLite；trigram 收集后写 segment。

### 符号唯一标识（USR）

```
<lang>|<repo>/<path>|<kind>|<container>|<qualified-name>|<signature-hash>
```

- 重载函数：语法级用参数列表文本 hash 近似；L2 导入时用 SCIP 的 symbol 字符串替换。
- 跨文件合并：同一 `usr` 的多个声明（头文件声明 + 源文件定义）通过 `merge_key`
  （名字 + 容器 + 签名）合并为一个 symbol，保留全部位置。

## 6. 查询语言

对齐 cs.android.com 的常用能力：

```
foo bar              隐式 AND 子串
"foo bar"            短语
/foo.*bar/           正则
file:\.h$            文件路径过滤(子串或正则)
-path:test/          排除路径
lang:c++             语言过滤
sym:main             符号名过滤
case:yes             大小写敏感
```

解析为 AST：`And([Substr("foo"), Substr("bar"), FileFilter(...)])`。

## 7. HTTP API

```
GET /api/search?q=&offset=&limit=      → { matches: [{file, line, col, snippet, symbol?}], total, … }
GET /api/file?path=                   → { content, lang, symbols, refs }
GET /api/tree?path=&depth=             → 目录树
GET /api/symbol?name=&kind=            → 符号列表
GET /api/xref?file=&line=&col=         → { definition, references[] }
GET /api/refs?id=                      → 某符号的全部引用
GET /api/def?file=&line=&col=          → 光标处符号的定义
GET /api/stats                        → 索引统计(文件数/符号数/引用数/耗时)
```

## 8. 前端（Web UI）

- 布局：顶部搜索框；左侧文件树；中间代码视图；右侧引用/结果面板。
- CodeMirror 6 代码视图：语法高亮、行号、可点击 token（定义跳转、引用高亮）。
- 搜索结果：文件分组、上下文行、匹配高亮、键盘导航（`j/k`、`Enter`）。
- 交叉引用：光标处显示“定义: file:line”，引用列表可跳转。
- 无框架、无 CDN 依赖，Vite 构建后由 axum 静态托管。

## 9. 规模与增量

- **分片**：索引按顶层目录/仓库分片，查询 fan-out 合并。
- **多版本**：每个快照独立索引目录；文件内容按 hash 去重（CAS）。
- **并行**：解析 rayon 线程池；SQLite 单写者；trigram 写入独立文件。
- **内存**：trigram 查询走 mmap；SQLite 页缓存按需配置。
- **长期目标指标**（尚未在 AOSP 规模验证，不作为已达成事实）：
  - 索引吞吐：≥ 1 MB/s/核（L1 解析）
  - 查询延迟：selective 查询（候选 < 1% 文件）P50 < 50ms；broad 查询单独报告，允许降级为流式/超时
  - 冷缓存与暖缓存分别报告；中型仓库结果不外推 AOSP

## 10. 里程碑

| 里程碑 | 内容 | 状态 |
|---|---|---|
| M0 | 调研 + 设计 + 评审 | 进行中（评审未定稿） |
| M1 | 索引器：发现/解析/存储 + trigram 检索 | 进行中（trigram/解析核心已实现并测试，管道待验证） |
| M2 | 语法级交叉引用（C/C++/Java/Python） | 部分（解析已实现，解析器/数据模型按评审重构中） |
| M3 | Web UI（搜索 + 浏览 + 跳转） | 未开始 |
| M4 | 增量索引 + AOSP repo manifest 支持 | 未开始 |
| M5 | SCIP 导入（L2 精确索引） | 未开始（接口预留） |
| M6 | 分布式分片、多版本、权限 | 未开始 |

## 11. 验证计划

1. **单元测试**：trigram 查询分解与合并、查询语言解析、名称解析优先级、增量判断。
2. **集成测试**：索引一个 fixture 仓库，断言定义/引用链接。
3. **真实代码验证**：索引本仓库 + 一个中型开源项目，人工核对跳转正确率。
4. **性能基准**：`cargo bench` / 脚本记录索引吞吐与查询 P50/P95，外推 AOSP 规模。
5. **端到端**：启动服务，浏览器/HTTP 验证搜索与交叉引用。

## 12. 风险与开放问题

| 风险 | 缓解 |
|---|---|
| 语法级名称解析精度有限（重载、宏、模板） | 显示置信度与候选；L2 用 SCIP/clangd 精确化 |
| AOSP 全量规模验证需要代码与时间 | 用开源仓库测吞吐并外推；分片设计预留 |
| Windows 路径大小写/编码 | 保留原始路径；查找键按文件系统配置折叠（Windows/macOS）或区分大小写（Linux）；统一 UTF-8 存储 |
| SQLite 大库写入吞吐 | 批量事务、WAL、按分片拆库 |
| tree-sitter grammar 质量参差 | 语言插件化，按语言启用；缺失语言退回 L0 |
| 多版本索引存储膨胀 | 内容寻址去重 + 快照引用计数 |

## 13. 开放决策（评审关注点）

1. trigram 索引第一版用 SQLite 表还是自定义 mmap 文件？（本文档选后者，MVP 可先简化）
2. 名称解析是否引入“候选集”模型，还是第一版只做唯一匹配？
3. 前端是否需要 React，还是 vanilla TS + CodeMirror 足够？
4. SCIP 与 Kythe 两个 L2 格式都支持，还是先 SCIP？

## 14. M1 冻结结论与初步基准（2026-12）

### 14.1 评审冻结（M1）

1. **正确性 oracle**：主 oracle 为项目内的全量扫描实现（同一文件集合、同一 regex/大小写语义）；ripgrep 只做第二 oracle。M1 仅索引合法 UTF-8，非 UTF-8 文件计数并跳过。
2. **基准口径**：固定查询集，报告冷/暖缓存、候选文件数、结果数、超时/降级次数。无可用 trigram、长度 <3、宽泛正则必须明确允许全扫描或返回 broad_query 标记，**不能错误返回空集**。
3. **原子发布**：generation 目录 + 原子替换 `CURRENT` 指针；服务请求固定 snapshot id。M1 不实现旧代回收。
4. 存储替换（SQLite posting 等）留到基准证明有瓶颈之后，不保留双实现承诺。

### 14.2 当前实现边界

- trigram：单 segment、不可变快照、只读 mmap；posting 为定长 u32（未压缩）。
- 增量：未实现（每次全量重建，M4）。
- 非 UTF-8：跳过并计数（`skipped_files`）。
- 无字面量/短查询：全扫描并在结果中标记 `full_scan`；不支持的正则降级为字面量并标记 `degraded`。
- 路径：保留原始大小写；查找键按文件系统约定（Windows/macOS 折叠，Linux 区分）。

### 14.3 初步基准（开发机，非 AOSP 验证）

硬件：Intel Core Ultra 7 255H（16 核），32GB，Windows。

语料：Redis 源码（git clone --depth 1），1899 个索引文件（908 个被解析，16 个跳过），
9.28 万符号，53.8 万引用，trigram 索引 10.9 MB。

索引耗时 17.4 s：
| 阶段 | 耗时 |
|---|---|
| 解析（tree-sitter） | 8.0 s |
| 写库（SQLite） | 4.6 s |
| 名称解析 | 3.9 s |
| trigram 构建 | 0.8 s |

查询延迟（HTTP API，暖缓存，7 次中位数）：
| 查询 | 类型 | P50 |
|---|---|---|
| `zmalloc` | selective 子串 | 3.6 ms |
| `int` | broad 子串 | 2.2 ms |
| `/ae?sort\w+\(/` | 正则 | 84.4 ms |
| `ab` | 无 trigram，全扫描 | 2.3 ms |

**明确限制**：以上是约 1900 文件的中型仓库数据点，不能线性外推到 AOSP（上亿行、数百万文件）。
posting 去重/压缩、内容内联、分片、增量索引都是达到 AOSP 规模前的必要工作（M4+）。
