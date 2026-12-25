# Android17 固定三仓行表延迟构造成果 A/B 对照（#177）

本票只做一件事：在同一既有已授权 Android17 三仓 immutable format22
artifact 与同一组冻结的三条真实查询（`2 search_unique + 1 search_no_hit`）上，
同时用两种独立测量如实量化 #175“全文搜索行表延迟到命中收集再构造”的真实效果与
工作量，**不假定 wall 收益**：

1. **Loopback HTTP warm 单读 A/B**：复用 #169 方法，在两个独立只读
   `xref serve` reader（既有只读副本 + 既有授权 root + 固定 pin）上做
   `AB/BA/AB` 三组交错，每 query 每侧每组 3 次 measured repeat，共 54 个事件；
2. **独立 in-process probe 测量**：在 HTTP server 停止之后，对同一只读副本用
   immutable 只读 SQLite（`mode=ro&immutable=1`）分别运行 baseline #166
   `search_phase_probe` v2 与 candidate #175 `line_table_probe` v1，三组
   `AB/BA/AB` × 三条查询 × 每侧 3 measured runs（每次调用 `warmup=1`），
   共 54 个 probe 事件。

**不改生产 Rust、不做新算法、不扩大语料/授权范围、不重建 index/capture、
不部署、不修改既有服务/端口/配置/索引格式，也不改写 #164/#166/#168/#169/
#171/#175 既有脚本、归档或冻结报告。** HTTP wall 与 probe wall 分开记录、
分开汇总，绝不相减或混为一谈。

新增文件：
- `tools/bench-android17-line-table-ab.py`（可复现 harness、报告生成与离线 verifier）；
- `tools/test_bench_android17_line_table_ab.py`（真实公开 synthetic fixture、
  HTTP/probe/validator/输出保护/隐私/负控测试）；
- `docs/android17-line-table-ab.md`（本文档）；
- 授权环境实跑公开报告已归档为
  `docs/data/android17-line-table-ab-177.results.json`（schema
  `openxref-android17-line-table-ab-v1`，251,541 bytes，SHA-256
  `64cc58aa11cfff178d47ebc9677e6c2fb783e7d4d2d783ac8cb9ce58e57cef75`）；
  旧归档字节未改写。

## 固定输入与身份 / provenance

- **公开精确代码提交与真实二进制身份**：
  - baseline 代码 `27f9d019f19f4f19e4c65d229ce2e5752c94c0f5`：
    - clean locked static-musl release xref 二进制（`build-info` 要求
      `version=0.1.0`、`commit=27f9d0...`、`dirty=false`、`index_format=22`）；
    - 同提交构建的 baseline `search_phase_probe`（schema
      `openxref-search-phase-probe-v2`，version 2）。
  - candidate 代码 `c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3`（#175 生产优化
    精确提交）：
    - clean locked static-musl release xref 二进制（同 clean/version/format 要求）；
    - 同提交构建的 candidate `line_table_probe`（schema
      `openxref-line-table-probe-v1`，version 1）。
  - 四个实际二进制均独立检查 SHA-256（可选 `--expect-baseline-sha256` /
    `--expect-candidate-sha256` / `--expect-baseline-probe-sha256` /
    `--expect-candidate-probe-sha256` 显式绑定）与 ELF：
    xref 要求 x86-64 static ELF（无 `PT_INTERP`）、无 glibc markers、有
    musl marker；probe 按 #171 规则要求 static ELF、无 glibc markers 且至少
    一个 musl 专用 marker（`musl` / `libc_start_main_stage2` /
    `__libc_start_init`）。动态/glibc/static-gnu/dirty/错提交/错 schema 均
    typed 失败，不以历史 #164 reader 或浮动 main 顶替。
- **build provenance**（不公开，留授权环境）：
  - 每侧需提供 `openxref-build-provenance-v1` JSON（严格字段
    `schema/code_commit/version/index_format/dirty/target/profile/
    cargo_locked/binary_sha256/rustc_version`），要求
    `target=x86_64-unknown-linux-musl`、`profile=release`、
    `cargo_locked=true`、`dirty="false"`、`index_format=22`、clean exact
    commit/version，且 `binary_sha256` 等于该 side **实际 xref 二进制或实际
    probe 二进制之一的 SHA-256**（`--baseline-provenance` /
    `--candidate-provenance` 单文件即可匹配其中之一；也可额外用可选
    `--baseline-probe-provenance` / `--candidate-probe-provenance` 单独严格
    绑定 probe）。probe 运行时 JSON 还逐次回显 tool
    `version/commit/dirty/index_format`、`probe_binary_sha256`，必须与实际
    xref build-info、probe 文件摘要和 provenance 精确一致。
  - 运行前/后都复核四个二进制 SHA-256 未变；报告公开 identity 只含公开代码
    commit、版本、format、dirty=false、二进制/probe SHA-256、static/musl
    boolean、probe schema/version、provenance_verified boolean。
