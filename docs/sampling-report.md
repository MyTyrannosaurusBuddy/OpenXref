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
抽样总体 = 该语言全部 refs（含 unsupported），固定种子 42，N = min(20, 总体)。

## 2. 四态分布

| 语言 | refs | resolved | ambiguous | unresolved | unsupported |
|---|---|---|---|---|---|
| C | 526,229 | 380,383 (72.3%) | 42,789 (8.1%) | 31,988 (6.1%) | 71,069 (13.5%) |
| C++ | 31,551 | 19,357 (61.4%) | 3,853 (12.2%) | 3,252 (10.3%) | 5,089 (16.1%) |
| Java | 284,328 | 96,978 (34.1%) | 80,164 (28.2%) | 95,725 (33.7%) | 11,461 (4.0%) |
| Python | 11,143 | 5,174 (46.4%) | 2,368 (21.3%) | 864 (7.8%) | 2,737 (24.6%) |

## 3. 人工核对（只核对 resolved，其他状态只报分布）

| 语言 | 核对数 | 正确 | 错误 | 可说明原因的错误 |
|---|---|---|---|---|
| C | 6 | 6 | 0 | — |
| C++ | 6 | 5 | 1 | `Status` 返回类型被解析到 `Status` 的构造函数而不是类本身：类型名引用目前只按同名候选排序，构造函数与类同 scope。 |
| Java | 5 | 4 | 1 | 同名局部变量（`i`）在多个方法里各自定义，跨文件同目录分数相同，选了最近的同名定义而非本方法的。enclosing 证据只匹配符号自身的 scope，跨方法时不足。 |
| Python | 6 | 5 | 1 | `i` 在一处解析到了另一个测试文件的同名循环变量。Python 方法作用域未区分模块/文件，多个同名局部变量并列时按距离选择。 |

**没有计算总正确率**：各语言样本量与覆盖度不同，合并一个数字会掩盖差异。
未核对的样本只说明状态分布，不代表正确性。

## 4. 已知限制

- 本次抽样只覆盖 `resolved` 的人工核对，`ambiguous/unresolved/unsupported` 未逐条判定。
- Python 的遮蔽语义只覆盖“局部/参数作用域唯一”的情形；闭包、global/nonlocal、
  条件/动态 rebinding 未覆盖。
- 其他语言的匿名块作用域未覆盖。
- 以上是 3 个工作日内的抽样，不是 AOSP 规模验证；不能从中外推。
