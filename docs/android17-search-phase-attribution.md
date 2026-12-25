# Android17 固定三仓真实搜索单读阶段归因（#171）

本票只做一件事：复用 #166 已有 opt-in `search_phase_probe`
（schema `openxref-search-phase-probe-v2`）对 #146 既有 immutable
format22 Android17 三仓快照与 #164 冻结 workload 选出的 2 条
`search_unique`、1 条 `search_no_hit` 查询做 in-process 阶段归因，比较
exact clean 基线 `85401c079bacf82361c4d5d51829add8220a500b` 与候选
`976ccb62ac535b090de52fb745c73feb6146327c` 的 9 个 phase ns、语义工作
计数与 normal/metric wall。**不要求改善，不做优化实现、混合读、重新
capture/index、服务部署/配置/资源限制修改，也不修改任何生产 Rust 代码。**
公开新增独立脱敏报告（由父会话在授权环境实跑后写入树外新文件再归档），
另新增只由原公开报告 events 派生的 per-group matched deltas 报告
`docs/data/android17-search-phase-attribution-171.group-deltas.json`；均不改写
#164/#166/#168/#169 既有报告、归档或 harness，也不改写原 #171 归档报告 bytes。

## 方法与固定参数

- **可复现 harness**：`tools/bench-android17-search-phase.py`。
- **严格 verifier**：同一脚本 `--verify-report <path>` 调用
  `validate_public_report(report, require_passed=True)`，只接受当前 schema
  `openxref-android17-search-phase-attribution-v1`（version 1），不兼容旧
  schema；已归档的原 #171 报告通过精确历史 tool digest 兼容。
  `tool_sha256` 必须精确等于当前脚本 LF-normalized SHA-256；对已归档的
  authorized 原报告额外只接受精确历史 digest
  `60ed731249796029c8572a1e9e1cc70c4247476b269bf356f59d74a3903b220f`
  （不做前缀/大小写/namespace 宽松匹配；零值、未知值、改一位、大小写变化
  均拒绝，synthetic 报告也不接受该 legacy digest）；且 legacy digest 必须同时
  绑定精确原归档 `SOURCE_171_SHA256` 的实际文件字节（CLI 直接校验 raw bytes；
  validator 无 raw bytes 时严格校验原格式 canonical serialization 的 SHA-256），
  任何字段/格式改动保留旧 digest 的 payload 均被拒绝。
  - **离线 #169 绑定**：authorized 报告验收要求本地冻结 #169 归档文件
    `docs/data/android17-search-ab-169.results.json` 的 SHA-256 精确等于
    `feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b`，
    并直接读取该归档 events，按 side/class/slot 派生固定参考 counts
    （`search_unique` slot0 `8187`、slot1 `8194`、`search_no_hit` slot0
    `8184`，两侧一致）与 `full_scan=false` / `result_count` /
    `response_complete=true` / `response_truncated=false`，逐事件与 #171
    绝对计数核对；同时校验 probe read_files 语义：
    `candidate_files == scanned_files == content_read_files` 且等于 #169
    观测 counts、`content_read_bytes > 0`、`non_ascii_files == 8184`（由
    #169 所选搜索冻结观测派生）且 `non_ascii_superset_applied=true`。
    因此双侧对称/逐 slot/逐 side 的伪造即使重算 summaries/controls 也会被
    拒；synthetic 模式仍仅用独立 public fixture oracle，不依赖 #169 reference。
  - **派生 matched deltas 验收**：`--verify-group-deltas <path>` 调用
    `validate_group_deltas_report(derived)`，先核对原 #171 归档报告
    SHA-256 精确为 `39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c`
    且通过上述原报告验收、核对 #169 归档 SHA-256，再从原归档 54 events
    独立重算全部 per-group matched deltas 与绑定字段并逐项比对；任何数值、
    绑定 SHA、tool digest、allowlist 或固定文本篡改均拒绝。
- **两种模式**：
  - `synthetic`：公开确定性 Git 小 fixture（默认 12 文件、seed `171171`、
    non-ASCII ratio `0.25`，含 3 个 non-ASCII 文件与 Kelvin `U+212A` 标记），
    由 clean `xref index` 建临时 index，再用 clean probe 实跑同样的 2 条
    `search_unique` + 1 条 `search_no_hit`；完整 oracle 由 #166 既有 raw Git
    blob oracle（`build_oracle` / `validate_query_observation`）独立计算并校验
    命中、顺序、byte/UTF-16 坐标、计数、outcome 与每 repeat 不变量。
  - `authorized`：只读复用既有 immutable format22 三仓 artifact 与既有两个
    read-only copy（不新建 copy、不访问未授权目录/仓库、不重新 capture/index），
    读取 #164 冻结私有 workload（schema
    `openxref-musl-mixed-private-workload-v1`）。
