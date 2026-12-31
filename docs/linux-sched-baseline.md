# Linux v6.12 scheduler/PELT/schedutil 导航质量基线（#32）

脚本：`tools/bench-linux-sched.py`；回归测试：`tools/test_linux_sched_baseline.py`。
本次固定归档：`docs/data/linux-v6.12-sched.manifest.json` 和
`docs/data/linux-v6.12-sched.results.json`。这是 23 个人工核对点位的**小型
真实语料基线**，不是准确率报表，也不是 AOSP/全量内核/10k/100k 的替代测量。

## 固定语料与边界

- 上游：`torvalds/linux` tag `v6.12`（annotated tag 对象
  `06090c9b622a7e1f797e775db4c035e0d779b76e`，解引用实际 commit
  `adc218676eef25575469234709c2d87185ca223a`）。
- 切片：仅 `kernel/sched/` 下 7 个文件，共 801,013 字节；逐文件 SHA-256 和
  Git blob SHA-1 见归档 manifest，合并语料 digest 为
  `fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06`。
- 边界：不是可编译内核树；`kernel/sched` 之外的很多头文件/类型定义不在语料
  中，include/类型信息天然不完整。没有 SCIP/语义索引（`origins` 只有 `l1`）。

| 文件 | 字节 |
|---|---:|
| `kernel/sched/core.c` | 278,224 |
| `kernel/sched/cpufreq_schedutil.c` | 25,219 |
| `kernel/sched/fair.c` | 373,040 |
| `kernel/sched/pelt.c` | 13,254 |
| `kernel/sched/pelt.h` | 6,163 |
| `kernel/sched/sched-pelt.h` | 616 |
| `kernel/sched/sched.h` | 104,497 |

## OpenXref build/index identity

- binary：`a7c4c419642ba269cea89cf2ae4aa0c219fc2698`（`dirty=false`），
  version `0.1.0`，index format 21，extractor 42，facts schema 2；binary
  SHA-256 `729640d8f62eeae4c65ae71ef326175f69622cf3d875fbba0730ccfc5798d33f`。
  这是 commit `a7c4c4...` 的干净 release 构建。
- index：7/7 文件 parsed，0 skipped；snapshot/generation
  `gen-1797415443409`；symbols 5,162；refs 26,305（其中
  resolved 15,821 / ambiguous 337 / unresolved 5,815，**仅作索引诊断，不是
  准确率**）；includes 184；facts 0 hit / 7 miss；index 用时约 1,082 ms。
- 语言与覆盖：`c` 6 文件、`c++` 1 文件（本快照把 `kernel/sched/sched.h`
  归为 `c++`）；`coverage.uncovered_snapshot_files=7`、`by_origin=[]`、
  `active_origin=null`，即全部文件只有 L1 启发式证据，没有 import/SCIP
  origin。

## 人工核对 golden 与实测

坐标：行号为 1-based；字节范围是 `[start_byte, end_byte)`；归档里同时记录
0-based `line0`/UTF-16 `start_character`/`end_character`。全部查询走实际启动的
`xref serve` 公开 HTTP v1 端点（`/api/v1/xref/spans`、`/api/v1/xref`、
`/api/v1/symbols`、`/api/v1/refs`、`/api/v1/stats`），并带 `snapshot_id` pin。

### `update_load_avg` → `__update_load_avg_se`

| 路径:行 | 字节范围 | 符号 / 期望角色 | 人工核对位置与分支 | 实测 |
|---|---|---|---|---|
| `fair.c:4824` | `[133789,133804)` | `update_load_avg` / definition | `CONFIG_SMP` `#ifdef` 分支定义 | 命中；resolved，target 自身 |
| `fair.c:4834` | `[134147,134167)` | `__update_load_avg_se` / direct_call | 在 `update_load_avg` 内，`if (se->avg.last_update_time && !(flags & SKIP_AGE_LOAD))` | span resolved、refs kind=call；但 xref 只到 `pelt.h:5` declaration，**verdict=incomplete_declaration_only** |
| `pelt.c:306` | `[8663,8683)` | `__update_load_avg_se` / definition | 无条件定义 | 命中；resolved，target 自身 |
| `pelt.h:5` | `[115,135)` | `__update_load_avg_se` / declaration | 头文件 `#ifdef CONFIG_SMP` 块内原型 | 命中；resolved，target 自身 |
| `fair.c:5235` | `[146138,146153)` | `update_load_avg` / definition | `#else /* !CONFIG_SMP */` 重复定义 | 命中自身；但造成条件分支重名 |
| `fair.c:5404` | `[150951,150966)` | `update_load_avg` / direct_call | `enqueue_entity` 中 `UPDATE_TG \| DO_ATTACH` 调用 | **ambiguous**：2 候选，非 SMP 定义 rank 0，期望的 `fair.c:4824` 在 rank 1 |