- **既有 immutable artifact 与冻结查询**：
  - `--identity-index` 源 artifact 与 `--baseline-index` / `--candidate-index`
    两个既有只读副本，均要求 `CURRENT == --snapshot` 且固定 generation
    `manifest.json` 的 `format=22`；从 manifest 实测公开聚合规模必须为
    `files=103,033 / symbols=2,866,954 / refs=19,139,032`，`mounts` 来自
    manifest 的真实 repository/selected_mounts 且等于冻结 workload 的
    3 个匿名 mount aliases（不硬编码掩盖观测值）。
  - `--config` 为既有 #164 冻结私有 workload（schema
    `openxref-musl-mixed-private-workload-v1`，未修改），只选其中
    `2 search_unique + 1 search_no_hit` 三条（其余 `file_window`/heavy
    不运行）；保留原 `q`/`limit`/case/filter/匹配语义（case/filter 等在原
    query 字符串内，不改写）。若 frozen query `params` 含 probe 无法表达的
    额外参数（除 `q`/`limit` 外）一律 typed `probe_unsupported_parameter`，
    不降级、不替换语义。`config.pin` 必须等于显式 `--snapshot`，否则
    typed `pin_mismatch`。
  - 私有 freeze oracle 只在授权环境本地校验：`search_unique` 校验恰好 1 个
    hit 的 `path`、0-based `start_line`、`text` UTF-8 SHA-256 与冻结
    oracle 一致；`search_no_hit` 要求空 hits；两者要求
    `complete=true/truncated=false/degraded=false/expected_outcome=success`。
  - `--reference-report` 必须提供冻结 #169 公开归档
    `docs/data/android17-search-ab-169.results.json`，要求文件字节 SHA-256
    精确等于
    `feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b`，
    经 #169 既有公开 validator 复核，并派生每 side/class/slot 参考计数
    （`candidate_files/scanned_files/full_scan/result_count/response_complete/
    response_truncated` 以及 per-slot `body_bytes` = `473/440/160`）逐事件
    核对 HTTP 与 probe 实测；任何不一致 typed 失败。HTTP success/partial
    事件必须 `body_bytes > 0`，authorized 还逐事件精确等于对应 #169 per-slot
    body bytes（473/440/160，当前 54/54 相符）。
  - `--probe-reference-report`（默认仓库公开归档
    `docs/data/android17-search-phase-attribution-171.results.json`；工具在
    授权环境树外执行时可显式传该冻结归档路径）要求冻结 #171 精确字节
    SHA-256
    `39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c`；
    从中提取每个匿名 `(class, slot)` 的共同不变量（10 个 counts：
    `candidate_files/scanned_files/content_read_files/content_read_bytes/
    files_matched/hits_returned/non_ascii_files/non_ascii_superset_applied/
    full_scan/truncated` 与 5 个 outcome：`complete/truncated/degraded/
    full_scan/hits_returned`；含 `8187/182478473`、`8194/188662931`、
    `8184/172897494`），逐 probe event 绝对绑定（不再只验证两侧对称或
    `content_read_bytes > 0`）；并与冻结 #169 per-slot 计数交叉一致。
    **可优化的 `line_table_builds`（legacy vs actual）与 wall/phase 时间明确
    分开，由各自规则/原始 events 重算，不当作公共不变量。**
- **只读保护、独立性与前后 identity**：
  - 源 artifact/两副本 realpath 互异、非嵌套、拒绝 symlink，immutable
    entries（含已存在 shm）不得共享 `(st_dev, st_ino)` 硬链接；
  - 启动任何 server/probe 前复核 source 与两副本 immutable content
    fingerprint 一致；source 严格全树指纹前后不变；两副本 immutable 全树
    指纹（排除已验的 transient `index.sqlite-shm` 与只读 reader lease
    `.reader-leases/**` 操作侧车）前后一致且等于 source；另外显式检查
    WAL/CURRENT 字节未变、副本严格全树差异仅限 `.reader-leases/**` 与
    `index.sqlite-shm`；probe 阶段（server 已停）两副本与 source 严格全树
    指纹前后完全一致（probe 必须真正 immutable 只读，不建 WAL/SHM/lease/
    CURRENT，不写索引树）。任何不一致 typed `artifact_identity_changed` 且
    零输出；
  - 资源预检不足 typed `resource_blocker`；授权模式要求 `--work-dir` 为
    既有树外私有目录（或由 harness 建 0700 临时目录并在结束时清理），
    拒绝落入受保护树；server log 与私有 evidence 用 `O_EXCL` + `0600`
    创建，公开报告 `0644`；`--out`/`--private-out` 仅允许树外新文件，拒绝
    既有文件、leaf/祖先 symlink（含 dangling）、Windows 保留名/尾点尾空格/
    冒号 stream/namespace 路径、缺失父目录与受保护树；身份/控制失败时不
    写任何公开或私有文件。

## 两种独立测量的固定 schedule 与统计口径

### 1) Loopback HTTP warm 只读 A/B

- 两个独立 loopback server 分别用 baseline/candidate xref 二进制在各自只读
  副本上以 `serve --bind 127.0.0.1 -p <临时端口> --snapshot <pin> --root
  <授权 root>` 启动；不碰现有服务/端口/配置。启动后校验
  `/api/v1/health` pin 与 `/api/v1/stats`：`snapshot_id==pin`、build
  commit/version/format/dirty 等于该侧 clean 二进制身份、scale 与固定聚合
  及 manifest 一致。