- **授权 workload 校验**：
  - 固定公开标签必须严格等于 #169 authorized 标签
    （`musl-146-fixed-3mount-mixed-v1` / `pin-current` / `repo-a,repo-b,repo-c`）；
    `config.pin` 必须等于显式 `--snapshot`，否则 typed `pin_mismatch`。
  - 仅选择 `light_queries` 中 opcode 为 `search_unique` / `search_no_hit` 的
    查询，要求恰好 `2 search_unique + 1 search_no_hit`；按配置中相对顺序为
    每类分配匿名 slot（unique `0/1`，no_hit `0`），不排序、不换词、不改
    case/filter。公开 workload 只含匿名 `query_order` 与 class counts。
  - 按原样传递 `params["q"]` 字符串给 probe 查询语言、`limit=int(params["limit"])`
    （要求 1..=1000）；`params` 若含 `snapshot_id` 或 probe 不支持的额外参数
    （除 `q`/`limit` 外）一律 typed blocker（`config_invalid` /
    `probe_unsupported_parameter`），不自行降级或改语义。
  - 私有 oracle 映射（只在授权环境本地校验，不公开）：`search_unique` 要求
    恰好 `expected_hits=1` 个 hit，且 hit 的 `path`、`start_line`（0-based）
    与 `text` 的 UTF-8 SHA-256 严格等于 #164 冻结 oracle；`search_no_hit`
    要求 hits 为空；两者都要求 `complete=true`/`truncated=false`/
    `degraded=false`，并检查 authorized frozen 有限候选约束：
    `full_scan=false`、`candidate_files>0`、`scanned_files==candidate_files`、
    `search_unique` result_count=1 / `search_no_hit` result_count=0。
  - 必须提供 `--reference-report <#169 public report>`（缺失 typed
    `reference_report_missing`）。要求该文件 SHA-256 精确等于冻结 #169 归档
    `feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b`
    （否则 typed `reference_report_invalid`），再用 #169 既有
    `validate_public_report`（支持其归档 v1 legacy tool digest 与当前 v2 校验及
    冻结 class 约束）复核，并从该公开报告 events 推导每 side/class/slot 的
    `candidate_files/scanned_files/full_scan/result_count/response_complete/
    response_truncated`，逐次与 probe 实测计数核对（不一致 typed
    `reference_counts_mismatch`）；probe 实测还要求完整搜索
    `content_read_files == scanned_files == candidate_files == #169 counts`、
    `content_read_bytes > 0` 且 `non_ascii_superset_applied=true`。公开报告
    本身不含 reference 私有信息。
  - 必须为两侧提供 `openxref-build-provenance-v1` JSON（不公开、留授权环境），
    字段严格为 `schema/code_commit/version/index_format/dirty/target/profile/
    cargo_locked/binary_sha256/rustc_version`；要求 `target=x86_64-unknown-linux-musl`、
    `profile=release`、`cargo_locked=true`、`dirty="false"`、`index_format=22`、
    clean exact commit（baseline `85401c0...` / candidate `976ccb6...`）、
    version `0.1.0`、`binary_sha256` 等于实际 probe 二进制 SHA-256；
    可用 `--expect-baseline-probe-sha256` / `--expect-candidate-probe-sha256`
    显式再绑定。
- **probe 身份（无 `build-info` 子命令）**：
  - 运行前校验实际二进制 SHA-256、ELF 与 provenance；运行后逐次解析 probe
    JSON 的 `schema/schema_version/kind`、`tool`（version/commit/dirty/
    index_format）与 `probe_binary_sha256`，要求等于 clean exact 预期身份与
    实际执行文件摘要，且运行后 probe 文件摘要未变；schema v2、warmup=1、
    repeats=3、测量顺序 `normal_then_instrumented`、snapshot pin/query/limit
    回显全部严格匹配，任何不符/schema 错/非零退出/超时（180s 有界，不重试）
    都 fail closed 且不写报告。
  - **probe 专用 musl 标记规则**：两个真实 exact musl release
    static-pie probe 二进制**不包含**字面量 `musl`（不同于链接 libc crate
    symbols 的 xref CLI），因此不能直接套用 #169 的 `elf_musl_release_ok`。
    #171 不改 #169 已关闭脚本，而在本 harness 内实现：
    `static_elf`（x86-64 ELF、无 `PT_INTERP`，沿用 #169
    `inspect_elf_binary`）且**无 glibc markers**（`glibc` /
    `GNU C Library` / `libc.so.6`）且至少一个 musl 专用标记
    （`musl`、`libc_start_main_stage2`、`__libc_start_init`），再加 clean
    exact commit + musl/release/locked provenance + 实际 binary digest。
    静态 glibc/static-gnu 二进制（即使无解释器、带 glibc markers）被拒绝。
  - 运行中 probe 自身逐 warmup/measured run 比较 normal 与 instrumented
    的完整 `SearchOutcome`（hits/顺序/坐标/计数/flags），任何不等直接非零
    中止；harness 要求每次 probe exit 0 + schema/identity 校验通过才记
    `normal_instrumented_parity_ok=true`。
- **固定测量 schedule**：两侧每类匿名 slot 使用 `groups=3`、AB/BA/AB
  交错（`baseline,candidate` → `candidate,baseline` → `baseline,candidate`），
  每 group 每 side 每 slot 调用一次 probe（`--warmup 1 --repeats 3`），共
  **18 次 measured probe 调用 / 54 个 measured runs**（3 groups × 2 sides ×
  3 slots × 3 repeats），单次 probe 进程 timeout 180s；另执行一次只读
  wrong-pin 负控调用（使用同一个 baseline probe 与 copy，错误 snapshot 必须
  非零失败且不产生报告，不产生 measured run；不计入 54 runs）。synthetic
  mode 同样 18 次 measured 调用 / 54 runs。每组/每 side/每 slot 的
  counts/outcome 与 baseline/candidate 私有 hits digest 必须完全一致，否则
  typed `result_parity_failed`。
- **阶段与计时边界**：9 个 phase 来自 `search_with_phase_metrics`，顺序互不
  重叠：`regex_compile_ns`、`candidate_trigram_eval_ns`、
  `non_ascii_superset_ns`、`candidate_order_ns`、`candidate_filter_ns`、
  `content_read_ns`、`verify_match_ns`、`hit_collect_ns`、`final_sort_ns`。
  normal/metric wall 由 probe 同进程配对观测；`phase_sum_ns` 为 9 phase
  之和，`residual_ns = wall_ns - phase_sum_ns`，每 run 校验
  `phase_sum <= wall + max(1000, wall//1000)` ns。`content_read_bytes` 是
  **逻辑捕获 content-pack mmap 字节数，不是磁盘 I/O**。
