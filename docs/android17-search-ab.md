# Android17 固定三仓既有快照全文搜索 A/B 对照（#169）

本票在既有已授权的固定三仓 musl snapshot 上，只读复用同一 immutable
format22 artifact 与 #164 冻结单读 workload，比较公开 clean 基线
`85401c0` 与候选 `976ccb6` 的 `search_unique` / `search_no_hit` 单读延迟及
`file_window` 轻读对照。**不重新 capture/index、不访问其他目录或私有仓库、
不修改服务配置/资源限制/索引格式、不部署、不做混合读隔离或全树/SLO 验收。**

公开新增独立报告：`docs/data/android17-search-ab-169.results.json`
（schema `openxref-android17-search-ab-v1`）；未改写 #164/#166/#168 既有
归档或 `docs/data/search-latency-attribution-166.results.json` /
`docs/data/candidate-order-168.results.json`。

## 方法与边界

- **固定公开提交与二进制身份**（上报字段）：
  - baseline 代码 `85401c079bacf82361c4d5d51829add8220a500b`，
    xref 二进制 SHA-256
    `167209e5a7470edbffa07167c603e9f142e90ea37b278c02e652bc41be75c2a9`；
  - candidate 代码 `976ccb62ac535b090de52fb745c73feb6146327c`，
    xref 二进制 SHA-256
    `6d2bac34baad86c40e16d723c5e8810fc48d3383c4fe5a72dbb209f817eadd25`；
  - 两者均为 exact clean checkout（`dirty=false`、version `0.1.0`、
    index_format `22`）在 `x86_64-unknown-linux-musl` target 下执行
    `cargo build --release --locked --target x86_64-unknown-linux-musl -p xref-cli`
    构建的 static-pie ELF x86-64（无 `PT_INTERP`；未用历史 #164 reader
    或浮动 main 顶替）；
  - 原始 v1 报告由 `tools/bench-android17-search-ab.py` 旧版本生成，归档
    `tool_sha256=07f63ca30df7cb61c30c1ee06ef7f055d8f916b9bba9c7ef325573c4a3f4a0b4`；
    验收工具加固后当前 v2 脚本 SHA-256 为
    `f1e1c3dbd861dc80e7b57ae9f673130c9de15c5ca5dbb7946421b245baa55a4a`（`--verify-report` 强制 v1 报告匹配已归档旧摘要、v2 报告匹配当前脚本
    摘要，全零/任意摘要均拒绝）。原报告事件与结论未改写。
- **只读 artifact 与预检**：仅复用 #146 已授权既有 immutable artifact
  （公开聚合规模 `files=103,033 / symbols=2,866,954 / refs=19,139,032 /
  mounts=3`，format 22）及其冻结 workload；源 artifact 与两个独立
  loopback reader 临时只读副本在服务启动前分别计算相对路径+size+完整
  SHA-256 的 immutable 内容指纹（CURRENT、manifest、SQLite、WAL、内容
  pack、segments；沿用 #164 排除 transient shm 与 reader leases 的规则），
  要求两个 reader 副本都等于源 artifact；运行后复核源 artifact 前后不变、
  两个副本仍与源内容一致（`artifact_identity_unchanged=true`、
  `reader_matches_source_artifact=true`、`reader_copies_independent=true`）。
  两个独立 loopback server 使用非生产临时端口，使用原授权 root 只读打开
  同一固定 pin；`/api/v1/stats` 在两侧都核对上述公开聚合规模；运行结束
  停止 server，未触碰原服务/端口/配置。资源预检与只读副本操作在授权环境
  本地执行；公开报告不包含路径/pin/host/IP/URL。
- **冻结 workload 选择**：直接读取 #164 冻结私有配置（schema
  `openxref-musl-mixed-private-workload-v1`，未修改），只选择其中
  `2 search_unique + 1 search_no_hit + 6 file_window` 共 9 条匿名 class
  查询（其余 `file_symbols/refs_page/heavy` 不运行；不做混合读）；原始
  私有 query/oracle 只在授权环境本地使用。每个选中 query 的 oracle 仍为
  原冻结 raw-Git/semantic 真值，不被并发结果反推。