- 先对两侧各做 **1 个丢弃 warmup pass**（按 query_order 各 3 请求，失败则
  typed `warmup_failed`），随后 **3 个 measured groups**，固定交错
  `AB / BA / AB`（`baseline,candidate` → `candidate,baseline` →
  `baseline,candidate`）；每 group 每侧按固定匿名 query 顺序跑
  `3 条查询 × 3 个 measured repeat = 9` 个顺序单读请求，总 **54 个 measured
  HTTP 事件（每侧 27）**。
- 每次事件 wall_ns 只包住 socket 写 + HTTP header/body 读取（JSON decode、
  work counter 提取、oracle/parity 校验全部在计时结束之后）；保留
  `http_status/body_bytes/error_class/outcome/complete/truncated/result_count/
  counts(candidate_files,scanned_files,full_scan)/oracle_ok/parity_ok`。失败
  响应记录实际已收到的 body bytes（含部分读取/超时，不伪造为 0）；错误/
  partial 按实际分类计数，不隐藏。
- 原始有序响应逐事件校验：完整 payload/hit key allowlist、`snapshot_id==pin`、
  hits 顺序/path/byte/UTF-16 字段类型与非负/边界、text UTF-8 SHA-256 与冻结
  局部 oracle（`search_unique` 1 hit path/start_line/text_sha256；
  `search_no_hit` 空 hits）、`complete/truncated/result_count/candidate_files/
  scanned_files/full_scan` 与冻结参考/oracle 一致；配对 baseline/candidate
  除公共布尔/counts 外还要求完整响应 canonical digest 精确相等（覆盖 hits/
  order/坐标/bytes/UTF-16/counters/complete/partial），要求同一侧跨
  group/repeat 结果确定；任何差异 typed `result_parity_failed`。错误 pin 对
  两侧 reader 都单次返回 `409 snapshot_mismatch` 且无回落成功。

### 2) 独立 in-process probe 测量（不与 HTTP wall 混用）

- HTTP servers 停止后才启动 probe 阶段；对同一只读副本顺序执行 baseline
  `search_phase_probe` v2 与 candidate `line_table_probe` v1，每次进程
  `--warmup 1 --repeats 3`，单次 timeout 180s（有界不重试）。固定 **3 个
  AB/BA/AB groups × 每条查询每侧调用 1 次 probe**，共 **18 次调用 /
  54 个 measured runs（每侧 27）**；每事件记录 group/side/class/slot/
  repeat/sequence/wall_ns/normal_wall_ns/9 phase ns/phase_sum_ns/residual_ns/
  10 个语义 counts/outcome/line_table_work/oracle_ok/
  normal_instrumented_parity_ok/parity_ok。
- 每次 probe 输出必须严格匹配该侧 schema/key 集：baseline v2 不得出现
  `line_table_work`/`snapshot_load_ns`；candidate v1 必须含
  `snapshot_load_ns` 与 `line_table_work.line_table_builds`。校验 tool
  identity、实际 probe SHA-256、pin/query/limit/warmup/repeats/
  `measurement_order=normal_then_instrumented`、hits 全量 digest、每 run
  与 top-level outcome/counts/hits 数量一致、normal/instrumented parity
  （probe 自身 non-zero 终止且 harness 逐次校验 exit 0 + payload）、
  counts 非负/一致性、阶段顺序互不重叠且
  `phase_sum_ns == sum(9 phases)`、`residual_ns = wall_ns - phase_sum_ns`、
  `phase_sum_ns <= wall_ns + max(1000, wall_ns//1000)`。
- **行表构造工作量如实口径**：
  - baseline #166 probe v2 没有行表计数字段，不补造字段；baseline 旧代码在
    每个 content-read 候选上无条件构造一次行表，因此 harness 用 baseline
    实测 `content_read_files` 作为 `line_table_work.line_table_builds`，并
    明确 `source="legacy_unconditional_equals_content_read_files"`；
  - candidate #175 probe v1 使用实际 opt-in `line_table_builds`，要求 top 与
    每 run 相等、`line_table_builds == counts.files_matched`（进入收集的
    已验证文件数），`source="actual_opt_in_line_table_builds"`；
  - harness 校验 baseline legacy 定义、candidate 实际定义及逐配对
    `candidate builds <= baseline legacy builds`。不把候选字段套到 baseline，
    也不把阶段转移（`content_read_ns` 降低 → `hit_collect_ns` 升高）误报为
    wall 提升。
- probe 结果与 HTTP 分开校验 oracle：授权模式每 run 的 hits/path/start_line/
  text_sha256、counts、complete/truncated/degraded、冻结 #169 参考计数逐项
  核对；baseline/candidate 完整 hits digest + counts + outcome 精确 parity；
  错误 pin 对两侧 probe 都非零失败且不输出 probe JSON 报告。
- **归一化/重算口径**：
  - p50 使用精确整数中位数（偶数样本算术平均向下取整），p95 使用
    nearest-rank（`ceil(0.95*n)`，1-based）；
  - 每 side/class 汇总 `wall_ns/normal_wall_ns/residual_ns/phase_sum_ns`
    （p50/p95/min/max/sum）、9 个 phase p50/p95、observer overhead
    （`normal_p50_ns`、`instrumented_p50_ns`、`delta_p50_ns`、
    `ratio_p50`，由两套 wall 独立计算）、counts 数值 min/max/sum 与 flag
    true/false、outcome 计数、行表 builds min/max/sum；`by_group` 给出每
    group 同结构；
  - `comparison` 的 baseline/candidate p50/p95、delta（candidate-baseline）、
    ratio（candidate/baseline，baseline=0 时为 null，四舍五入 6 位）全部由
    两侧真实统计重算；`pair_deltas` 按匹配 `(group,slot,repeat)` 给出
    delta median/min/max 及正/负/零 pair 计数（含 by_group）；
  - `content_read_bytes` 明确为逻辑 mmap 捕获 content bytes，不是磁盘 I/O。