- **与 #166/#168/#169 的边界**：
  - **#166 probe schema v2 没有 #168 新增的 candidate_order 专属 work 字段**
    （`candidate_order_full_scan_direct` / `candidate_order_rank_lookups` /
    `candidate_order_sorted_files` 等），因此本票两侧都不报告、不补造这些
    字段；排序差异只通过既有 9 phase 中的 `candidate_order_ns` 观察。
  - **HTTP #169 end-to-end wall 与 probe in-process wall 分开测量**，不能把
    两者差额直接称为某个 phase 时间；本票只作 in-process 归因，不重跑 HTTP。
  - 不宣称因果、跨主机、SLO、全树/Soong/混合读隔离或并发结论；公开
    synthetic fixture 规模不代表私有 AOSP 或授权快照。

## 只读保护与隐私边界

- **授权 artifact 只读保护**：复用 `--identity-index` 源 artifact 与
  `--baseline-index`/`--candidate-index` 两个既有 read-only copy；三棵树
  均检查 `CURRENT == --snapshot`、固定 generation `manifest.json`
  `format=22` 与公开固定 scale（`files=103033, symbols=2866954,
  refs=19139032`）；从 manifest 真实读取
  `workspace_repositories.repositories` 与 `selection.selected_mounts` 长度
  一致且等于冻结 workload `mount_aliases` 数量（3），不硬编码掩盖观测值。
- **独立/不可变观测**：
  - 启动 probe 前/后分别对源 artifact 与两个 copy 计算**全树**指纹（所有
    文件相对路径 + size + 完整 SHA-256，含任何已存在文件），要求三者前后
    完全一致，并显式检测新出现的 `sqlite-shm`/`-wal` 或 `CURRENT` 变化；
    同时按 #164 规则比较 immutable content fingerprint 与源一致；
  - 复用 #169 reader layout 检查：三棵路径必须真实目录（拒绝 symlink）、
    realpath 互异且非嵌套、immutable 文件（含已存在 shm）不得共享硬链接
    `(dev, ino)`；
  - 任何不一致 typed `artifact_identity_changed`/`artifact_invalid` 并在写
    任何公开或私有文件前失败；资源预检不足 typed `resource_blocker`；
  - 不启动任何 server/HTTP/部署，不写生产配置或端口；probe 通过
    `open_generation_immutable`（`mode=ro&immutable=1`）只读打开 pinned
    generation，不读取/改写 CURRENT、不创建 WAL/SHM。
- **公开 Git fixture 保护**：临时 repo（含 `.git`）与临时 index 在运行前后
  全树指纹一致、`.git/index` SHA 不变、index 树无新 `-wal`/`-shm`/
  `CURRENT` 变化；wrong-pin probe 必须非零退出且 stdout 不是 probe JSON；
  任何失败不写报告。
- **输出与私有证据**：`--out` 与 `--private-out` 只能为新建树外普通文件：
  `O_EXCL` 写入、拒绝既有文件、Windows 保留设备名、leaf/dangling/祖先
  symlink、缺失父目录、以及源 artifact/copy/授权仓库树等受保护路径；私有
  evidence 用 `0600`（公开报告 `0644`）。私有 evidence 含 raw probe
  stdout（含 raw hits/query）、pin、私有 config/oracle/reference 计数与
  fingerprint digests，**只在授权环境本地保留，绝不入公开 JSON/Git**；
  runtime 错误消息不回显路径/query/pin/raw stderr。
- **公开 JSON 脱敏 allowlist**：顶层/嵌套 key 集合严格固定，所有字符串
  仅限固定 enum/标签/limitations、public hex40/hex64、semver；不含 raw
  query/hits/源码/坐标/path/repo/revision/pin/snapshot_id/config/oracle/
  private digest/URL/IP/raw response/error/环境路径。harness 写入前会对公开
  JSON 做 forbidden marker 扫描（`redaction.self_check_ok=true`，
  `private_markers_checked>=1`）；authorized 模式扫描范围限于本次选中的
  2 `search_unique` + 1 `search_no_hit` 私有标记及 pin/路径/probe/
  provenance/private evidence 标记（未选中的 `file_window`/heavy 语料与
  本票阶段归因无关，不纳入扫描，也避免其普通词与固定公开 schema key 碰撞），
  verifier 也拒绝未知/敏感 key 与任意非固定字符串。

## 公开报告 schema（`openxref-android17-search-phase-attribution-v1`）

顶层严格 key：`schema`、`schema_version`、`tool`、`tool_sha256`、`kind`、
`fixture_kind`、`status`、`baseline`、`candidate`、`environment`、
`workload`、`events`、`summary`、`controls`、`redaction`、`limitations`；
另按模式：
- authorized 额外 `artifact`、`snapshot_aggregate`；
- synthetic 额外 `fixture`。

- `baseline`/`candidate`：`code_commit`（hex40）、`version`、
  `index_format=22`、`dirty="false"`、`probe_binary_sha256`（hex64）、
  `static_elf`、`musl_release`、`probe_schema`、
  `probe_schema_version=2`。authorized 要求 exact clean commit/version
  `0.1.0` 且 `static_elf=true, musl_release=true`。
- `workload`：`public_workload_id`、`pin_alias`、`mount_aliases`（固定
  anonymous 标签）、`selected_classes=["search_no_hit","search_unique"]`、
  `class_counts={"search_no_hit":1,"search_unique":2}`、`query_order`（匿名
  class/slot 顺序）、`groups=3`、`measured_repeats_per_probe=3`、
  `warmup_runs_per_probe=1`、`schedule`（固定 AB/BA/AB）、
  `measurement_order="normal_then_instrumented"`、`probe_timeout_s=180`、
  `single_read=true`、`mixed_heavy_included=false`。