- **测量与计量边界**：1 个丢弃 warmup pass（每侧各运行 1 轮并丢弃），随后
  **3 个 measured repeat groups**；每 group 交错顺序固定为
  `AB / BA / AB`（`baseline,candidate` → `candidate,baseline` →
  `baseline,candidate`），每个 side/group 固定跑 `4 rounds × 9 queries =
  36` 个顺序单读请求，总 216 个 measured 请求；每 side/group 有 30s 绝对
  phase deadline，单请求 30s absolute deadline，超时/取消 typed
  `phase_timeout_incomplete` 且不输出通过报告。单次 wall 只包住 socket
  写、header/body 读取（JSON decode、work counter 提取、oracle/parity/
  聚合校验在计时结束之后）；报告同时给出单次事件 `duration_ms` 与
  聚合 p50/p95/p99/min/max（含 `sum_ms`，独立 verifier 从 events 逐项
  重算）。`search_unique`/`search_no_hit` 的 work counters
  `candidate_files/scanned_files/full_scan` 与 `complete/truncated` 仅作为
  响应数据用于 A/B parity/oracle 校验，不参与给搜索阶段归因的新计时器；
  失败响应记录实际已收到的 body bytes（部分读取/超时时不为凑数写 0，
  单测覆盖 500 body 5 bytes 与超时前收到 4 bytes 的精确计数）。
- **结果 parity 与正负 pin**：对每个 class/repeat/round/slot 配对
  baseline/candidate 完整响应 canonical digest（覆盖 hits/order/坐标/
  counters/complete/partial/`result_count`）并要求同一冻结 oracle 通过；
  公开报告只保留每事件 `oracle_ok` / `parity_ok`、counts/outcome/status/
  timings 与聚合布尔，不含路径、query、源码、坐标原文或响应原文。
  `file_window` 正向 pin 全部成功且 oracle/parity 通过；错误 pin 对两侧
  reader 都单次返回 `409 snapshot_mismatch`，无回落成功/自动 repin
  （`wrong_pin_typed_409=true`、`wrong_pin_no_fallback_success=true`）。
- **脱敏 allowlist**：公开 JSON 严格固定 key 集合与固定字符串/enum/整数/
  浮点/hex；`redaction.self_check_ok=true`，本次扫描 69 个私有标记 0 泄漏；
  代码侧禁止输出私有路径、pin、query/路径/源码、IP/URL、原始错误或环境
  坐标（仅匿名 class、聚合 counts、timings、公开代码/工具 SHA、CPU/RSS 与
  固定 limitations）。输出路径保护使用 `O_EXCL` 新文件、拒绝既有文件、
  保留设备名、leaf/dangling/祖先 symlink；本次报告由 harness 写入树外新
  文件后复制入仓。

## 授权环境实际结果（公开脱敏）

`docs/data/android17-search-ab-169.results.json` 由独立 verifier
（`--verify-report`）重新校验通过：`status=passed`、`fixture_kind=
authorized_existing_fixed_snapshot`、`measurement_valid=true`、
`parity_ok=true`、`controls_ok=true`（全部 controls 为 true，216 events
全部 `oracle_ok=true`/`parity_ok=true`，所有 success/partial/error 分类
计数自洽，聚合与 comparison 由 events 重算一致）。

| class | requests | baseline p50 / p95 / max (ms) | candidate p50 / p95 / max (ms) | p50 delta / ratio | outcomes | 备注 |
|---|---:|---:|---:|---:|---|---|
| `file_window` | 72 | 0.345 / 0.720 / 0.971 | 0.372 / 0.815 / 1.295 | +0.027 / 1.078261 | 72 success / 0 partial / 0 busy / 0 error | 轻读对照；work counters null |
| `search_no_hit` | 12 | 220.822 / 223.263 / 223.263 | 229.266 / 232.450 / 232.450 | +8.444 / 1.038239 | 12 success / 0 / 0 / 0 | candidate/scanned 均 8,184，full_scan=false；complete=true，truncated=false |
| `search_unique` | 24 | 234.507 / 250.349 / 251.695 | 245.938 / 252.660 / 262.802 | +11.431 / 1.048745 | 24 success / 0 / 0 / 0 | candidate/scanned 8,187–8,194，full_scan=false；24 hits，complete=true，truncated=false |