### Public 报告 schema 与离线 verifier

- schema `openxref-android17-line-table-ab-v1`（version 1），顶层严格 key：
  `schema/schema_version/tool/tool_sha256/kind/fixture_kind/status/baseline/
  candidate/environment/workload/http/probe/controls/verdict/redaction/
  limitations`；authorized 额外 `artifact/snapshot_aggregate`；synthetic
  额外 `fixture`。
- `http` 与 `probe` 各自只含 `events` 与 `summary`（含 `baseline/candidate/
  by_group/comparison/pair_deltas/parity`）；`events` 严格按 group→AB/BA/AB
  side→固定 query_order→repeat 顺序排列，sequence 0..53。`controls` 固定
  布尔集合（binary/probe identity、schema、normal parity、oracle、result
  parity、schedule、bounded、phase tolerance、wrong pin、probe immutable、
  artifact identity、reader matches source、line-table work、redaction）。
  `verdict` 明确 `measurement_valid/parity_ok/controls_ok`、HTTP 与 probe
  instrumented p50 改善布尔、`line_table_work_reduced_by_class`、
  `line_table_work_reduced` 和诚实结论 enum（`measurement_invalid` /
  `http_both_search_classes_p50_improved` / `http_one_search_class_p50_improved`
  / `http_no_search_class_p50_improved_measured`）。**status=passed 只要求
  测量有效/oracle/parity/controls 成立，不要求 wall p50 改善**；若 p50 未
  改善按实给出 negative result。
- 公开 JSON 逐层严格 allowlist + 枚举/类型/长度/hex 约束 + 禁止 key 扫描，
  不含任何私有 query/limit 文本、路径/root/pin/snapshot_id、source/snippet/
  坐标、raw response/log/error、URL/IP、私有 oracle/hits digest 或环境坐标；
  公开仅含匿名 class/slot/group、聚合 scale/counts、timing/delta/ratio、
  公开代码/工具/二进制/probe SHA-256、identity/oracle/parity boolean 与固定
  limitations。写入前做 forbidden-marker 脱敏自检；raw probe stdout/hits、
  私有 query/config/oracle/reference counts/pin/路径、可选 raw HTTP 响应只写
  入可选树外 `0600` 私有 evidence，绝不入公开报告/Git。
- **离线 verifier**：`--verify-report PATH` 接受当前脚本 LF-normalized 精确
  SHA-256（新生成报告；修复后脚本 SHA-256
  `2392b4b5cc1e9941c7fc3aae37984f292be537b61b86aa3fc739b204ee9b7dff`），
  并且**仅**对原始归档精确字节 SHA-256
  `64cc58aa11cfff178d47ebc9677e6c2fb783e7d4d2d783ac8cb9ce58e57cef75`
  + 其历史 `tool_sha256=9c7830e1...` 接受该旧 digest（`raw_bytes` 精确绑定，
  任何字节改动/无 raw bytes/全零或任意 hex 均拒绝；原始归档字节未改）。
  严格校验 schema/allowlist/identity（authorized 精确 27f9d01 / c00a5b5
  commits、静态 musl flags、provenance boolean、baseline v2/candidate v1
  probe schema；synthetic fixture 由公开 files/seed/ratio 独立重算
  manifest/bytes/non_ascii）、frozen scale `103033/2866954/19139032/mounts=3`、
  artifact/fixture 固定布尔；authorized 验证冻结 #169 归档文件 SHA-256 精确
  匹配、从公开 events 派生 per-slot 参考计数（含 `body_bytes`），并验证冻结
  #171 精确字节 SHA-256、派生 per-slot 10 counters + 5 outcome 绝对绑定到
  每条 HTTP/probe event（symmetric 篡改 + 重算 summary + 正确 expected SHA
  仍须 typed `report_consistency_violation`），probe 的 `line_table_builds`
  与 wall/phase 时间独立校验/重算；synthetic 独立从公开 raw Git blob fixture
  重建三条 oracle（HTTP 按 server limit+1 page 语义、probe 按 direct search
  语义）逐事件核对 counts/outcome/行表 builds；从原始 events 统一重算全部
  summary/p50/p95/pair delta/comparison/observer overhead/phase sum/residual/
  line-table comparison/verdict，任何总结或夸大比率（如把 ratio 改成
  0.00001）即使保持原 events 也会被 `report_consistency_violation` 拒绝；
  对称伪造 events + 重算 summary/verdict 也会被 frozen reference/raw Git
  oracle/事件约束拒绝。`--verify-report` 可同时传
  `--expect-baseline-sha256` / `--expect-candidate-sha256` /
  `--expect-baseline-probe-sha256` / `--expect-candidate-probe-sha256`
  离线再绑定实际二进制/probe 摘要；不匹配 typed 失败。fail closed，非零
  退出且不写任何文件。