- `events` 共 54 条（严格按 group→schedule side→query_order→repeat 顺序），
  每条仅：`group`、`side`、`class`、`slot`、`repeat`、`sequence`、
  `wall_ns`（metric/instrumented）、`normal_wall_ns`、`phase_ns`（9 phase）、
  `phase_sum_ns`、`residual_ns`、`counts`（#166 全部 10 个语义计数）、
  `outcome`（`complete/truncated/degraded/full_scan/hits_returned`）、
  `oracle_ok`、`normal_instrumented_parity_ok`、`parity_ok`。
- `summary`：
  - `baseline`/`candidate` 按 `search_no_hit`/`search_unique` 聚合，以及
    `by_group["0"/"1"/"2"]` 下同结构分 group 聚合：`samples`、
    `wall_ns`/`normal_wall_ns`/`residual_ns`/`phase_sum_ns`（`p50/p95/min/max`）、
    9 个 `phase_ns[field]`（`p50/p95`）、`observer_overhead`
    （normal p50 / instrumented p50 / delta / ratio，由两套 wall 独立计算）、
    `counts`（numeric min/max/sum 与 flags true/false 汇总）、`outcome`
    计数汇总、oracle/normal-parity/parity 的 ok/fail count 与 all-ok 布尔；
  - `comparison[class]`：`wall_ns`/`normal_wall_ns`/`residual_ns`/
    `phase_sum_ns` 与 9 个 `phase_ns[field]` 的 baseline/candidate
    p50/p95、delta、ratio；
  - `parity`：`by_class` 与 `all_classes_parity_ok`。
- `controls` 严格布尔：`binary_identity_ok`、`probe_identity_bound`、
  `probe_schema_v2_ok`、`normal_instrumented_parity_ok`、`oracle_all_ok`、
  `result_parity_ok`、`schedule_interleaved_ok`、`all_runs_bounded`、
  `phase_sum_within_tolerance_ok`、`wrong_pin_rejected`、
  `probe_immutable_read_only`、`redaction_self_check_ok`。
- authorized `artifact` 固定布尔：`reused_existing_immutable_artifact=true`、
  `index_rebuilt=false`、`capture_performed=false`、
  `probe_immutable_read_only=true`、`reader_used_temporary_copy=true`、
  `reader_copies_independent=true`、`reader_copies_realpath_distinct=true`、
  `reader_no_shared_hardlinks=true`、`reader_matches_source_artifact=true`、
  `artifact_identity_unchanged=true`、`full_tree_fingerprint_unchanged=true`、
  `no_wal_shm_current_created=true`、`manifest_mounts_verified=true`、
  `reference_report_validated=true`、`reference_counts_matched=true`；
  `snapshot_aggregate` 固定公开 scale 且 `mounts` 等于观察到的 3 个 mount
  aliases。
- synthetic `fixture`：`synthetic_public`、`files`、`bytes`、
  `non_ascii_files`、`seed`、`non_ascii_ratio`、`manifest_sha256`（public
  合成 manifest，可仅由 files/seed/ratio 重算）、`single_generation`、
  `original_repo_unchanged`、`git_index_unchanged`、`index_tree_unchanged`、
  `no_wal_shm_current_created`。
- verifier 从公开 events 独立重算并逐项比对：phase sum/residual/容差、
  counts/outcome 一致性、authorized frozen 与 synthetic 独立 oracle 计数
  约束、authorized 对冻结 #169 归档 SHA-256 与逐 side/class/slot 绝对
  candidate/scanned/content_read/full_scan/result/complete/truncated counts
  的绑定及 read_files/`non_ascii_files` 语义、side/class/slot 跨 group
  确定性、baseline/candidate 成对 parity、schedule 顺序、全部
  summary/by_group/comparison/observer overhead/parity/controls、mode flags、
  exact tool SHA（含仅 archived authorized 允许的精确 legacy digest）、固定
  limitations 与 redaction 字段；任何未知 key/非固定字符串/隐私 sentinel/
  旧 schema 一律拒绝。

## 派生 per-group matched deltas 报告（`openxref-android17-search-phase-attribution-group-deltas-v1`）

为满足票面 per-group matched deltas 验收且不重写原测量归档，新增公开派生
文件 `docs/data/android17-search-phase-attribution-171.group-deltas.json`：

- **严格绑定**：顶层仅固定 allowlist key：
  `schema/schema_version/tool/tool_sha256/kind/source_report/reference_report/
  method/descriptive_only/unit/by_class/limitations`；`source_report` 绑定原
  #171 归档文件名、精确 SHA-256
  `39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c`、
  原 schema/version、54 events 与原 legacy tool digest
  `60ed731249796029c8572a1e9e1cc70c4247476b269bf356f59d74a3903b220f`；
  `reference_report` 绑定 #169 归档文件名与精确 SHA-256
  `feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b`；
  `tool_sha256` 为当前脚本 LF-normalized SHA-256（变更脚本后需重生成派生文件）。
- **配对定义**：把原归档 54 events 按 `(class, group, slot, repeat)` 配成
  baseline/candidate 对（`search_unique` 每 group 6 对、3 group 共 18 对；
  `search_no_hit` 每 group 3 对、3 group 共 9 对，合计 27 对）；
  `delta = candidate - baseline`（ns，正值为 candidate 更高/更慢）。
  每个 class/group 输出 `wall_ns`、`normal_wall_ns`、`residual_ns`、
  `phase_sum_ns` 与 9 个 `phase_ns[field]` 的：两侧 p50（沿用归档 summary
  的整数 median 约定）、`delta_p50_ns`、ratio、配对 delta 的精确中位数
  `paired_median_delta_ns`（偶数对为中间两值算术平均，可能为精确 `.5` ns）、
  min/max 与正/负/零方向对数。全部为**描述性配对观测，不作独立样本
  显著性/因果/SLO 结论**。
- **独立验证**：`--verify-group-deltas <path>` 先校验本地原 #171 归档文件
  bytes SHA-256 精确匹配并调用完整原报告 verifier（含 #169 绑定），再核对
  #169 文件 SHA-256，并从原归档 events 重算全部 by_class/groups/metrics
  结构与数值、固定 method/limitations；任何额外 key、篡改 delta、错误绑定
  SHA、错误 tool digest 或固定文本改动均拒绝。