### 迁核 attach/detach 调用位置及分支

| 路径:行 | 字节范围 | 符号 / 期望角色 | 人工核对位置与分支 | 实测 |
|---|---|---|---|---|
| `fair.c:9456` | `[261278,261289)` | `detach_task` / definition | 无条件定义 | 命中 |
| `fair.c:9481` | `[261912,261923)` | `detach_task` / direct_call | `detach_one_task` 循环内、`can_migrate_task` 之后（active balance 单任务） | 命中 `9456`；refs kind=call |
| `fair.c:9596` | `[264688,264699)` | `detach_task` / direct_call | `detach_tasks` 中 `switch (env->migration_type)` 之后，覆盖 `migrate_load/migrate_util/migrate_task/migrate_misfit` | 命中 `9456`；refs kind=call |
| `fair.c:9470` | `[261684,261699)` | `detach_one_task` / definition | 无条件定义 | 命中 |
| `fair.c:9501` | `[262449,262461)` | `detach_tasks` / definition | 无条件定义 | 命中 |
| `fair.c:9636` | `[265556,265567)` | `attach_task` / definition | 无条件定义 | 命中 |
| `fair.c:9655` | `[265972,265983)` | `attach_task` / direct_call | `attach_one_task` 内、`rq_lock`/`update_rq_clock` 之后（active balance） | 命中 `9636`；refs kind=call |
| `fair.c:9676` | `[266438,266449)` | `attach_task` / direct_call | `attach_tasks` 的 `while (!list_empty(tasks))` 循环 | 命中 `9636`；refs kind=call |
| `fair.c:9649` | `[265852,265867)` | `attach_one_task` / definition | 无条件定义 | 命中 |
| `fair.c:9663` | `[266122,266134)` | `attach_tasks` / definition | 无条件定义 | 命中 |
| `fair.c:11740` | `[324076,324088)` | `detach_tasks` / direct_call | `sched_balance_rq` 的 `more_balance` 循环，`busiest->nr_running > 1` | 命中 `9501`；refs kind=call |
| `fair.c:11753` | `[324434,324446)` | `attach_tasks` / direct_call | `sched_balance_rq` 中 `if (cur_ld_moved)`，紧接 `detach_tasks` | 命中 `9663`；refs kind=call |
| `fair.c:12043` | `[332666,332681)` | `detach_one_task` / direct_call | `active_load_balance_cpu_stop` 中 `if (likely(sd))` | 命中 `9470`；refs kind=call |
| `fair.c:12058` | `[332980,332995)` | `attach_one_task` / direct_call | `active_load_balance_cpu_stop` 中 `if (p)` | 命中 `9649`；refs kind=call |

### `sugov_update_single_freq` 定义、直接调用与函数指针赋值

| 路径:行 | 字节范围 | 符号 / 期望角色 | 人工核对位置与分支 | 实测 |
|---|---|---|---|---|
| `cpufreq_schedutil.c:391` | `[11439,11463)` | `sugov_update_single_freq` / definition | 无条件定义 | 命中 |
| `cpufreq_schedutil.c:445` | `[13217,13241)` | `sugov_update_single_freq` / direct_call | `sugov_update_single_perf` 中 `if (!arch_scale_freq_invariant())` fallback | 命中 `391`；refs kind=call |
| `cpufreq_schedutil.c:853` | `[23829,23853)` | `sugov_update_single_freq` / function_pointer_assignment | `sugov_start` 最后 `else`（非 shared、非 fast_switch+adjust_perf）；赋给局部 `uu`，line 861 传给 `cpufreq_add_update_util_hook` | 命中 `391`；**refs kind=reference（不是 call）** |

## 命中、漏报、不确定、不完整汇总

- golden 共 23 点：10 个 definition、1 个 declaration、11 个 direct call、1 个
  函数指针赋值。