## 公开 Git A/B 小 fixture 控制模式（synthetic）

`--fixture synthetic` 不读任何私有数据或授权 artifact，只用公开确定性 Git
fixture 实跑真实本地 clean exact binaries/probes：
- 固定种子 `177177`、non-ASCII ratio `0.25`、默认 12 文件（允许 6..60），
  含 3 个 non-ASCII 文件；先用 candidate xref 建临时 index generation A，
  启动一次 boot server 归一化 WAL 后复制出两个独立只读 reader 副本；
- 然后真实写入并提交 generation B（修改 unique 命中行 + 新增文件），再在
  同一 index 目录构建 B 使 `CURRENT` 推进到不同 pin B、旧代 A manifest 仍
  可读；随后复制 fixture-B 只读副本并启动临时校验 server；最后在 worktree
  留下未提交 dirty 修改与未跟踪 future-C 文件（`dirty_c_present=true`）；
- 三条公开查询覆盖：正常 unique 命中（case-insensitive，含非 ASCII
  superset 候选）、达到 limit 后仍有 miss 与进一步命中的 lookahead 截断语义
  （`q7` limit=1，HTTP `outcome=partial/complete=false/truncated=true`，
  probe direct search 同样 truncated）、以及 absent 零命中；独立 raw Git
  blob oracle 计算完整有序 hits/坐标/bytes/UTF-16/counts/outcome；
- 控制：错误 pin 对两侧 HTTP reader 与两侧 probe 均被拒绝；跨代
  A/B 响应内容确实不同且 cross-generation 错 pin 返回 409
  `snapshot_mismatch`；dirty/future-C 标记在 HTTP（A/B pin）和 baseline/
  candidate probe 中均 0 命中（不可见）；旧代 A 可读、CURRENT 不变；
  source index、repo（含 `.git/index`）、两副本 immutable 指纹前后一致，
  probe 阶段严格全树指纹不变；synthetic 报告 fixture 布尔与公开 manifest
  可独立重算。

`tools/test_bench_android17_line_table_ab.py` 覆盖：
- 真实 synthetic end-to-end（HTTP + probe 54+54 events、A/B/dirty-C/wrong
  pin、partial/post-limit 语义、normal/zero-hit 行表 0/1 对比、observer
  overhead、line-table comparison、privacy/private 0600/verifier CLI/显式
  expected SHA 绑定）；
- 输出保护（既有文件、leaf/dangling symlink、祖先 symlink、Windows
  保留设备名/尾点尾空格/冒号/namespace、受保护树/工作目录、`O_EXCL`）；
- HTTP 错误/partial/timeout 实际 body bytes（500 读 5 字节、超时前收到
  4 字节、部分成功、invalid JSON）；
- probe payload schema/identity/schema-swap/工具 identity/摘要/pin/参数/
  counts/outcome/phase tolerance/line_table_work 篡改拒绝；
- validator 允许列表/隐私/controls/verdict/比率/delta/p50/p95/observer
  overhead/pair delta/phase sum/residual 篡改拒绝，对称 events+summary 伪造
  拒绝，以及授权模式参考归档/身份/规模/行表/比率篡改拒绝、冻结 #169/#171
  归档字节严格绑定；对称把 18 条 no-hit probe `content_read_bytes=1`、或把
  54 条 success HTTP `body_bytes=0` 并重算 summary/verdict 必须 typed
  `report_consistency_violation`；旧归档 `tool_sha256=9c7830...` 仅对精确
  归档 bytes SHA `64cc58aa...` 接受，归档字节任何改动/任意 hex/无 raw bytes
  拒绝；授权 fresh 报告自检必须绑定显式 `--reference-report`（及可选
  `--probe-reference-report`）路径（不依赖脚本相对的仓库 `docs/data` 回退
  路径；回归测试在模拟回退路径缺失时仍要求显式正确路径通过、缺失显式路径
  typed `reference_report_missing`）；
- 授权 workload config 解析（2 unique + 1 no_hit、probe 不支持参数 typed
  limitation、oracle 校验）、provenance/ELF 标记校验、缺失输入/资源
  blocker/typed 错误零输出。

本地实跑（公开 synthetic，仅本机 Windows clean release
`dirty=false` 构建，非授权环境实际结果）：

```bash
XREF_BIN=<clean-xref> XREF_BASELINE_PROBE_BIN=<clean-search_phase_probe> \
XREF_CANDIDATE_PROBE_BIN=<clean-line_table_probe> \
python3 tools/test_bench_android17_line_table_ab.py -v
# 13 tests OK（约 26s，Windows release 二进制）
```

CI 的 `package` job 在构建 release `xref` 与两个 probe example 后，
以同一组 `XREF_BIN` / `XREF_BASELINE_PROBE_BIN` / `XREF_CANDIDATE_PROBE_BIN`
运行 `tools/test_bench_android17_line_table_ab.py -v`（只跑公开 synthetic 与
负控，不访问任何授权/私有数据）。

## 命令（授权占位符，路径/pin/query 不进入公仓）