## 公开 Git fixture 与负控

`tools/test_bench_android17_search_phase.py` 共 **14 tests**，只使用本地既有
release `xref`（`XREF_BIN` 或 `target/release/xref.exe`）与 clean
`search_phase_probe`（`XREF_PROBE_BIN` 或
`target/release/examples/search_phase_probe.exe`），不运行 cargo、不访问
私有数据、不修改 #164/#166/#168/#169 文件：
- 真实 synthetic end-to-end：确定性 12 文件公开 Git fixture 经 `xref index`
  建临时 index，实际跑 18 次 clean probe（54 runs）+ 1 次 wrong-pin 负控，
  生成公开报告与 0600 私有 evidence；公开报告通过独立 `--verify-report`；
  unique slot0 有限 1 候选（ASCII case-sensitive）、slot1 Unicode Kelvin
  case-insensitive 触发 non-ASCII superset（3 候选）、no_hit 0 候选 0 扫描
  （full_scan=false），与 #166 raw Git blob oracle/O(N) 计数完全一致；公开
  JSON 不含 pin/query/path/source/coords/digest/raw error 标记，私有
  evidence 明确保存 raw probe stdout/hits/query/pin/oracle。
- wrong-pin 直接 probe 非零失败且不输出 probe JSON；运行前后临时 repo
  （含 `.git/index`）与 index 全树指纹一致、无新 `-wal`/`-shm`/`CURRENT`
  变化；harness 遇 wrong-pin 被错误接受时 typed `wrong_pin_control_failed`
  且零输出。
- 身份/provenance/ELF：fake musl stage2/`libc_start_main_stage2`/
  `__libc_start_init`（无字面 `musl`）正控通过；static-gnu/glibc markers、
  动态 musl（有 PT_INTERP）、非 ELF 全部拒绝；provenance 字段篡改
  （target/profile/cargo_locked/dirty/format/version/binary_sha/commit/
  rustc/extra key/wrong side）与缺失/错 expected sha 全部 typed 拒绝。
- probe payload 负控：schema/keys/run 顺序、dirty/commit/format、probe sha、
  pin/query/limit/warmup/repeats、hits digest、phase 字段缺失/phase sum 超出
  wall+tolerance、counts 类型、malformed JSON、非零退出（错误不回显 stderr
  原文）与超时均 typed 拒绝。
- 输出安全：既有文件、`-`/空路径、缺失父目录、Windows 保留设备名、leaf/
  dangling symlink、受保护 artifact/repo 树内输出、受保护 work-dir/默认
  `TMPDIR` 落在保护树内（创建前拒绝、零残留）均拒绝；私有文件 `0600`、
  公开 `0644`、`O_EXCL` 不覆盖。
- 授权逻辑：配置标签/pin/槽位顺序/不支持参数/oracle kind/各项 oracle 校验；
  #169 归档 v1 reference report 通过既有 validator 并正确推导每
  side/class/slot 计数；oracle/reference/frozen 有限候选约束与
  simulated authorized 全流程（正控通过 + 运行中新出现 `sqlite-shm` 被
  全树指纹发现并 typed `artifact_identity_changed` 零输出）。
- validator 负控：tool sha 全零/旧 schema、额外 key/嵌套 key、phase/residual/
  phase sum 超容差（含精确容忍边界正控与 +1ns 拒绝）、wall 边界、observer
  overhead、summary/group/comparison/parity/controls、顺序/重复/side 篡改、
  baseline/candidate 全量标签交换、limitations/redaction/二进制身份/
  fixture flag、synthetic 与 authorized 两侧同步 result_count/counts 篡改并
  重算 summaries（仍被直接 frozen 约束/oracle 拒绝）、normal parity false
  重算仍拒绝、隐私 sentinel 在顶层/嵌套 key/limitations/environment/version
  均拒绝且错误不回显。
- 离线 #169/legacy digest 负控：原归档 `--verify-report` rc0/ok=true；
  `search_no_hit` 全 18 events 的 `candidate_files/scanned_files/
  content_read_files` 对称 +1（8184→8185）并重算 summaries/status 仍被拒；
  逐 slot/逐 side count 偏移、`content_read_files != scanned_files`、
  `content_read_bytes=0`、`non_ascii_files` 偏离 8184、
  `non_ascii_superset_applied=false` 均被拒；零值/未知值/改一位 legacy
  digest/大写 legacy digest 与 synthetic 使用 legacy digest 均被拒，仅原归档
  精确 legacy digest 通过；保留旧 legacy tool digest 但改写 no_hit
  `content_read_bytes`/`candidate_order_ns`/`phase_sum_ns`/`wall_ns` 并重算
  summary 的 forged payload（validator 与 CLI raw bytes 两条路径）均被拒；
  #169 归档换成语义相同但字节不同文件（错误 SHA）
  在显式与默认路径均 typed 拒绝；synthetic 验证在 #169 路径缺失时仍通过；
  测试用 `write_bytes(original + b"\n")` 构造不同字节文件并在 Windows/Linux
  LF 均断言 SHA 不同（避免同格式重写恰好生成原字节的假通过）。
- 派生 matched deltas 负控：new 派生文件通过 `--verify-group-deltas`
  （rc0/ok=true，绑定原 #171 归档与 #169 SHA、27 对）；核验 unique metric
  wall 三组配对中位 `+6,131,238.5/+11,731,944/+7,178,655.5 ns`
  （6/6、6/6、6/6 对 candidate 慢，共 18/18）、no-hit
  `+10,983,114/+6,876,272/+10,351,186 ns`（3/3 每组，共 9/9）、unique
  candidate_order `-8,630,490/-8,339,678.5/-8,455,880 ns`、no-hit
  content_read `+18,894,298/+15,610,354/+18,335,164 ns`；篡改任一 delta、
  方向计数、原归档/#169 绑定 SHA、tool digest（legacy/零值）、method、
  limitations、descriptive flag、额外顶层/嵌套 key、错误原归档或 #169
  文件 SHA 均 rejected。