- `total_body_bytes`：baseline == candidate（`file_window` 34,704；
  `search_no_hit` 1,920；`search_unique` 10,956）；实际请求计数与状态分类
  见报告 `events` 与 `summary`。
- **CPU/RSS（/proc 采样，诊断值）**：baseline RSS start `244,972 KB` /
  peak `509,420 KB` / end `508,500 KB`，CPU ticks delta `908`；candidate
  RSS start `244,556 KB` / peak `507,016 KB` / end `506,244 KB`，CPU
  ticks delta `941`。未记录/公开磁盘/内存剩余字节或主机/路径坐标。
- **结论（按票面诚实闭环）**：`improvement_established=false`，
  `conclusion="no_search_class_p50_improved_measured"`。在本次固定三仓
  103,033 文件既有快照、固定 3 组 warm 交错单读测量中，两个目标 search
  class 的 candidate p50 均未下降（`search_unique` +11.431 ms / +4.9%，
  `search_no_hit` +8.444 ms / +3.8%，`file_window` +0.027 ms 属亚毫秒
  对照量级）；两侧 hits/order/坐标/计数/complete/partial 与冻结 oracle
  完全 parity，work counters 也相同（8,184–8,194 finite candidates，非
  full-scan）。因此**本票不建立在真实快照上已获得全文搜索单读收益的
  结论**，不追指定绝对毫秒，也不将单机 warm 结果外推为跨主机/生产
  SLO、Android17 全面/混合读结论或代码回归根因定论。既有响应内容与索引
  语义未改，未重新 capture/部署；后续若需归因或验证其他 workload 规格，
  应另票在既有授权边界内进行。

## 公开 Git A/B 小 fixture 实跑与负控

`tools/test_bench_android17_search_ab.py` 共 **6 tests**，在本地公开临时
Git A/B 两代 fixture 上真实启动 reader 并实跑：
- 读取/search/file_window 完整流程、build/artifact 身份、artifact 副本
  前后指纹、聚合 p50/p95/sum 与 comparison 重算、交错 `AB/BA/AB` 事件顺序、
  真两代内容差异与 cross-generation wrong pin 409；
- 负控：baseline/candidate 标签交换（仅 summary 交换或全量交换但破坏固定
  schedule）、结果差异（改 result_count/parity 或 digest 不同）、聚合/
  timing/body bytes/work counters/comparison/verdict/controls/resources/
  redaction/limitations/身份/status 篡改、缺失 binary/config/artifact
  typed 错误零输出、输出路径既有文件/leaf+dangling symlink/Windows 保留名
  拒绝、超时与失败 body bytes 实际值、静态 musl ELF 检查、隐私 sentinel
  不泄漏；
- 运行：

```bash
XREF_BIN=$PWD/target/release/xref python3 tools/test_bench_android17_search_ab.py -v
# 实际授权报告独立复核（只读公开 JSON，不读私有查询/真值）
python3 tools/bench-android17-search-ab.py \
  --verify-report docs/data/android17-search-ab-169.results.json
```

授权环境复跑命令（占位符为授权环境既有路径，不进入公仓）：

```bash
python3 tools/bench-android17-search-ab.py --fixture authorized \
  --baseline-binary <clean-musl-85401c0-xref> \
  --candidate-binary <clean-musl-976ccb6-xref> \
  --baseline-index <read-only-copy-1> \
  --candidate-index <read-only-copy-2> \
  --identity-index <existing-fixed-146-artifact> \
  --root <authorized-existing-source-root> \
  --snapshot <fixed-pin> \
  --config <private-frozen-workload-164.json> \
  --out <new-tree-external-public-report.json> \
  --private-out <new-private-evidence.json> \
  --work-dir <private-work-dir> \
  --expect-baseline-sha256 <baseline-binary-sha256> \
  --expect-candidate-sha256 <candidate-binary-sha256> \
  --baseline-provenance <baseline-build-provenance.json> \
  --candidate-provenance <candidate-build-provenance.json>
```