```bash
# 公开 synthetic 控制（clean 本地 xref + baseline probe v2 + candidate probe v1）
python3 tools/bench-android17-line-table-ab.py --fixture synthetic \
  --baseline-binary <clean-xref> \
  --candidate-binary <clean-xref> \
  --baseline-probe <clean-search_phase_probe-v2> \
  --candidate-probe <clean-line_table_probe-v1> \
  --synthetic-size 12 \
  --out <new-tree-external-synthetic-report.json> \
  --private-out <new-tree-external-private-evidence.json>

# 授权环境单次测量（占位符为授权环境既有资源，不进入公仓）
python3 tools/bench-android17-line-table-ab.py --fixture authorized \
  --baseline-binary <clean-musl-27f9d01-xref> \
  --candidate-binary <clean-musl-c00a5b5-xref> \
  --baseline-probe <clean-musl-27f9d01-search_phase_probe-v2> \
  --candidate-probe <clean-musl-c00a5b5-line_table_probe-v1> \
  --baseline-index <existing-read-only-copy-1> \
  --candidate-index <existing-read-only-copy-2> \
  --identity-index <existing-immutable-source-artifact> \
  --root <authorized-existing-source-root> \
  --snapshot <fixed-pin> \
  --config <existing-frozen-164-private-config.json> \
  --reference-report docs/data/android17-search-ab-169.results.json \
  --probe-reference-report docs/data/android17-search-phase-attribution-171.results.json \
  --work-dir <existing-private-tree-external-work-dir> \
  --out <new-tree-external-public-report.json> \
  --private-out <new-tree-external-private-evidence.json> \
  --baseline-provenance <baseline-provenance.json> \
  --candidate-provenance <candidate-provenance.json> \
  --expect-baseline-sha256 <baseline-binary-sha256> \
  --expect-candidate-sha256 <candidate-binary-sha256> \
  --expect-baseline-probe-sha256 <baseline-probe-sha256> \
  --expect-candidate-probe-sha256 <candidate-probe-sha256>
# 可选额外单独绑定 probe provenance：
#   --baseline-probe-provenance <baseline-probe-provenance.json>
#   --candidate-probe-provenance <candidate-probe-provenance.json>

# 离线复核归档公开报告（可由 reviewer 独立执行，不读私有查询/真值）
python3 tools/bench-android17-line-table-ab.py \
  --verify-report docs/data/android17-line-table-ab-177.results.json \
  --expect-baseline-sha256 <baseline-binary-sha256> \
  --expect-candidate-sha256 <candidate-binary-sha256> \
  --expect-baseline-probe-sha256 <baseline-probe-sha256> \
  --expect-candidate-probe-sha256 <candidate-probe-sha256>
```

成功时 harness 不向 stdout 打印私有数据；失败时输出 typed JSON 错误
（`{"ok":false,"error":{"code":...}}`）并按类别非零退出（不回显路径/
query/pin/raw stderr）。授权模式由父会话实跑后将树外公开报告原字节复制
归档为 `docs/data/android17-line-table-ab-177.results.json`，不改旧归档。

## 授权环境实际结果

以下仅取自已脱敏并归档的公开报告
`docs/data/android17-line-table-ab-177.results.json`（SHA-256
`64cc58aa11cfff178d47ebc9677e6c2fb783e7d4d2d783ac8cb9ce58e57cef75`，
251,541 bytes）；不包含任何私有 query/path/pin/root/source/raw response/
log/私有 digest。

### 实跑身份与复核

- 归档报告内历史 `tool_sha256`：
  `9c7830e1e5b4032c651b57691c4b50aad361ec8dae80ec609a047076ff5579c7`
  （原始采集脚本版本；仅与归档报告精确字节 SHA `64cc58aa...` 绑定）。
- 修复后 verifier 脚本 `tools/bench-android17-line-table-ab.py` SHA-256：
  `2392b4b5cc1e9941c7fc3aae37984f292be537b61b86aa3fc739b204ee9b7dff`
  （新生成报告绑定当前脚本 digest；旧归档通过上述精确 raw bytes binding 复核）。
- 授权环境按上文占位符命令执行（四个 exact SHA 绑定 + 四个
  provenance 文件；只读复用既有 artifact/两副本/root 与冻结 workload/config/
  #169 参考归档，未重建 index/capture、未部署、未触碰现有服务/端口/配置）。
  harness 返回 `rc=0`，stdout 为空；公开报告 `0644`、私有 evidence `0600`
  （私有 evidence 仅留授权环境，未入仓、未复制进公仓）。
- baseline：commit `27f9d019f19f4f19e4c65d229ce2e5752c94c0f5`，xref SHA-256
  `06c404cc381881e0b59794551ca6d0865a072956e9e9bf8036f76e8f3672a7f3`，
  probe `search_phase_probe` v2 SHA-256
  `cc08e88d4799b22ab3dbda9d165f133a18c2bbc4c60b4349818e223b7b46c5f9`。
- candidate：commit `c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3`，xref SHA-256
  `7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67`，
  probe `line_table_probe` v1 SHA-256
  `db135e3a95abb7416aefdd9016ec2eec6b6cf0267546331a6f8aea87e58239f2`。
- 两侧 build-info 均为 version `0.1.0`、`dirty=false`、`index_format=22`；
  `static_elf=true`、`musl_release=true`、`probe_static_elf=true`、
  `probe_musl_release=true`、`provenance_verified=true`。
- 公开快照聚合规模：`files=103033`、`symbols=2866954`、`refs=19139032`、
  `mounts=3`；环境 Linux/x86_64、256 logical CPU。