- 缺失输入：缺 probe / 缺 reference / 缺 config 均 typed 错误且零输出；
  synthetic 尺寸范围、`--baseline-binary` 别名、错误输出路径先于测量拒绝；
  相对 probe 路径先解析为绝对路径再执行并绑定身份（不依赖 PATH 查找）。

本机 Windows 实跑命令与结果：

```bash
XREF_BIN=$PWD/target/release/xref.exe \
XREF_PROBE_BIN=$PWD/target/release/examples/search_phase_probe.exe \
python tools/test_bench_android17_search_phase.py -v
# -> Ran 14 tests in ~25s, OK（无 cargo 构建；未访问私有数据）
python tools/bench-android17-search-phase.py \
  --verify-report docs/data/android17-search-phase-attribution-171.results.json
# -> ok=true, fixture_kind=authorized_existing_fixed_snapshot, status=passed, events=54
python tools/bench-android17-search-phase.py \
  --verify-group-deltas docs/data/android17-search-phase-attribution-171.group-deltas.json
# -> ok=true, classes=2, groups=3, pairs=27
```

## 复跑命令（占位符不进入公仓）

公开 synthetic 复验（`--private-out` 可选；默认使用 `XREF_BIN` /
`XREF_PROBE_BIN` 或 `target/release` 既有二进制）：

```bash
python3 tools/bench-android17-search-phase.py --fixture synthetic \
  --baseline-probe <clean-local-search-phase-probe> \
  --candidate-probe <clean-local-search-phase-probe> \
  --binary <clean-local-xref> \
  --synthetic-size 12 \
  --out <new-tree-external-public-report.json> \
  --private-out <new-tree-external-private-evidence.json>

python3 tools/bench-android17-search-phase.py \
  --verify-report <new-tree-external-public-report.json>
```

授权环境复跑（所有路径/pin/config/二进制/provenance 均为授权环境既有本地
占位符；不得把真实值写入公仓）：

```bash
python3 tools/bench-android17-search-phase.py --fixture authorized \
  --baseline-probe <clean-musl-85401c0-search-phase-probe> \
  --candidate-probe <clean-musl-976ccb6-search-phase-probe> \
  --baseline-provenance <baseline-build-provenance.json> \
  --candidate-provenance <candidate-build-provenance.json> \
  --baseline-index <existing-read-only-copy-1> \
  --candidate-index <existing-read-only-copy-2> \
  --identity-index <existing-fixed-146-artifact> \
  --snapshot <fixed-pin> \
  --config <private-frozen-workload-164.json> \
  --reference-report <public-169-report.json> \
  --work-dir <protected-external-private-existing-dir> \
  --out <new-tree-external-public-report.json> \
  --private-out <new-tree-external-private-evidence.json> \
  --expect-baseline-probe-sha256 <baseline-probe-sha256> \
  --expect-candidate-probe-sha256 <candidate-probe-sha256>
```

授权模式 provenance JSON（`openxref-build-provenance-v1`，本地私有、不公开）
示例字段（值用占位符）：

```json
{
  "schema": "openxref-build-provenance-v1",
  "code_commit": "<exact-clean-public-commit>",
  "version": "0.1.0",
  "index_format": 22,
  "dirty": "false",
  "target": "x86_64-unknown-linux-musl",
  "profile": "release",
  "cargo_locked": true,
  "binary_sha256": "<actual-probe-binary-sha256>",
  "rustc_version": "<rustc-version-string>"
}
```

构建方式与 #166/#169 相同：exact clean checkout 下分别对两个 commit 以
`--release --locked --target x86_64-unknown-linux-musl` 构建
`search_phase_probe`（`cargo build --release --locked --target
x86_64-unknown-linux-musl -p xref-index --example search_phase_probe`）；
不在本票内运行或改变生产构建配置。

## 授权环境实际结果（2026-12-25 实跑，仅公开聚合数据）

已在原授权环境只读复用既有 immutable artifact 与两个既有只读 copy、冻结
`#164` workload 和 `#169` 公开 reference report 实跑（不 capture/index、
不启动 server/HTTP、不改生产配置/端口/资源）。公开报告归档为
`docs/data/android17-search-phase-attribution-171.results.json`（150,936 bytes，
SHA-256 `39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c`），
树外原报告与仓库归档字节一致；授权环境本地与仓库内两次
`--verify-report` 均返回 `ok=true, status=passed, events=54`。

- **固定身份（exact clean）**：
  - baseline `85401c079bacf82361c4d5d51829add8220a500b`，probe
    SHA-256 `f2dc6d7895c69c981a574e5a1229680ba0c0f5e4358667999773ab40a064b2cb`；
  - candidate `976ccb62ac535b090de52fb745c73feb6146327c`，probe SHA-256
    `b6cb3f25f99260d94a18083f05979ebb51e6487974613136b96a64f9847556d7`；
  - 两侧均 `version=0.1.0, index_format=22, dirty=false, static_elf=true,
    musl_release=true, probe_schema=openxref-search-phase-probe-v2`；
    provenance（musl/release/locked + 实际 digest + exact commit）与运行后
    probe JSON `tool`/`probe_binary_sha256` 身份绑定全部通过。
