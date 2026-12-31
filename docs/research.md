# 调研报告：类 AOSP Code Search 的开源代码检索与交叉引用工具

> 目标：构建一个开源工具，在大型多仓库代码库（AOSP 级）上提供
> “全文/正则检索 + 符号检索 + 语义交叉引用 + 代码浏览”的体验，
> 对标 https://cs.android.com 与 OpenGrok。
>
> 状态：调研阶段（2026-12）

## 1. 对标产品拆解

### 1.1 cs.android.com（Android Code Search）

AOSP 官方代码搜索站。公开可观察到的能力：

- **代码浏览**：多仓库文件树（AOSP 是 repo 多仓超级项目）、语法高亮、面包屑、行级 blame/history 跳转。
- **文本检索**：全文搜索、正则搜索、`file:` / `lang:` / `path:` 等过滤器、结果按文件聚合。
- **符号检索**：按符号名搜索，结果区分定义与引用。
- **交叉引用**：跳转定义（Go to definition）、查找引用（Find usages）、类型/继承关系跳转。
- **跨仓库**：一个符号的定义与引用可以横跨 AOSP 的数百个 git 仓库。

**技术底座（公开信息）**：

- 前端为 Google Code Search 的 UI。
- 交叉引用由 **Kythe** 提供（Google 开源的、语言无关的代码索引与交叉引用系统）。
- AOSP 索引由 Google 内部构建；Kythe 的 `VName` 用 corpus 表示代码库、
  path 表示文件，天然支持多仓库。

### 1.2 OpenGrok

- Java + Lucene 全文索引；ctags 生成定义索引；支持版本控制历史索引。
- 优点：成熟、单机可跑、可增量、支持大量语言。
- 缺点：**交叉引用是 ctags 级别的**（定义跳转），没有真正的语义引用图；
  查询语言和 UI 相对老派；大规模下 Lucene 查询与索引调优成本高。

### 1.3 Sourcegraph

- 业界产品级方案：**Zoekt**（trigram 文本索引）+ **SCIP/LSIF**（精确代码智能）。
- 2024 年后核心产品闭源；但 **SCIP 协议与各语言索引器是开源的**（Apache-2.0）。
- 优点：产品体验、查询语言、精确导航。
- 缺点：不能作为完整开源方案自部署。

### 1.4 Kythe

- Google 开源。核心是 **图存储**（fact/edge 三元组）+ **VName 命名** + schema。
- C++/Java/Go/Rust/TS 等有 indexer；需要从构建系统提取编译信息。
- 优点：语义最完整、跨语言、存储格式与语言无关。
- 缺点：**重**。构建依赖 Bazel，部署与二次开发门槛高，serving 工具简陋。

### 1.5 Glean（Meta）

- 事实数据库 + Angle（Datalog 风格查询语言），schema 驱动，增量存储。
- 为 monorepo、数十亿 fact 设计。
- 缺点：偏内部基础设施，完整检索/浏览 UI 需自建；语言索引器开源程度不一。

### 1.6 clangd（C/C++ 语义索引）

- `compile_commands.json` 驱动的后台索引，`clangd-indexer` 生成静态索引，
  支持 remote index。
- 优点：C/C++ 精度高；**AOSP 的 Soong 可生成 compile_commands.json**。
- 缺点：只覆盖 C/C++；索引格式面向 LSP，不是为大规模 Web 服务设计的。

### 1.7 SCIP

- 语言无关的代码智能协议（protobuf），一个项目一个索引文件。
- 索引器：scip-java（Java/Scala/Kotlin）、scip-clang（C/C++）、
  scip-typescript、scip-python、rust-analyzer 等。
- 优点：协议简单、易导入、生态丰富。
- 缺点：依赖各语言构建环境；索引器质量与覆盖参差。

## 2. 检索层对比

| 方案 | 原理 | 优点 | 缺点 |
|---|---|---|---|
| Zoekt | trigram 倒排 + 正则验证 | 成熟、快、支持正则/布尔查询、有 ctags 符号排序 | Go 实现；大索引分片需自己运维 |
| google/codesearch | trigram 倒排 + 正则 DFA | 正则检索理论扎实、索引紧凑 | 已归档；增量更新困难 |
| livegrep | 后缀数组 + RE2 | 极快 | 内存占用大；增量困难 |
| Lucene / Tantivy | 倒排 + 分词 | 生态成熟 | 代码检索不适合分词；任意子串/正则支持弱 |
| ripgrep | 不建索引 | 零成本 | O(代码量)，大库上无法交互式 |

**结论**：trigram 倒排是代码检索的最佳平衡点：
- ≥3 字节且能提取必要条件的模式可预过滤为 trigram 的 AND/OR；其余模式全扫描；
- 正则先提取必要 trigram 字面量做预过滤，最终仍用正则引擎按原语义验证；
- 新增文件可追加；修改/删除必须失效旧 posting（tombstone/合并），不是天然增量。