授权模式要求每个 side 的本地 build provenance JSON（不公开、留授权环境）：
schema `openxref-build-provenance-v1`，字段严格为 `schema/code_commit/version/
index_format/dirty/target/profile/cargo_locked/binary_sha256/rustc_version`；
`target` 必须为 `x86_64-unknown-linux-musl`、`profile=release`、
`cargo_locked=true`、clean exact commit/version/format/dirty 与 binary digest
匹配实际二进制；结合 ELF 检查（x86-64 static-pie、无 `PT_INTERP`、含 musl
marker、无 glibc markers）才置 `static_elf=true` / `musl_release=true`，
静态 glibc 二进制（即使无解释器）被拒绝。

## 验收工具加固（v2，follow-up）

按 #169 复核仅修验收漏洞，未调优、未重跑 capture、未改写原报告事件/结论，
公开结果文件 `docs/data/android17-search-ab-169.results.json` 保持 v1 原样，
并保留其原版本验证路径（legacy schema/tool digest + 新增 frozen class
约束）：

- **reader 独立性与三仓观测**：启动前规范化路径互异且非嵌套、拒绝 symlink
  目录/文件；对 source/baseline/candidate 三棵 immutable 树收集
  `(st_dev, st_ino)`，任一对共享底层硬链接即 typed
  `reader_shared_hardlink`；`reader_copies_independent` /
  `reader_copies_realpath_distinct` / `reader_no_shared_hardlinks` 为观测布尔
  而非常量。`mounts` 不再硬编码：读取固定 generation 的真实
  `manifest.json` 的 `workspace_repositories.repositories` 与
  `selection.selected_mounts`（长度必须一致且非空），并与冻结 workload 的
  `mount_aliases` 数量核对；`/api/v1/health` 校验固定 pin，
  `/api/v1/stats` 校验 `snapshot_id==pin`、`build.commit/version/
  index_format/dirty` 等于 clean exact reader 二进制身份、scale 与 manifest
  和 #146 公开 scale 一致；任何不一致 typed blocker 不输出报告。
- **static ELF vs musl release**：`inspect_elf_binary` 区分
  `static_elf`（x86-64 ELF 无 PT_INTERP）与 `musl_release`（另有 musl
  marker、无 glibc markers，并且 exact clean commit + `x86_64-unknown-
  linux-musl`/`release`/`cargo_locked` provenance + 实际 binary SHA-256
  全部匹配）。v2 authorized 报告要求两侧 `static_elf=true` 且
  `musl_release=true`；确定性测试用 static-gnu ELF（`GLIBC_*`/glibc markers）
  拒绝，且本地 WSL 实测 `gcc -static` glibc 程序 `static_elf=true` 但
  `glibc_markers=true, musl_marker=false` → `musl_release=false` 拒绝。
- **公开 verifier 假通过修复**：`tool_sha256` 绑定到已归档/当前脚本实际
  digest（v1=`07f63...` legacy，v2=当前脚本 LF-normalized sha256；全零/任意
  值拒绝）；并对冻结 workload 的事件直接校验：`search_unique` 必须
  `complete=true/truncated=false/outcome=success/result_count=1`、
  `search_no_hit` 同前且 `result_count=0`、两者
  `full_scan=false`、`candidate_files>0`、`scanned_files==candidate_files`、
  `file_window` `result_count>=1`；即使攻击者两侧同步篡改并重算
  summaries/comparisons/verdict，也会被事件级约束拒绝。公开摘要不独立重建
  私有响应 digest/真值，仅校验公开布尔/counts 与结构/聚合一致性，此边界如实
  记录。