- **artifact 保护与计数核对**：manifest 观测规模
  `files=103033, symbols=2866954, refs=19139032, mounts=3`；源 artifact 与
  两个 copy 前后全树指纹（相对路径+size+SHA-256）与 immutable 内容指纹一致，
  无 `-wal`/`-shm`/`CURRENT` 创建或变化；reader layout 独立（realpath 互异
  非嵌套、无共享硬链接）；probe immutable read-only；wrong-pin 调用非零拒绝；
  `#169` reference report 通过既有 validator，每 side/class/slot 计数全匹配；
  `oracle_all_ok=true`、`result_parity_ok=true`、normal/instrumented parity
  全通过（unique 18/18、no_hit 9/9）。
- **counts 汇总（baseline 与 candidate 相同）**：
  - `search_unique`（2 slots × 3 groups × 3 repeats × 2 sides，共 18 runs/侧）：
    `candidate_files = scanned_files = content_read_files` 每 run `8187..8194`
    （sum 147,429/侧），`non_ascii_files=8184` 每 run，`content_read_bytes`
    `182,478,473..188,662,931` B/run（sum 3,340,272,636/侧），
    `files_matched=1`、`hits_returned=1`、`non_ascii_superset_applied=true`
    全部 18；`complete=true` 18、`truncated=false` 18、`degraded=false` 18、
    `full_scan=false` 18。`content_read_bytes` 为逻辑 content-pack mmap
    字节数，不是磁盘 I/O。
  - `search_no_hit`（1 slot × 3 groups × 3 repeats × 2 sides，共 9 runs/侧）：
    `candidate_files = scanned_files = content_read_files = non_ascii_files
    = 8184` 每 run，`content_read_bytes=172,897,494` B/run（sum
    1,556,077,446/侧），`files_matched=0`、`hits_returned=0`、
    `non_ascii_superset_applied=true` 全部 9；`complete=true` 9、
    `truncated/degraded/full_scan=false` 9。
- **每 class/side 计时汇总**（表中 wall/normal/residual/phase_sum 为
  p50 / p95，单位 ms，由公开报告 ns 换算并四舍五入；精确 ns 见归档 JSON；
  `observer_overhead` 按 normal p50 / instrumented p50 / delta ns /
  ratio 列示，是描述性证据非阈值）：

| class | side | metric wall p50/p95 | normal wall p50/p95 | residual p50/p95 | phase_sum p50/p95 | observer overhead (ns, ratio) |
|---|---|---:|---:|---:|---:|---|
| `search_unique` | baseline | 276.439 / 288.196 | 276.002 / 285.204 | 2.013 / 2.142 | 274.439 / 286.068 | 276001927 / 276439287 / 437360 / 1.001585 |
| `search_unique` | candidate | 285.655 / 292.997 | 283.977 / 289.638 | 2.145 / 2.177 | 283.535 / 290.820 | 283976967 / 285655214 / 1678247 / 1.00591 |
| `search_no_hit` | baseline | 259.194 / 263.005 | 257.998 / 262.617 | 1.941 / 1.996 | 257.226 / 261.041 | 257997688 / 259193566 / 1195878 / 1.004635 |
| `search_no_hit` | candidate | 268.054 / 270.185 | 265.235 / 269.736 | 2.085 / 2.126 | 265.974 / 268.088 | 265235153 / 268053674 / 2818521 / 1.010626 |

  9 个 phase 的 p50/p95（单位 ms；顺序固定为
  `regex_compile_ns`, `candidate_trigram_eval_ns`, `non_ascii_superset_ns`,
  `candidate_order_ns`, `candidate_filter_ns`, `content_read_ns`,
  `verify_match_ns`, `hit_collect_ns`, `final_sort_ns`）：

| class | side | regex_compile | trigram_eval | non_ascii_superset | candidate_order | candidate_filter | content_read | verify_match | hit_collect | final_sort |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `search_unique` | baseline | 0.287/0.312 | 1.589/2.131 | 0.206/0.225 | 9.093/9.806 | 1.531/1.857 | 246.425/257.902 | 14.919/15.607 | 0.021/0.025 | <0.001/<0.001 |
| `search_unique` | candidate | 0.283/0.305 | 1.499/2.069 | 0.206/0.224 | 0.620/0.643 | 1.693/1.809 | 264.700/271.566 | 14.750/15.342 | 0.022/0.024 | <0.001/<0.001 |
| `search_no_hit` | baseline | 0.301/0.324 | 0.743/0.814 | 0.124/0.136 | 9.143/9.570 | 1.473/1.937 | 230.405/233.723 | 14.709/14.963 | 0/0 | <0.001/<0.001 |
| `search_no_hit` | candidate | 0.298/0.405 | 0.698/0.767 | 0.124/0.135 | 0.628/0.789 | 1.699/1.940 | 247.757/249.690 | 14.745/14.953 | 0/0 | <0.001/<0.001 |

- **baseline → candidate 比较（p50，delta ns / ratio；p95 见归档 JSON）**：
  - `search_unique`：metric wall `276.439 → 285.655 ms`（`+9,215,927 ns`,
    ratio `1.033338`，+3.3%）；normal wall `276.002 → 283.977 ms`
    （`+7,975,040 ns`, `1.028895`）；residual `2.013 → 2.145 ms`
    （`+131,825 ns`）；phase_sum `274.439 → 283.535 ms`
    （`+9,096,022 ns`, `1.033144`）；observer overhead ratio `1.001585`。
    Phase p50：`candidate_order_ns` `9.093 → 0.620 ms`
    （`-8,473,217 ns`, ratio `0.068195`），`content_read_ns`
    `246.425 → 264.700 ms`（`+18,274,645 ns`, ratio `1.074159`），
    `candidate_filter_ns` `+0.162 ms`（`1.105531`），`verify_match_ns`
    `-0.169 ms`（`0.9887`），其余 phase 变化 <0.1 ms（`final_sort_ns`
    基数 35 ns，ratio 不稳定仅作描述）。
  - `search_no_hit`：metric wall `259.194 → 268.054 ms`
    （`+8,860,108 ns`, ratio `1.034183`，+3.4%）；normal wall
    `257.998 → 265.235 ms`（`+7,237,465 ns`, `1.028052`）；residual
    `1.941 → 2.085 ms`（`+143,931 ns`）；phase_sum
    `257.226 → 265.974 ms`（`+8,747,443 ns`, `1.034007`）；observer
    overhead ratio `1.004635`。Phase p50：`candidate_order_ns`
    `9.143 → 0.628 ms`（`-8,514,405 ns`, ratio `0.068712`），
    `content_read_ns` `230.405 → 247.757 ms`（`+17,352,490 ns`, ratio
    `1.075313`），`candidate_filter_ns` `+0.226 ms`（`1.153144`），
    `hit_collect_ns` 两侧均 0（ratio null）。
  - 描述性归因：本 run 两侧 `content_read_ns` 均占 phase_sum 约 89–93%，
    候选侧该 phase 增加约 17–18 ms，而 `candidate_order_ns` 减少约
    8.5 ms；净效果是 candidate metric wall p50 在本 run 高约 3.3–3.4%。
    这是单机 warm in-process 聚合观测，不构成因果或 SLO 结论；public
    report 不补造 `#166` probe v2 没有的 `#168` candidate_order 专属 work
    字段，排序差异只通过既有 `candidate_order_ns` 观察到。
