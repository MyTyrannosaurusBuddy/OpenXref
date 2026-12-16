# OpenXref vs OpenGrok（XNU）差距记录

对比时间：2026-12-12。基线：

- OpenGrok：`https://competitor-opengrok.x-ringtek1.com/source/`，项目 `xnu`
- OpenXref：`https://competitor-opengrok.x-ringtek1.com/openxref/xnu/`
- OpenXref 部署：二进制 `0771352`，web `0a1c51a`，索引
  `gen-1797388305216`，format 21，extractor 21

## 1. 项目模型（已完成对齐）

OpenGrok：

- `/source/` 项目列表
- `/source/xref/<project>/` 项目入口

OpenXref 现在：

- `/openxref/` 项目列表，逐个拉取 `/api/v1/stats` 展示文件/符号/refs
- `/openxref/xnu/` xnu 项目入口
- `/openxref/xnu/api/v1/...` 项目 API
- 旧 `/openxref/?path=...` / `?q=...` 仅在显式
  `-Dopenxref.legacyProject=xnu` 时迁移到该项目；未配置时显示项目选择页，
  绝不按配置顺序猜测语料
- Tomcat `ProxyServlet` 按第一段路径路由：
  `-Dopenxref.projects="xnu=http://127.0.0.1:7891;other=http://127.0.0.1:7892"`
- 每个项目仍是一个独立 Rust 进程 + 独立索引 + 独立 web bundle
  （`npm run build:project -- /openxref/<project>/`；独立根部署仍用
  `npm run build`，默认 base `/`）
- 项目名/backend URL 在启动时校验；重复项目名只保留第一个，非法 scheme、
  userinfo、query/fragment、`.`/`..` 名会被拒绝

## 2. 检索差距

| 能力 | OpenGrok | OpenXref 当前 |
|---|---|---|
| 全文搜索 | `full=` | `q=`，支持词/短语/正则/`file:`/`lang:` |
| Definition 搜索 | 有 | 有（`/api/v1/symbols?role=definition`，UI 模式） |
| Symbol 搜索 | 有 | 有（UI 模式） |
| 文件路径搜索 | 有独立入口 | 有（`/api/v1/files`，UI 模式） |
| History 搜索 | 有 | 无 |
| Type 过滤 | 有 | 无 |
| 多项目选择 | 有，项目多选 | 项目列表可进入，但无跨项目搜索 |
| 结果分组 | 按目录 + 文件 | 全文结果已按目录 + 文件；跨页复用同文件分组 |
| 行级摘要 | 有，带上下文省略 | 有原始行文本，按服务端实际命中范围高亮 |
| 命中高亮 | 有 | 有（phrase/case/literal `-`/regex 都由服务端给出精确 UTF-16 范围；不可见命中不高亮） |
| 总数 | 显示 `Results 1–25 of 750` | 只显示“已显示 N / more available”，没有总数 |
| 分页 | 25/页，页码 | 100/页，`Load more`；见下方上限说明 |
| 排序 | relevance / last modified / path | 固定内部顺序 |
| 搜索范围 | 多 project | 单 project |

OpenGrok `full=panic` 实测：750 条，25/页，按目录/文件分组，带 snippet。
OpenXref `q=panic` 实测：100/页，可 `Load more`，目录/文件分组和精确命中高亮
已具备；仍没有总数、排序和跨项目搜索。

分页上限（当前实现，不宣称完整枚举）：

- HTTP `limit` 上限 200，默认 100。
- `offset` 上限 10000；超过返回 400，不会重复最后一页。
- 搜索器每个 pattern 在每个文件最多保留 500 条命中。
- `complete=false` 且 `next_offset=null` 表示已到硬上限；UI 显示
  “result limit reached; narrow the query”，保留已显示结果。
- 分页通过重跑 `limit+offset` 前缀实现，不是恒定成本的服务端 cursor。

## 3. 文件/展示差距