MVP 决策（评审后冻结）：文本索引自研 trigram，但 M1 只做**不可变全量快照 + 原子发布**（generation 目录 + `CURRENT` 指针），单 segment、只读 mmap；不做 segment 在线合并、增量、分片。SQLite 只存元数据与符号图。

## 3. 存储层对比

| 方案 | 优点 | 缺点 |
|---|---|---|
| SQLite | 嵌入式、事务、成熟、单文件、FTS5 | 高并发写入一般；超大数据需分片 |
| RocksDB | 高写入吞吐、LSM | 需自己维护 schema 与查询层 |
| PostgreSQL | 服务化、并发好 | 运维重、部署复杂 |
| 自定义 mmap 列存 | 读性能最佳、内存映射 | 开发成本高，适合后期优化 |

**结论**：元数据用 SQLite（WAL）；文本索引为自研不可变 mmap trigram 快照（M1 冻结），不保留双实现。

## 4. AOSP 的特殊性

1. **多仓库**：`.repo/manifest.xml` 描述数百个 git 项目，需要路径→仓库映射；
   交叉引用必须跨仓库。
2. **规模**：完整检出 100GB 量级，文件数百万，代码十亿行量级。必须：
   - 增量索引（默认内容 hash；显式快速模式才用 size+mtime）；
   - 索引与查询分离，可水平分片；
   - 查询走倒排索引；无法提取必要条件的模式允许明确标记的全扫描/降级，不能错误返回空集。
3. **多语言**：C/C++、Java、Kotlin、Python、Go、Rust、Shell、Make/Blueprint 等。
4. **构建信息可得**：Soong 可生成 `compile_commands.json`（C/C++ 精确索引），
   Java/Kotlin 可用 soong 的 javac 参数构造 classpath（SCIP-java 需要）。
5. **多版本**：不同分支/里程碑，需要版本维度（索引快照 + 查询时选择）。

## 5. 现有开源工具的缺口

| 能力 | OpenGrok | Kythe | Glean | Sourcegraph OSS | 我们要做的 |
|---|---|---|---|---|---|
| 全文/正则检索 | ✅ | ❌ | ❌ | ✅(Zoekt) | ✅ |
| 符号检索 | 部分 | ✅ | ✅ | ✅ | ✅ |
| 语义交叉引用 | ❌ | ✅ | ✅ | ✅(SCIP) | ✅（分层） |
| 开箱即用的 Web UI | ✅ | ❌ | ❌ | ❌ | ✅ |
| 增量索引 | ✅ | 复杂 | ✅ | ✅ | ✅ |
| 多仓库/巨大规模 | 部分 | ✅ | ✅ | ✅ | ✅ |
| 轻量部署（单机起跑） | ✅ | ❌ | 部分 | ❌ | ✅ |

**缺口**：没有一个开源项目同时做到“开箱即用 + 语义交叉引用 + 大规模 + 现代 UI”。
这正是本项目的定位。

## 6. 调研结论

1. **语义层必须分层**：编译级精确索引（SCIP/Kythe/clangd）成本高、覆盖不全；
   语法级启发式索引（tree-sitter）覆盖全语言、成本低。两者互补：
   - L0：文本层（trigram）覆盖所有通过过滤的文本文件；
   - L1：语法层（tree-sitter）覆盖常见语言，启发式名称解析；
   - L2：语义层（SCIP/Kythe/clangd）按需导入，覆盖关键项目。
2. **不自造完整 Kythe**：兼容其数据模型思路即可，L2 直接支持导入 SCIP
   （生态更活跃）；Kythe 仅保留为未来方向。
3. **检索层自研 trigram**（Rust），参考 Zoekt 的设计而非依赖它（Go 工具链且
   分片运维复杂）。
4. **元数据存 SQLite**；文本索引为自研不可变 mmap trigram 快照（M1 冻结），
   接口抽象但不保留双实现。
5. **UI 必须是一等公民**：AOSP 的“惊艳”很大程度来自交互（高亮、跳转、引用计数、
   文件树、快捷键）。

## 7. 参考来源

- Kythe 概览与存储模型：https://kythe.io/docs/kythe-overview.html ,
  https://kythe.io/docs/kythe-storage.html
- SCIP：https://github.com/scip-code/scip
- clangd 索引设计：https://clangd.llvm.org/design/indexing
- Zoekt：https://github.com/sourcegraph/zoekt
- OpenGrok：https://github.com/oracle/opengrok
- Glean：https://glean.software/
- Google codesearch（归档）：https://github.com/google/codesearch