- span 观测：23/23 找到；status 为 resolved 22、ambiguous 1，span 缺失 0。
  所有查询窗口 `complete=true`、`truncated=false`，匹配 span 的
  `incomplete=false`、`partial_reason=null`；所有 golden 相关 `/refs` 查询
  `complete=true`、`evidence_complete=true`。
- 导航判定：**命中 21、ambiguous 1、incomplete_declaration_only 1、miss 0**。
- **漏报/漏边**：golden span 没有漏掉；但 `__update_load_avg_se` 的定义身份
  `3727`（`pelt.c:306`）的 `/refs` 返回 0 条，`fair.c:4834` 的调用挂在声明身份
  `3759`（`pelt.h:5`）上；`/xref` 在该调用点返回的 target `definition=null`，
  所以“调用 → 定义”的边缺失，记为不完整而非命中定义。
- **不确定**：`fair.c:5404` 的 `update_load_avg` 调用为 ambiguous，2 个候选；
  两个定义身份 `2498`/`2564` 各自的 `/refs` 都有 16 条，全部 ambiguous（条件
  分支重名）。`fair.c:4834` 的 `__update_load_avg_se` 调用 span 本身是
  resolved，但只指向声明 identity，见上一条。
- **不完整覆盖**：7/7 文件无 import/SCIP origin（`by_origin=[]`），facts
  0 hit / 7 miss；语料只有 7 个文件，缺失内核其它头文件。索引的 15,821
  个 resolved ref 只是诊断统计，**不当作准确率**。
- **角色契约**：`/xref` 和 `/api/v1/xref/spans` 对 line 445 直接调用和 line 853
  赋值都只给 `role=reference`（span `kind=function`），不能在这两个端点区分；
  `/api/v1/refs` 的 `kind` 能区分：445 为 `call`，853 为 `reference`。赋值自身
  没有比 `reference` 更细的公开角色标签；基线没有把 853 冒充成调用边，也没有
  改核心。

## 限制与缺口

1. **声明/定义未合并**：本切片没有 SCIP，L1 启发式把 `pelt.h:5` 声明和
   `pelt.c:306` 定义保留为两个 symbol identity；调用点指向声明 identity，
   定义 identity 无 incoming refs。需要报告为缺口，不在本任务改核心。
2. **条件分支重复定义**：`fair.c` 在 `#ifdef CONFIG_SMP` 和 `#else` 各有一个
   `update_load_avg` 定义，二者都进入符号表，调用点因 2 候选变 ambiguous，
   且非 SMP 定义排 rank 0。API 不暴露人工表中的 branch 元数据，分支判断只存在
   于本 golden 清单。
3. **角色**：见上；`refs.kind` 可以区分 call/reference，但 `spans/xref` 仅
   `role=reference`，且没有专门的 `function_pointer_assignment` 角色。
4. **语料/语义覆盖**：全部 L1 heuristic，无有效 SCIP origin；缺头文件；
   未做宏展开/预处理分支求值；结果不能外推到完整内核、AOSP 或其他语言。
5. 未重跑已验收的 10k/100k，未做 1M/混合负载；未声称与 OpenGrok/Android Code
   Search 等价。

## 复跑命令

```bash
# 下载并校验固定的 7 个 Linux v6.12 文件（已有固定语料时省略 --fetch）
python3 tools/bench-linux-sched.py \
  --corpus ~/openxref-linux-sched \
  --fetch \
  --binary /path/to/xref \
  --out /tmp/linux-sched

# 归档/判定逻辑回归测试（不需要网络或大语料）
python3 tools/test_linux_sched_baseline.py -v
```

脚本会重新校验每个文件的大小、SHA-256、Git blob SHA-1，重建临时索引，启动
`xref serve`，对 23 个 golden 点位查询公开 API，并输出新的 `manifest.json`
和 `results.json`。`tools/test_linux_sched_baseline.py` 的 7 项测试校验固定清单、
分类逻辑和归档一致性；CI package job 同步运行该测试（不下载 Linux 源码）。

## 本次未验证

- 未验证完整 Linux v6.12、AOSP、多仓库、1M 文件或混合负载。
- 未验证 C++/Java SCIP 语义在这个切片上的表现（本切片只有 L1，无 SCIP）。
- 未验证跨文件声明/定义合并、条件分支剪枝、函数指针赋值专用角色这些核心
  能力（当前契约缺口，已如实记录，不在 #32 修改核心）。
