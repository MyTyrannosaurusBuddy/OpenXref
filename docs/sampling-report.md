# M2 真实仓库抽样报告

日期：2026-12。开发机：Intel Core Ultra 7 255H（16 核），32GB，Windows。
索引格式：v5（`INDEX_FORMAT=5`）。

## 1. 语料

| 语言 | 仓库 | URL | commit |
|---|---|---|---|
| C | Redis | https://github.com/redis/redis | `b5e642e03d7bc1206ebecdf1d911e8108cf58e3a` |
| C++ | LevelDB | https://github.com/google/leveldb | `29465588d3dfdc80fba5e198037582b8fdb5dd60` |
| Java | Apache commons-lang | https://github.com/apache/commons-lang | `30975d5750c33b38b6bf19d7c2d129360416fff5` |
| Python | Redis 仓库内的 Python 脚本 | 同上 Redis | `b5e642e03d7bc1206ebecdf1d911e8108cf58e3a` |

纳入范围：索引器收下的全部文件，按扩展名判定语言（`.c`/`.h` → C，
`.cc`/`.cpp` 等 → C++，`.java` → Java，`.py` → Python）。

## 2. 抽样协议

- 总体：该语言在索引中的**全部 refs**（含 `unsupported`，不过滤）。
- 固定种子 42，抽 `N = min(20, 总体)`。
- **样本内全部 `resolved` 都做人工核对**（打开引用行与目标行）；`ambiguous` /
  `unresolved` / `unsupported` 只报分布。
- 目标位置使用与 xref 相同的排序（definition → declaration → id），脚本输出 role。
- 不计算跨语言总正确率：样本量与覆盖度不同，合并会掩盖差异。

## 3. 四态分布

| 语言 | refs | resolved | ambiguous | unresolved | unsupported |
|---|---|---|---|---|---|
| C | 526,229 | 380,383 (72.3%) | 42,789 (8.1%) | 31,988 (6.1%) | 71,069 (13.5%) |
| C++ | 31,551 | 19,357 (61.4%) | 3,853 (12.2%) | 3,252 (10.3%) | 5,089 (16.1%) |
| Java | 284,328 | 96,978 (34.1%) | 80,164 (28.2%) | 95,725 (33.7%) | 11,461 (4.0%) |
| Python | 11,143 | 5,174 (46.4%) | 2,368 (21.3%) | 864 (7.8%) | 2,737 (24.6%) |

## 4. 样本内 resolved 的人工核对

| 语言 | 样本 | 样本内 resolved | 正确 | 错误 |
|---|---|---|---|---|
| C | 20 | 13 | 12 | 1 |
| C++ | 20 | 10 | 9 | 1 |
| Java | 20 | 4 | 4 | 0 |
| Python | 20 | 6 | 5 | 1 |

具体错误：

| 语言 | 引用 | 错误目标 | 原因 |
|---|---|---|---|
| C | `deps/jemalloc/src/jemalloc.c:3220` `dopts` | `je_aligned_alloc` 的局部变量（2800） | 引用实际位于 `je_memalign`；函数定义的 enclosing 被识别成宏 `JEMALLOC_ATTR`，作用域证据失效后按距离选了局部 |
| C++ | `helpers/memenv/memenv.cc:244` `Status` | `Status::Status` 构造函数（status.h:103） | 类型名引用按同名候选排序，构造函数与类同 scope，且距离更近 |
| Python | `modules/vector-sets/tests/node_update.py:53` `i` | `filter_int.py:150` 的循环变量 | 跨文件同名局部变量；不同文件的局部作用域不在同一证据域内，按距离选择 |

其余 resolved 样本（如 `ctx`、`container_t`、`value`、`TEST_END`、`kValueSize`、`Log`、
`GetRestartPoint`、`getJavaClassPath`、`in_both`、`item`、`generate_random_vector`）
目标正确。

## 5. 开放问题（未修复，持续跟踪）

1. C++ 类型名 → 同 scope 构造函数。
2. 跨函数/跨文件同名局部变量按距离选择（C、Python 已复现；Java 本次样本未复现，
   但机制相同，风险未关闭）。
3. 宏包裹的函数定义使 enclosing 识别失败（C 的 `JEMALLOC_ATTR`）。

这些说明 L1 仍会产生错误的 `resolved`，本报告不代表已修复。

## 6. 后续回归验证（不改原始观察）

原始抽样结论保存不变；以下是之后针对具体错误补的 captured fixture 回归，**不代表对原 LevelDB/Redis/commons-lang 仓库重新抽样**：

- C++ 类型名→构造函数：同文件与 include 两条路径的 fixture 均断言解析到类型。
- `.h` 的 C/C++ 判定：内容嗅探有 UTF-8 边界测试，但仍为启发式。
- 跨函数/跨文件同名局部：`is_local` + named-scope 相等约束；同文件、reachable import 两个负例，同函数局部/参数/module 级正例。
- 宏包裹定义：captured ATTR/匿名-name fixtures 已修复；匿名 identity 只隔离作用域，不恢复真实函数名；宏不展开、条件编译不建模；原 Redis 样本未重新运行。
- 仍 open：普通 block 作用域；Python 闭包/global/nonlocal。

## 7. 已知限制

- 只核对了样本内 resolved；其他状态未逐条判定。
- Python 遮蔽语义只覆盖“局部/参数作用域唯一”的情形；闭包、global/nonlocal、
  条件/动态 rebinding 未覆盖。
- 其他语言的匿名块作用域未覆盖。
- 这是中型开源仓库的抽样，不是 AOSP 规模验证，不能外推。

