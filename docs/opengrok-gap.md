# OpenXref vs OpenGrok（XNU）差距记录

对比时间：2026-12-12。基线：

- OpenGrok：`https://competitor-opengrok.x-ringtek1.com/source/`，项目 `xnu`
- OpenXref：`https://competitor-opengrok.x-ringtek1.com/openxref/xnu/`
- OpenXref 索引：`gen-1797004798227`，format 18

## 1. 项目模型（已完成对齐）

OpenGrok：

- `/source/` 项目列表
- `/source/xref/<project>/` 项目入口

OpenXref 现在：

- `/openxref/` 项目列表，逐个拉取 `/api/v1/stats` 展示文件/符号/refs
- `/openxref/xnu/` xnu 项目入口
- `/openxref/xnu/api/v1/...` 项目 API
- 旧 `/openxref/?path=...` / `?q=...` 302 到第一个项目
- Tomcat `ProxyServlet` 按第一段路径路由：
  `-Dopenxref.projects="xnu=http://127.0.0.1:7891;other=http://127.0.0.1:7892"`
- 每个项目仍是一个独立 Rust 进程 + 独立索引 + 独立 web bundle
  （web 构建 `OPENXREF_BASE=/openxref/<project>/`）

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
| 结果分组 | 按目录 + 文件 | 全文结果已按目录 + 文件 |
| 行级摘要 | 有，带上下文省略 | 有原始行文本，已高亮命中词 |
| 命中高亮 | 有 | 有（简单词/短语；复杂正则不保证） |
| 总数 | 显示 `Results 1–25 of 750` | 只显示“已显示 N / more available”，没有总数 |
| 分页 | 25/页，页码 | 100/页，`Load more` |
| 排序 | relevance / last modified / path | 固定内部顺序 |
| 搜索范围 | 多 project | 单 project |

OpenGrok `full=panic` 实测：750 条，25/页，按目录/文件分组，带 snippet。
OpenXref `q=panic` 实测：100/页，可 `Load more`，但没有总数、目录分组、高亮和排序。

## 3. 文件/展示差距

| 能力 | OpenGrok | OpenXref 当前 |
|---|---|---|
| 目录浏览 | 名称/日期/大小/#Lines/LOC | 左侧树，只有名称 |
| 文件面包屑 | 有 | 仅 filebar 路径文本 |
| 行号/行链接 | 有 | 有 |
| 符号点击/xref | 有 | 有 |
| 引用/定义面板 | 有 | 有，含 refs/definitions |
| History | 有 | 无 |
| Annotate/blame | 有 | 无 |
| 文件元数据 | 日期、大小、行数、LOC | 只显示行范围 |
| 编码/二进制 | 多种编码、二进制处理 | `utf-8-lossy` 文本 |
| 主题/阅读体验 | 经典 OpenGrok 表格 | CodeMirror 浅色、固定 xref 面板 |

## 4. XNU 索引质量

当前索引是 L1（tree-sitter）单一 origin：

- resolved 1,463,728
- unsupported 290,934
- ambiguous 211,259
- unresolved 165,186（约 7.7%）

最近已修掉约 12,660 个假 unresolved：

- 编译器内置/预定义/属性：`__func__`、`__builtin_*`、`__x86_64__`、
  `always_inline`、`attribute_*`、primitive type 拼写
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
2. ~~搜索结果按目录+文件分组、命中高亮~~；总数/排序仍缺
3. 文件页目录元数据（#Lines/LOC/大小）与面包屑

P1（语义与规模）：

4. 多项目跨项目搜索
5. SCIP/L2 导入，减少真实语义 unresolved
6. History/annotate（需要版本历史，不只是当前 snapshot）

P2：

7. 多项目共享进程/索引管理器，避免每项目一个 Rust 进程
8. 大语料分页/检索压测
