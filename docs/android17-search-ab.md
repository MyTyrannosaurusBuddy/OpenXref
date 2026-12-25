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
  - 运行工具 `tools/bench-android17-search-ab.py` SHA-256
    `07f63ca30df7cb61c30c1ee06ef7f055d8f916b9bba9c7ef325573c4a3f4a0b4`。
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
  --expect-candidate-sha256 <candidate-binary-sha256>
```

## 限制

- 仅单机 warm loopback、单进程顺序单读、3 组 bounded repeats；无冷缓存、
  并发/混合读、全树/Soong、部署或生产 SLO 结论；不公开/不要求 reviewer
  访问私有查询与真值。
- 仅复用 #164 冻结 workload 的两个 search class 与 file_window 对照，
  不代表其他 query/规模/机器；不修改查询规划、限额、索引格式、并发参数
  或生产策略，不扩大授权环境。
- 公开报告不含私有 repo/revision/query/path/source/URL/IP/raw response/
  raw error/环境坐标；私有 evidence 仅保留在授权环境本地，不入 Git。