- **输出/私有文件安全**：`output_guard` 在启动任何 reader 前拒绝公共/私有
  output 落在原 artifact/reader/source/授权 root/当前公开仓树（规范化路径
  检查），也拒绝 work-dir 落入这些树内，拒绝公共/私有 output 落入私有 work
  dir；私有 evidence 与 server log 用 `O_EXCL` + `0600` 创建（日志无 0644
  创建窗口）；`run_benchmark` 在最终 artifact identity 检查并通过后才写公共
  报告与私有 evidence，identity 失败零输出（单测覆盖）。
- **二次复审窄修**：默认临时 work-dir 在 `mkdtemp` 前检查实际临时父目录
  resolve 不在受保护树内（`TMPDIR` 指向原 artifact 时直接 typed 拒绝、零新
  目录/文件），创建后若实际落点落入受保护树则在 fail 前 `rmtree` 清理该目录
  （真正零残留）；显式 work-dir 逻辑保持；物理 reader 独立性检查包含任何已存在
  的 `index.sqlite-shm`（symlink/共享 `(dev,ino)` 硬链接拒绝），但内容指纹
  仍按 #164 规则排除 transient shm；v2 synthetic 报告也对 `search_unique`
  `result_count=1`、`search_no_hit` `result_count=0`、complete 成功 oracle
  直接校验（不套用 authorized 的非零 candidate/full_scan 限制），两侧同步
  伪造并重算 summaries/comparisons/verdict 仍拒绝。
- **现有授权 artifact/二进制的只读复核（不重跑 benchmark）**：对既有
  source artifact、既有两 reader 副本和 clean exact musl 二进制执行新
  preflight：两阶段 immutable 指纹一致；三棵树 realpath 互异/非嵌套、
  `(dev, ino)` 交集为 0（无硬链接共享）；manifest
  `workspace_repositories.repositories=3`、`selected_mounts=3` 与冻结
  workload `mount_aliases=3` 一致（观测值而非常量）；两 reader
  `/api/v1/health` pin 匹配、`/api/v1/stats` 的 `snapshot_id`、build
  commit/version/format/dirty 与 exact clean 二进制一致，scale
  103,033/2,866,954/19,139,032 且 mounts 来自 manifest=3；两二进制
  `static_elf=true, musl_release=true` 且 binary SHA-256/commit/provenance
  匹配。此复核不写原 artifact、不重写 v1 公开报告。
- **负控/复跑**：`tools/test_bench_android17_search_ab.py` 增至 **10 tests**，
  覆盖 v1 归档通过 + tool digest 绑定 + 两侧同步篡改 result_count/
  scanned_files 后重算 summaries/comparisons 仍拒绝、reader 同目录/嵌套/
  symlink/硬链接拒绝、manifest mounts 观测/错配、stats pin/build/scale
  错配拒绝、protected output/workdir 拒绝、私有 0600、static-gnu 拒绝、
  provenance 篡改/缺失拒绝、identity 失败零输出、确定性 RSS 约束负控（不依赖
  平台随机采样）及公开 synthetic fixture 全流程。本机 Windows
  `XREF_BIN=<clean 976ccb6 xref> python tools/test_bench_android17_search_ab.py -v`
  → **10 tests OK**；WSL Linux 同二进制 → **10 tests OK**；旧归档
  `--verify-report docs/data/android17-search-ab-169.results.json` 仍
  `ok=true`（legacy v1 path）。

## 限制

- 仅单机 warm loopback、单进程顺序单读、3 组 bounded repeats；无冷缓存、
  并发/混合读、全树/Soong、部署或生产 SLO 结论；不公开/不要求 reviewer
  访问私有查询与真值。
- 仅复用 #164 冻结 workload 的两个 search class 与 file_window 对照，
  不代表其他 query/规模/机器；不修改查询规划、限额、索引格式、并发参数
  或生产策略，不扩大授权环境。
- 公开报告不含私有 repo/revision/query/path/source/URL/IP/raw response/
  raw error/环境坐标；私有 evidence 仅保留在授权环境本地，不入 Git。