- 所有 15 个 `controls`（binary/probe identity、schema、normal-instrumented
  parity、oracle、result parity、schedule、bounded、phase tolerance、wrong
  pin、probe immutable、artifact identity、reader matches source、
  line-table work、redaction）与全部 `artifact` 布尔均为 `true`；redaction
  自检检查 31 个私有 marker，`self_check_ok=true`；完整树/source/两副本
  前后指纹一致、WAL/CURRENT 未变、probe 只读不写索引树。
- HTTP 与 probe 各 **54 个 measured events**（3 groups `AB/BA/AB` × 3 查询
  （2 unique + 1 no_hit）× 每侧 3 repeats；每侧共 27 events/class 分布
  `search_unique=18`、`search_no_hit=9`），事件顺序、slot/group/repeat、
  oracle/parity 逐事件核对全部为 `true`。
- 离线复核命令：

```bash
python3 tools/bench-android17-line-table-ab.py \
  --verify-report docs/data/android17-line-table-ab-177.results.json \
  --expect-baseline-sha256 06c404cc381881e0b59794551ca6d0865a072956e9e9bf8036f76e8f3672a7f3 \
  --expect-candidate-sha256 7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67 \
  --expect-baseline-probe-sha256 cc08e88d4799b22ab3dbda9d165f133a18c2bbc4c60b4349818e223b7b46c5f9 \
  --expect-candidate-probe-sha256 db135e3a95abb7416aefdd9016ec2eec6b6cf0267546331a6f8aea87e58239f2
```

返回 `ok=true`、`schema=openxref-android17-line-table-ab-v1`、
`fixture_kind=authorized_existing_fixed_snapshot`、`status=passed`、
`http_events=54`、`probe_events=54`、`tool_sha256=9c7830e1...`（归档原历史
digest；精确 raw bytes SHA `64cc58aa...` 绑定）、
`baseline_commit=27f9d019...`、`candidate_commit=c00a5b51...`、
`identity_digests_bound=true`。修复后 verifier 已对同一原始归档字节复核
通过，并拒绝对称篡改 no-hit `content_read_bytes=1` 与 HTTP `body_bytes=0`。

### Loopback HTTP warm 单读 A/B 实际结果

所有 HTTP 响应 `outcome=success`、`complete=true`、`truncated=false`、
`error_class=none`，**error/partial/timeout/busy/invalid_json 全部为 0**；
`search_unique` 每侧 18 events / `result_count_total=18` / body 总字节 8,217，
`search_no_hit` 每侧 9 events / `result_count_total=0` / body 总字节 1,440；
两侧 A/B canonical response 与冻结局部 oracle 精确 parity。

| class | samples/侧 | baseline p50 | candidate p50 | delta p50 | ratio p50 | baseline p95 | candidate p95 | delta p95 | ratio p95 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `search_unique` | 18 | 244.768 ms | 101.756 ms | -143.011 ms | 0.415726 | 249.989 ms | 105.264 ms | -144.724 ms | 0.421077 |
| `search_no_hit` | 9 | 230.074 ms | 94.844 ms | -135.230 ms | 0.412232 | 231.662 ms | 96.974 ms | -134.688 ms | 0.418601 |

- 匿名 slot（各 9 events/侧，覆盖 3 group × 3 repeat）：

| class / slot | baseline p50（min–max） | candidate p50（min–max） |
|---|---|---|
| `search_unique` slot 0 | 240.785 ms（239.144–243.842） | 101.206 ms（99.829–103.904） |
| `search_unique` slot 1 | 247.404 ms（245.693–249.989） | 102.930 ms（100.969–105.264） |
| `search_no_hit` slot 0 | 230.074 ms（227.838–231.662） | 94.844 ms（94.265–96.974） |

- 每组 p50：

| group | `search_unique` baseline | `search_unique` candidate | `search_no_hit` baseline | `search_no_hit` candidate |
|---|---:|---:|---:|---:|
| 0 | 245.672 ms | 101.249 ms | 230.074 ms | 94.977 ms |
| 1 | 244.772 ms | 101.691 ms | 229.122 ms | 94.844 ms |
| 2 | 242.612 ms | 103.129 ms | 230.707 ms | 94.660 ms |

- 配对 pair delta（`candidate - baseline`，负值=更快）：
  - `search_unique` 18 pairs，全部 negative（`negative_pairs=18`，
    无 positive/zero），median `-143.304 ms`（min `-149.020`，max
    `-135.627 ms`）；
  - `search_no_hit` 9 pairs，全部 negative，median `-134.709 ms`
    （min `-136.684`，max `-132.070 ms`）。

### 独立 probe 实际结果（不与 HTTP wall 混用）

probe 阶段在 HTTP server 停止后按同一只读副本/immutable 只读 SQLite 执行；
baseline v2 无行表字段，legacy `line_table_builds` 如实取 baseline 实测
`content_read_files`（`legacy_unconditional_equals_content_read_files`）；
candidate v1 使用实际 opt-in `line_table_builds`
（`actual_opt_in_line_table_builds`）。所有 54 probe events
`oracle_ok=true`、`normal_instrumented_parity_ok=true`、`parity_ok=true`，
outcome 全为 `complete=true/truncated=false/degraded=false/full_scan=false`
（无 error/partial）。