- **per-group matched deltas（派生报告，2026-12-25 由原归档 54 events 重算，不重跑私有 workload）**：
  原 #171 归档报告 bytes 保持不变；新派生报告
  `docs/data/android17-search-phase-attribution-171.group-deltas.json`
  绑定原归档 SHA-256
  `39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c` 与
  #169 归档 SHA-256
  `feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b`，
  配对键为 `(class, group, slot, repeat)`、`delta = candidate - baseline`
  ns（正值为 candidate 更高/更慢；`unique` 每组 6 对/共 18，`no_hit` 每组
  3 对/共 9）。配对中位 delta（单位 ms，由 JSON 精确 ns 换算并四舍五入；
  JSON 保留精确 ns，个别偶数对中位为 `.5` ns）：

  | class | group | pairs | metric wall | normal wall | candidate_order | content_read | wall 正值对/慢 |
  |---|---|---:|---:|---:|---:|---:|---:|
  | `search_unique` | 0 | 6 | +6.131 | +6.256 | -8.630 | +14.998 | 6/6 |
  | `search_unique` | 1 | 6 | +11.732 | +11.366 | -8.340 | +19.793 | 6/6 |
  | `search_unique` | 2 | 6 | +7.179 | +5.916 | -8.456 | +15.647 | 6/6 |
  | `search_no_hit` | 0 | 3 | +10.983 | +9.587 | -8.351 | +18.894 | 3/3 |
  | `search_no_hit` | 1 | 3 | +6.876 | +2.618 | -8.565 | +15.610 | 3/3 |
  | `search_no_hit` | 2 | 3 | +10.351 | +6.246 | -8.345 | +18.335 | 3/3 |

  `search_unique` metric wall 三组配对中位数分别精确为
  `+6,131,238.5/+11,731,944/+7,178,655.5 ns`（18/18 对 candidate 慢）；
  `search_no_hit` 为 `+10,983,114/+6,876,272/+10,351,186 ns`（9/9 对慢）；
  `search_unique` candidate_order 为
  `-8,630,490/-8,339,678.5/-8,455,880 ns`；`search_no_hit` content_read 为
  `+18,894,298/+15,610,354/+18,335,164 ns`。全部是同一归档数据的描述性配对
  差异，**不作独立样本显著性/因果/SLO 推断**；normal wall 在 unique group2
  有 1/6 对为负但仍以中位/方向计数如实给出。
- **控制/隐私**：`controls` 全部 12 项为 true（含
  `binary_identity_ok`, `probe_identity_bound`, `probe_schema_v2_ok`,
  `normal_instrumented_parity_ok`, `oracle_all_ok`, `result_parity_ok`,
  `schedule_interleaved_ok`, `all_runs_bounded`,
  `phase_sum_within_tolerance_ok`, `wrong_pin_rejected`,
  `probe_immutable_read_only`, `redaction_self_check_ok`）；公开隐私扫描
  `redaction.self_check_ok=true`, `private_markers_checked=24`（选中
  query/pin/路径/probe/provenance/evidence 标记 0 泄漏，私有 evidence
  仅留授权环境 0600）；公开报告不含 query/路径/源码/坐标/pin/私有 digest/
  URL/IP/原始错误。限制与未声称事项见下。

## 限制

- 固定既有 Android17 三仓 musl 快照单读 in-process 归因，不是全树/Soong/
  部署验证、混合读隔离或生产 SLO；warm 单机单进程、无冷缓存、无并发，
  不作跨主机/因果推断。
- 仅覆盖 #164 冻结 workload 的 2 `search_unique` + 1 `search_no_hit`，不
  代表其他 query/规模/语言/机器；不改变查询规划、限额、索引格式、并发
  参数或生产策略，不扩大授权环境。
- HTTP #169 end-to-end wall 与 probe in-process wall 分开；不把差额归因为
  某阶段；`content_read_bytes` 是逻辑 mmap 字节不是磁盘 I/O；`phase_sum`
  可能略小于 metric wall（残余单列），observer overhead 仅描述性证据、
  非阈值。
- probe schema v2 无 #168 candidate_order 专属 work 字段，两侧均不报告；
  synthetic fixture 规模不代表私有 AOSP/授权快照。
- 派生 per-group matched deltas 仅由原归档公开 events 重算，是描述性配对
  观测，不构成独立样本显著性、因果或跨主机推断；原 #171/#169 归档 bytes
  未改写，未重新运行私有 workload。
- 公开报告不含私有 repo/revision/query/path/source/coords/pin/digest/URL/
  IP/raw response/error/环境坐标；私有 evidence 仅留授权环境本地，不入 Git。