| 能力 | OpenGrok | OpenXref 当前 |
|---|---|---|
| 目录浏览 | 名称/日期/大小/#Lines/LOC | 左侧树只有名称；结果区目录视图有文件大小/mtime（无 LOC） |
| 文件面包屑 | 有 | 有，可点击进入目录列表与文件 |
| 行号/行链接 | 有 | 有 |
| 符号点击/xref | 有 | 有 |
| 引用/定义面板 | 有 | 有，含 refs/definitions |
| History | 有 | 无 |
| Annotate/blame | 有 | 无 |
| 文件元数据 | 日期、大小、行数、LOC | 目录列表显示大小/修改时间；文件页显示行范围 |
| 编码/二进制 | 多种编码、二进制处理 | `utf-8-lossy` 文本 |
| 主题/阅读体验 | 经典 OpenGrok 表格 | CodeMirror 浅色、固定 xref 面板 |

## 4. XNU 索引质量

当前索引是 L1（tree-sitter）单一 origin，部署 `0771352` / extractor 21：

- refs 2,202,698
- resolved 1,519,949
- unsupported 300,828
- ambiguous 213,866
- unresolved 168,055（约 7.6%）
- symbols 405,479

最近一轮 extractor 20→21（同语料、MIG 不变）只增加、不删除 identity：
symbols +104（全部是之前漏掉的真实 field，如 `ifcq_disc_slots`、`ip6_un1`、
`itk_settable_self`、`bpfp_header`），locations +104；refs -100、
resolved +13、unresolved -115。详见
`docs/data/extractor-diff-20-21.json`。

历史对照：extractor 18（`gen-1797326800776`）→19：

- refs +1,041、symbols -649；resolved +935、ambiguous -917、unresolved
  +1,023、unsupported 不变。
- 减少的 symbols 主要是 class body 里 `struct Inner;` 同时被 field query
  生成的重复 Field symbol；现在只保留真实 tag identity。
- scope 修正把 namespace/function 内的 nested tag 正确标记为 local，
  不再跨 sibling function/include 借候选，因此部分引用从 ambiguous 变成
  unresolved。classes 的 forward/definition 现在合并为同一 identity。

更早的 extractor 7 对比已被本次分类变更刷新，不再复用旧 delta。

已修掉的假 unresolved 来源：

- 编译器内置/预定义：`__func__`、`__builtin_*`、`__x86_64__` 等不再按名字
  提前排除；attribute 只把真实属性名（如 `always_inline`、`aligned`）标为
  `unsupported`，`aligned(ALIGNMENT)` 里的 `ALIGNMENT` 正常解析。
- primitive type 拼写仍按语法类型处理。
- Python 默认参数/类型参数现在建符号（`cmd_args`、`cmd_options` 等）

剩余 unresolved 主要不是 resolver bug，而是 snapshot 内没有定义：

- `T_*`：XNU 测试框架宏，测试 harness 头文件不在源码树
- `Z_*`：SDK `zalloc` 标志
- `CONFIG_*`：构建配置生成宏
- `stderr`/`fprintf`/`uint8_t`：libc/SDK 外部符号
- `OSPtr`/`test_bounded_ptr`：外部 C++ 类型
- 动态语言成员/属性

要真正解决需要引入 SDK/测试头文件或新增 `external/unindexed` 状态；不应该猜目标。

## 5. 建议优先级

P0（检索可用性）：

1. ~~Definition / Symbol / File Path 检索入口~~（已完成）
2. ~~搜索结果按目录+文件分组、精确命中高亮、intent-scoped 分页~~；总数/排序仍缺
3. ~~文件页目录元数据（大小/mtime）与可点击面包屑~~（已完成；#Lines/LOC 仍缺）

P1（语义与规模）：

4. 多项目跨项目搜索
5. SCIP/L2 导入，减少真实语义 unresolved
6. History/annotate（需要版本历史，不只是当前 snapshot）

P2：

7. 多项目共享进程/索引管理器，避免每项目一个 Rust 进程
8. 大语料分页/检索压测