| class | baseline instrumented p50/p95 | candidate instrumented p50/p95 | delta p50 / ratio | normal p50 baseline→candidate |
|---|---:|---:|---:|---:|
| `search_unique` | 285.618 / 294.349 ms | 148.855 / 158.636 ms | -136.764 ms / 0.521166 | 284.619→147.324 ms |
| `search_no_hit` | 267.515 / 273.201 ms | 141.690 / 145.521 ms | -125.825 ms / 0.529654 | 266.364→138.885 ms |

- probe pair delta（instrumented `wall_ns`，负值=更快）：
  `search_unique` 18 pairs 全部 negative，median `-137.516 ms`
  （min `-144.040`，max `-127.187 ms`）；`search_no_hit` 9 pairs 全部
  negative，median `-127.716 ms`（min `-130.993`，max `-121.849 ms`）。
  每组 instrumented p50：`search_unique` baseline `283.827/286.570/285.629 ms`
  vs candidate `147.686/151.152/148.369 ms`；`search_no_hit` baseline
  `269.785/267.515/266.066 ms` vs candidate `143.035/138.442/141.690 ms`。
- **行表构造工作量（probe 实际口径）**：
  - `search_unique`：baseline legacy p50 `8190`（min/max `8187/8194`，
    18 次 sum `147429`）→ candidate actual p50 `1`（18 次 sum `18`），
    delta p50 `-8189`，ratio `0.000122`，配对 18/18 negative；
  - `search_no_hit`：baseline legacy p50/min/max 均 `8184`（9 次 sum
    `73656`）→ candidate actual `0`（sum `0`），delta p50 `-8184`，
    ratio `0.0`，配对 9/9 negative。
- **observer overhead（独立 normal vs instrumented wall p50）**：
  `search_unique` baseline `284.619→285.618 ms`（delta `+1.000 ms`，
  ratio `1.003513`），candidate `147.324→148.855 ms`（delta `+1.531 ms`，
  ratio `1.010390`）；`search_no_hit` baseline `266.364→267.515 ms`
  （delta `+1.151 ms`，ratio `1.004320`），candidate `138.885→141.690 ms`
  （delta `+2.805 ms`，ratio `1.020196`）。
- **阶段 / residual**：phase sum 与 residual 逐事件满足 tolerance 控制；
  p50 `phase_sum/residual`：`search_unique` baseline
  `283.492/2.100 ms`、candidate `147.834/1.019 ms`；`search_no_hit`
  baseline `265.491/2.024 ms`、candidate `140.657/1.022 ms`。
  `search_unique` 的 `content_read_ns` p50 `264.287→128.659 ms`
  （delta `-135.628 ms`），`hit_collect_ns` `0.021→0.035 ms`
  （delta `+0.013 ms`），`verify_match_ns` `14.769→14.962 ms`
  （+0.193 ms）；`search_no_hit` 的 `content_read_ns` `247.237→122.111 ms`
  （-125.125 ms），`hit_collect_ns` 两侧均 `0`（ratio `null` 如实保留）。
  `content_read_bytes` 为逻辑 mmap 捕获 bytes，不推断物理磁盘 IO。
- **verdict**：`measurement_valid=true`、`parity_ok=true`、
  `controls_ok=true`、`line_table_work_reduced=true`（两 class 均 true）、
  `conclusion=http_both_search_classes_p50_improved`；HTTP 与 probe 的
  p50 改善布尔均为 true。该结果是在固定三仓 artifact、三条冻结查询、
  同机 warm 单读 3 组 schedule 下真实测得；工作量消除（先做完滚动/
  no-hit 不再构造行表）与 wall 下降同时观测到，但**仍不**外推为全
  Android17/Soong/冷缓存/并发/混合负载/生产 SLO，也不把 HTTP 与 probe
  wall 相减归因于某个阶段；如未来复跑未改善，仍按 `build_verdict` 如实
  输出 negative result。

## 限制与诚实 negative result 政策

- 仅单机 warm loopback / in-process 单读、3 组 bounded repeats；无冷缓存、
  并发/混合读、全树/Soong、部署或生产 SLO 结论；不推断物理磁盘 IO；
  不公开/不要求 reviewer 访问私有查询、真值或授权路径。
- 仅复用既有 #146/#164 固定三仓 artifact 与 2 unique + 1 no_hit 冻结查询，
  不代表其他 query/规模/机器；固定 schedule 不更换输入/查询语义。
- HTTP wall 与 probe wall 独立报告，不能相减归因为某阶段耗时；#175 将
  行表构造从 `content_read_ns` 移到 `hit_collect_ns`，phase 转移本身不等于
  total wall 提升。
- 不强制 p50 改善：若实测未改善，`verdict` 按实输出
  `http_no_search_class_p50_improved_measured` 等 negative result，仍可因
  工作量和测量有效性成立而 `status=passed`；工作量消除（no-hit/未 collect
  候选 constructions=0、collect 文件至多 1 次）与 wall 收益分开如实报告。
- baseline probe v2 无行表计数字段，legacy 值仅由实际 `content_read_files`
  按旧无条件语义推导并明确标注来源；不伪造 baseline/candidate 未提供字段。
- 本文档只对公开 synthetic 本地测试负责；授权环境真实结果以父会话归档的
  公开报告和离线 `--verify-report` 复核为准。
