# 固定快照文件与目录导航规模基准（#256）

本交付只增加 benchmark harness、离线 verifier、测试、文档和公开脱敏归档；
不改生产 Rust/SQL/index/schema/部署，不改既有 `tools/bench-scale.py`/
`tools/test_bench_scale.py`/`docs/bench-scale.md`/旧 `docs/data` 归档 bytes，
不删除已有文件。合成语料不是 AOSP、不是完整源码树，也不构成 OpenGrok 等价
或统一 SLO 声明。

## 固定基线与身份

| 项 | 值 |
|---|---|
| 仓库基线 | `81f9a96fe35c934d23a0f86af286c5ed955cfd33`（clean，`dirty=false`） |
| binary | clean static-musl release `cargo build --release --locked -p xref-cli --target x86_64-unknown-linux-musl` |
| binary SHA-256 / bytes | `19595bb18a89c0fb626f94b4f5a075647a103465ef9879a2505875b2d9a80525` / 23,993,448 |
| build fingerprint | `d83edd73e933b972700c174a10e9d31e3595d46e84b7f80e644006ec5e98c2ba` |
| harness SHA-256 | `d4eb80c7897e1e50364f59151bcb58c7a4f59704f6f21c1b558e45e3405445f7` |
| index format / extractor | format 22 / extractor 43 |
| 运行环境（归档实际值） | Linux x86_64 共享基准主机（kernel/CPU/RAM/磁盘详情已脱敏）；`RAYON_NUM_THREADS=8` |

10k/100k/Linux/smoke 归档都由同一 clean release binary、同一 harness 版本和
`--samples 20 --warmup 1 --cold 1` 生成；离线 verifier 对每个归档独立重算通过。

## 固定语料

1. **确定性合成路径语料（10k/100k 实跑）**
   - generator v1，`seed=20261229`，路径/内容/mtime 只由 index 和 seed 决定；
     10k 是 100k 的前缀子集，路径唯一、不含本地 root。
   - 覆盖：普通多级路径、同名文件 `shared.c`/`dup.c`、路径前缀 `prefix/`/`src/`、
     短/长子串、大小写 `File.c`/`lower/file.c`/`UPPER.C`、NFC `café.c` 与 NFD
     `cafe\u0301.c`、中文/空格/字面 `%`/`+`/`_`、12 层深目录、高扇出 `fanout/`、
     无命中锚点。mtime 固定为整数毫秒时间戳。
   - 10k features：10,000 文件，1,010 目录，max depth 15，fanout 203，
     `shared.c` 200，deep 100，Unicode 3，literal-special 4；index manifest
     `symbols=30000, refs=20000`。
   - 100k features：100,000 文件，7,430 目录，max depth 15，fanout 2,003，
     `shared.c` 2,000，deep 990，Unicode 3，literal-special 4；index manifest
     `symbols=300000, refs=200000`。
   - 合成语料仅验证固定快照导航规模与正确性，不宣称 AOSP/真实仓库分布。

2. **公开固定 Git 语料：Linux v6.12 7 文件切片**
   - 公开来源：`torvalds/linux` tag `v6.12`，commit
     `adc218676eef25575469234709c2d87185ca223a`；范围严格为
     `kernel/sched/{core.c,cpufreq_schedutil.c,fair.c,pelt.c,pelt.h,sched-pelt.h,sched.h}`
     共 7 文件（801,013 bytes，逐文件 SHA-256/blob SHA-1 与
     `docs/data/linux-v6.12-sched.manifest.json` 完全一致）。这是不可构建的
     7 文件切片，不是完整内核树。
   - harness 把这 7 个公开文件写入真实 Git 仓库并以固定作者/日期生成 commit
     `89383002fc237d3d51e828cb6f8bd05e6bda7039`；oracle 从 raw `git ls-tree -r -z`
     路径和 `git cat-file blob` 内容计算（同时与原始 SQLite `files` 行逐项
     对拍路径/lang/size/mtime）。报告内嵌公开条目及 file-window 所需文本。

3. **小型真实 Git A/B 语料（smoke / rename / same-path）**
   - 真实 Git 仓库两个固定 commit：A
     `a8b5746c003956eba72cf17812d1d7530a5f3a65`、B
     `163a5237aa43aa868d5817c585545208a2616043`；B 删除
     `rename/old_name.c`、新增 `rename/new_name.c`/`added/extra.c`，并修改
     `same_path.c` 内容与大小；A/B 分别建独立 index 并以 `--snapshot <pin>`
     启动真实 loopback HTTP，验证 same-path/cross-generation 隔离。
   - smoke 固定 27/28 个小文件，覆盖所有 7 条路由、大小写/NFC/NFD/空格/%/+/
     深目录/高扇出/无命中/rename/同路径变更。

## 固定 query manifest、路由与 oracle

每条 query 固定 `query_id`、route、variant、category、tags、generation、params
（含显式固定 `snapshot_id` pin）。每个语料/路由覆盖 high-frequency/rare/no-hit
（如适用）以及高扇出/深目录；10k/100k 各 69 个 query（含 2 个实际续页），
Linux 31 个，smoke A/B 共 64 个（含实际续页）。

| 路由 | 变体 / 固定 K 或 limit | 排序/分页/partial | oracle（非 HTTP） | work 计数 |
|---|---|---|---|---|
| `GET /api/v1/tree` legacy | `path`、`depth=1`，不分页 | 全部目录按 full path UTF-8 升序在前，再全部文件按 path 升序；响应无 `complete/next_cursor` | 由原始路径集合重建目录树，直接 children 全量排序 | 响应不暴露，记录 unavailable + raw oracle candidate_count |
| `GET /api/v1/tree` 分页 | `limit=5/20`（smoke root limit=6）；首页+真实 `cursor` 续页 | dirs 在前/files 在后；`complete=false` 记 partial；`tree1:` hex JSON cursor 绑定 pin/dir/最后 `(dir\|file,path)` | 按源码 `query_page` 规则全量排序后区间切片，复算两页 cursor 锚点/无重复/无漏页 | 响应不暴露，unavailable |
| `GET /api/v1/tree/descendants` | `--tree-descendants` opt-in loopback；`limit=20`（Linux 含 `limit=1`） | canonical descendant dirs 按 UTF-8 升序；只匹配 segment boundary，不含自身/文件；K+1 lookahead `truncated` 记 partial | 全量目录列表做一次下界二分 + 顺序检查，独立复算 probes/sequential/paths/entries 与 truncated | 响应透传 `work`，逐请求核对 |
| `GET /api/v1/file` | 精确 literal 路径 + `start_line/end_line` 有界窗口 | 0-based 行窗口，最多 5000 行；`split('\n')`；UTF-8 lossy；缺失文件预期 404 `not_found` | 从原始生成文本/Git blob 按 `split('\n')` 独立计算行、total_lines、窗口边界 | 响应不暴露，unavailable + total_lines |
| `GET /api/v1/files/basename` | `basename` 精确、`limit=20/100` | 按 full path UTF-8 升序；`truncated=true` 记 partial；不做大小写折叠/Unicode 归一化/通配符 | 原始路径末段字节精确过滤 + full path 排序 + K/K+1 | 响应不暴露，unavailable + 全量匹配数 |
| `GET /api/v1/files/basename-prefix` | basename 字节前缀、`limit=20` | 先 basename UTF-8 升序，再 full path UTF-8 升序；K+1 truncated；父目录前缀不命中 | 原始路径末段前缀过滤 + 两键排序 + K/K+1 | 响应不暴露，unavailable + 全量匹配数 |
| `GET /api/v1/files/prefix` | raw 完整路径字节前缀、`limit=1/20/100`；首页+真实 `cursor` 续页 | path UTF-8 升序 keyset；`truncated=true` 时 `complete=false` 记 partial；cursor 为 hex JSON `v=1,snapshot_id,prefix,last_path` | 原始路径全量过滤 + 复算二进制下界 probes/sequential/entries；复算首页 cursor、续页锚点、跨页无重复/无漏页 | 响应透传 `work`（含 `metadata_rows_read=0`），逐请求核对 |
| `GET /api/v1/files` legacy | `path` 转义字面 `%path%` 子串、`limit=20/50/100`、含 offset 查询 | SQLite LIKE ASCII 大小写不敏感（`%`/`_`/`\` 字面转义），按 path UTF-8 升序；`complete=false` 记 partial；空结果 200 empty | 原始路径集合独立做 ASCII-case-insensitive literal substring + path 排序 + limit/offset/next_offset/complete | 响应不暴露，unavailable + 全量匹配数 |

补充约定：

- 不混淆 substring 与 prefix：`{prefix:"rc/m00/"}`、`{prefix:"hared"}`、`{prefix:"refix/alpha/"}`
  等负控查询预期空结果；`/api/v1/files` 是子串/offset 语义，`/files/prefix` 是完整路径
  字节前缀 keyset，`/files/basename-prefix` 只匹配末段。
- partial 不冒充完整：`truncated=true`/`complete=false` 的 200 响应标 `partial=true`；
  `outcome` 为 `success`/`partial`/`error`。无命中 200 `empty=true` 与 file-window
  缺失 404 `error` 明确分开；oracle 独立复算 `empty/partial/truncated/complete/
  next_cursor_present/work/result_count`，verifier 拒绝把空/partial/无命中误算。
- 实际候选数：每个 query oracle 记录全量 `candidate_count`（branch 匹配总数），
  即使路由不公开 work 也如实记录来源为 raw-corpus oracle，不伪造响应 work。
- 已知限制 **#235**：极端长路径/控制字节可使 `/files/prefix` 正常成功页发出
  >32 KiB cursor 而下一页 400 `invalid_cursor`；本票只记录为已知生产限制，
  不改生产，也不把此类极端情况混入固定 query manifest 的常规分页断言。

## 测量协议与离线 verifier

- 每个语料/query 固定 1 次 warmup + 20 次 measured warm samples；随后停止并
  重开新 server 进程运行 1 次 cold/reopen sample，独立标记 `phase=cold`，
  warm/cold 绝不混算；每个 query 的 requests 带匿名 `request_id`、phase、seq、
  实际 HTTP status、outcome、延迟 ms、body bytes、response SHA-256、结果条数、
  partial/empty/truncated/complete/next_cursor_present、可用的 work 计数。
- 延迟为客户端完整 loopback HTTP GET wall（ms），p50/p95/max 使用 nearest-rank；
  记录每次真实请求，不挑样本。server RSS 用 Linux `/proc/<pid>/status` VmRSS
  每 20ms 采样并保留原始 `rss_samples_kb`（无 /proc 的平台明确 `sampled=false`）。
  index build 用 `/usr/bin/time -v` 记录 wall/峰值 RSS 与 `facts` 计数。
- 每个 query 保留一份完整捕获响应 `capture`，verifier 独立从原始路径/Git
  entries 重算期望响应并逐字段相等比较；同时对每个 query 重算阶段摘要
  （n/errors/partial/empty/p50/p95/max）、请求 ID/seq 唯一性、20+ warm 样本、
  cold 独立、work 计数、分页链/cursor 绑定、manifest digest、scale/index/
  build/RSS 一致性和严格公开 allowlist/脱敏（无本地绝对路径、私有 root、
  用户名/主机名/私有地址）。任何单一字段篡改都会失败并给出错误码。
- **冻结 query matrix（review 修复）**：verifier 从 reconstructed corpus +
  固定 `fixture_specs(kind, label)` + 各 generation pin 独立重算完整预期
  manifest（query_id/顺序/route/variant/category/tags/generation/params/续页
  cursor 链）并要求报告 manifest **逐项严格相等**，同时核对结果 pagination
  元数据。删除全部 no_hit、替换单 query、删除单续页即使同步重算
  manifest digest 也会被拒绝（`manifest_mismatch`/`pagination_mismatch`）。
- **control canonical 绑定（review 修复）**：每个 `control_id` 由冻结
  manifest/results anchor 独立推导唯一的 generation/route/params/预期状态码
  并逐字段比对；包括 7 路由各自动作错 pin、disabled descendants、真实
  cursor 改 pin/改请求 prefix、tree cursor 改 pin、smoke A→B 真 pin/cursor。
  克隆 tree 错 pin 控制到其他路线或从 cursor 控制删掉 cursor 都会被拒绝。
- **事件真实性（review 修复）**：HTTP 200 成功/partial 响应必须
  `body_bytes > 0` 且与 capture response digest 绑定；`latency_ms` 必须
  有限且 >=0，成功/partial 必须在真实 `http_timeout_s` deadline 内（超时错误
  独立为 error，不用 cleanup grace 冒充成功）。同步重算 summary 后把真实
  warm body_bytes 改 0 或 latency 改 9,999,999ms 仍会被拒绝（`event_invalid`）。
- **输出 guard / marker（review 修复）**：`run`/`preflight` 输出目录必须
  outside-repo 且非 repo 自身/祖先、非文件系统根、非 home 自身、路径组件无
  symlink、已存路径必须是目录。新输出目录由工具写入专用
  `.openxref-navigation-scale-output.json`（kind/schema/harness_sha256）；
  已存目录仅在 marker 存在且 identity 匹配时允许 `--force` 清理/复用或
  preflight 更新；无 marker、错 marker、损坏 marker、symlink、文件路径一律
  typed 拒绝且不删除/覆盖任何用户数据（负控断言 marker/用户文件完好）。
  所有复用目标文件（marker/preflight/report）使用同目录独占临时文件 +
  `os.replace` 原子替换，明确拒绝 symlink/hardlink/非普通目标（不修改共享
  inode 或链接目标），合法 preflight 复跑与 symlink/hardlink sentinel 不变
  负控覆盖。
- **错误终态事件完整性**：所有 benchmark 已接受 typed HTTP JSON 终态（包括
  预期 404/409/error 与 controls）都必须 `body_bytes > 0` 且 `latency_ms`
  有限且不超过真实 `http_timeout_s` deadline；transport timeout/error 单独
  失败，不能混作 accepted event；coordinated 404 body=0/9,999,999ms 与
  control body=0 负控均被拒绝（`event_invalid`/`control_mismatch`）。
- **Linux clean checkout 测试（review 修复）**：旧 `docs/data` 冻结 oracle
  改为 **Git blob 原字节**（`git cat-file blob HEAD:<rel>`）的 LF SHA-256；
  Windows CRLF checkout 不再改变期望（`mcp-workflow-8e12a9d.results.json`
  的 LF blob SHA-256 为 `0f1d535f...`，Windows CRLF  checkout 为旧 d5e677...）；
  同时保存并断言 smoke run 前后 working tree 文件 bytes 不变（不修改旧归档）。
- **归档重绑范围**：4 份结果归档仅更新 `identity.harness_sha256`、
  `identity.build_fingerprint_sha256` 及 `query_manifest.bindings.harness_sha256`/
  `query_manifest.digest_sha256`（canonical digest 规则不变，manifest queries
  列表与所有 queries/results/requests/controls/corpus 内容逐字节不变）；
  verifier 严格要求 manifest binding 等于当前 harness identity，不设历史
  binding 豁免；preflight 文件 bytes 不变。
- 输出/scratch 强制在隔离目录，不写旧归档；测试内嵌旧 `docs/data` 47 个文件
  的 Git blob LF SHA-256，并断言 Git blob 与工作树 snapshot 不变。

## 实际结果（公开脱敏归档）

归档文件（`docs/data/`；10k/100k/Linux/smoke 原始实测事件与 query 结果内容
未变，仅重绑 harness/build fingerprint 与 query_manifest binding/digest 身份
并重算派生指纹）：

| 文件 | bytes | SHA-256 |
|---|---:|---|
| `navigation-scale-10k-81f9a96.results.json` | 1,212,980 | `e8a97bf89fa02f6fe573693c0d4bef3f27a9f37e74e64de2bf0a88dd6685a9c0` |
| `navigation-scale-100k-81f9a96.results.json` | 1,558,952 | `71a508659766b281b46f92aae2884683b250de0bd494cea4f5ecf94599fad191` |
| `navigation-scale-linux-v6.12-sched-81f9a96.results.json` | 530,372 | `90342309fd5f33fc8f87c44c2c36756926bb4b479215ff846f7c343af2b882c2` |
| `navigation-scale-git-smoke-81f9a96.results.json` | 1,038,533 | `c42850f976c8c18aa6ffb13fa541b0c32046a90e448ce44dd1f75f1623eec4c2` |
| `navigation-scale-1m-81f9a96.preflight.json` | 1,198 | `487ec8a473ef109ce4ba95e4d5fe99e5e5d19a3af7063f5c6c81e4e6a146b566` |

### 构建/索引/服务资源（实测）

| 语料 | 文件 | build wall | build 峰值 RSS | index dir bytes | generation bytes | facts bytes / files | server 启动 | warm server RSS start/peak/end KB | cold reopen 启动 / RSS peak KB |
|---|---:|---:|---:|---:|---:|---:|---:|---|---:|
| synthetic 10k | 10,000 | 8.4681 s | 79,596 KB | 35,570,301 | 21,422,680 | 13,320,212 / 10,000 | 0.1040 s | 30,680 / 33,388 / 33,368 | 0.1033 s / 33,304 |
| synthetic 100k | 100,000 | 78.7728 s | 572,684 KB | 363,529,339 | 221,130,773 | 134,202,453 / 100,000 | 0.4641 s | 110,832 / 114,168 / 114,012 | 0.4628 s / 113,932 |
| Linux v6.12 7-file Git slice | 7 | 1.3577 s | 46,792 KB | 17,318,592 | 10,011,427 | 7,249,804 / 7 | 0.0532 s | 20,840 / 21,568 / 21,568 | 0.0526 s / 20,856 |

100k build facts 为 0 hit / 100,000 miss（fresh index），10k 为 0/10,000，
Linux 为 0/7；与 index manifest `files` 逐项一致。smoke A/B 为两个独立固定代，
真实 TCP 控制中 A/B pin 与 cursor 互用均 409 `snapshot_mismatch`。

### 路由汇总（warm 20 samples/query；ms）

| 路由 | 10k queries / warm n | 10k p50 范围 | 10k p95 范围 | 10k max 范围 | 100k queries / warm n | 100k p50 范围 | 100k p95 范围 | 100k max 范围 |
|---|---:|---|---|---|---:|---|---|---|
| `/api/v1/tree` | 9 / 180 | 0.138–0.710 | 0.154–0.797 | 0.163–0.807 | 9 / 180 | 0.150–6.850 | 0.159–7.281 | 0.174–7.302 |
| `/api/v1/tree/descendants` | 5 / 100 | 0.156–0.213 | 0.179–0.239 | 0.187–0.276 | 5 / 100 | 0.163–0.217 | 0.169–0.265 | 0.172–0.275 |
| `/api/v1/file` | 6 / 120 | 0.178–0.207 | 0.195–0.241 | 0.204–0.416 | 6 / 120 | 0.159–0.186 | 0.166–0.202 | 0.177–0.230 |
| `/api/v1/files/basename` | 11 / 220 | 0.144–0.420 | 0.156–0.443 | 0.163–0.445 | 11 / 220 | 0.140–0.465 | 0.149–0.519 | 0.150–0.576 |
| `/api/v1/files/basename-prefix` | 11 / 220 | 0.140–0.223 | 0.148–0.231 | 0.158–0.237 | 11 / 220 | 0.149–0.224 | 0.154–0.234 | 0.158–0.349 |
| `/api/v1/files/prefix` | 14 / 280 | 0.146–0.412 | 0.158–0.430 | 0.167–0.436 | 14 / 280 | 0.150–0.461 | 0.159–0.518 | 0.165–0.532 |
| `/api/v1/files` | 13 / 260 | 1.003–1.561 | 1.030–1.611 | 1.035–1.626 | 13 / 260 | 10.271–14.753 | 10.677–15.752 | 10.683–16.795 |

说明：`/api/v1/file` 的 `errors=20` 全部来自一个预期 404 的 no-hit missing
查询 × 20 warm samples（oracle 期望 error），不是传输失败；其余路由 errors=0。
partial 计数对应 truncated/complete=false 页；empty 计数对应预期 200 空结果
（含 no-hit 与负控）。

### 代表查询（候选数、work、warm/cold 独立）

| query | 路由 | 10k warm p50/p95/max ms | 10k cold ms | 100k warm p50/p95/max ms | 100k cold ms | candidate 10k→100k | 公开 work |
|---|---|---:|---:|---:|---:|---|---|
| `s-tree-legacy-fanout` | tree legacy | 0.710 / 0.797 / 0.807 | 1.226 | 6.850 / 7.281 / 7.302 | 8.185 | 203 → 2,003 | unavailable（legacy 全量返回高扇出子项） |
| `s-tree-page-root` | tree page 1 | 0.175 / 0.223 / 0.239 | 0.249 | 0.182 / 0.202 / 0.272 | 0.249 | 10 → 10 | unavailable（页内 5/6 项） |
| `s-tree-page-root-cont` | tree page 2 实际续页 | 0.164 / 0.180 / 0.199 | 0.242 | 0.177 / 0.191 / 0.198 | 0.219 | 10 → 10 | unavailable |
| `s-desc-root` | descendants | 0.209 / 0.226 / 0.234 | 0.285 | 0.217 / 0.265 / 0.275 | 0.300 | 1,010 → 7,430 | probes 10→13，seq 21→21，accessed 31→34 |
| `s-desc-deep` | descendants deep | 0.213 / 0.239 / 0.276 | 0.268 | 0.213 / 0.225 / 0.225 | 0.251 | 142 → 142 | probes 10→13，seq 21，accessed 31→34 |
| `s-file-space` | file window | 0.206 / 0.226 / 0.227 | 0.294 | 0.185 / 0.199 / 0.223 | 0.392 | 6 lines → 6 lines | unavailable |
| `s-base-shared-k20` | basename K=20 | 0.233 / 0.283 / 0.319 | 0.273 | 0.234 / 0.247 / 0.250 | 0.264 | 200 → 2,000 | unavailable（truncated=true） |
| `s-bpref-shared` | basename-prefix K=20 | 0.223 / 0.231 / 0.237 | 0.362 | 0.224 / 0.234 / 0.237 | 0.278 | 200 → 2,000 | unavailable（truncated=true） |
| `s-prefix-chain` | files/prefix page 1 | 0.158 / 0.172 / 0.180 | 0.182 | 0.171 / 0.178 / 0.180 | 0.192 | 2 → 2 | probes 13→17，seq 2，accessed 15→19 |
| `s-prefix-chain-cont` | files/prefix 续页 | 0.160 / 0.178 / 0.194 | 0.172 | 0.173 / 0.210 / 0.263 | 0.174 | 2 → 2 | probes 13→17，seq 2，accessed 15→19 |
| `s-prefix-src-high` | files/prefix K=20 | 0.229 / 0.248 / 0.261 | 0.239 | 0.245 / 0.255 / 0.278 | 0.266 | 9,220 → 92,420 | probes 13→17，seq 21，accessed 34→38 |
| `s-prefix-empty` | files/prefix `prefix=` K=20 | 0.226 / 0.252 / 0.253 | 0.222 | 0.235 / 0.248 / 0.255 | 0.251 | 10,000 → 100,000 | probes 14→17，seq 21，accessed 35→38 |
| `s-files-short-a` | legacy substring `a` | 1.420 / 1.513 / 1.579 | 2.673 | 12.161 / 12.622 / 12.636 | 14.604 | 520 → 5,010 | unavailable（SQL LIKE + limit） |
| `s-files-shared` | legacy substring `shared` | 1.561 / 1.611 / 1.626 | 1.848 | 13.665 / 13.903 / 13.991 | 14.236 | 200 → 2,000 | unavailable |
| `s-files-nohit` | legacy no-hit | 1.056 / 1.120 / 1.129 | 1.111 | 11.281 / 11.712 / 11.754 | 11.141 | 0 → 0 | unavailable（empty=true 20/20） |

观察（不作统一 SLO/正收益声明）：分页 tree、basename/basename-prefix/prefix、
descendants 在 10k→100k 保持约常数 ms 与有界 work；legacy 不分页 tree
`fanout` 随直接子项 203→2,003 增长，legacy `/api/v1/files` SQL LIKE 随总文件数
约 1→10–15ms 增长。二者均按实际观测如实归档，未在本票做生产优化。

### Linux v6.12 7-file 切片（实测节选）

31 个 query 覆盖 7 条路由；warm n=20/query，cold 独立 1/query。代表值：
tree legacy `kernel/sched` p50 0.203 / p95 0.215 / max 0.219ms（cold 0.698ms，
candidate 7）；descendants root p50 0.167 / p95 0.185 / max 0.189ms（cold
0.225ms，candidate 2，work probes 2/seq 2/accessed 4）；file window `pelt.h`
p50 0.215 / p95 0.233 / max 0.237ms（cold 0.312ms，total 237 lines）；
legacy substring `kernel/sched` p50 0.229 / p95 0.251 / max 0.269ms（cold
0.296ms，7 行）。全部 31 query 的完整逐请求记录在归档文件中。

### 负控（实际 HTTP，报告中逐项归档）

- 7 条路由各发错 pin：实际 409 `snapshot_mismatch`。
- 未加 `--tree-descendants` 启动另一 loopback server 请求 descendants：实际
  409 `tree_descendant_unavailable`；启用服务用 `--bind 127.0.0.1
  --tree-descendants`，`--tree-descendants` 非 loopback bind 启动即拒绝（测试覆盖）。
- `/files/prefix` cursor 改 pin：409 `snapshot_mismatch`；同 pin 改请求 prefix：
  409 `cursor_prefix_mismatch`；`tree1:` cursor 改 pin：409 `snapshot_mismatch`。
- smoke A/B：A pin/cursor 发到 B server 均 409 `snapshot_mismatch`。

### 1M：仅资源 preflight，不虚构

`python3 tools/bench-navigation-scale.py preflight --files 1000000 --out ...`
在授权 Linux 主机实跑结果：保守规划估算（8 KiB/file + 512 MiB disk；12 KiB/file
+ 512 MiB RAM，明确标注为估算而非测量）磁盘/内存 preflight 均通过（可用资源
详情已脱敏）；`status=preflight_only`、`executed=false`，未生成
任何 1M corpus/index/query 数据，blockers 为 preflight-only 与需要显式
`--allow-1m` opt-in。`run --files 1000000` 未带 `--allow-1m` 返回 2 并只写
`preflight.json`；带 `--allow-1m` 也先过 preflight 才可能执行。本次交付实际
达到规模上限为实跑 **100k**；1M 未执行，blocker 是显式 opt-in/交付时间范围，
不是资源不足，也未外推 1M 数字。

## 复现命令

```bash
# clean release binary（Linux/WSL，现状 clean checkout）
cargo build --release --locked -p xref-cli --target x86_64-unknown-linux-musl
BIN=target/x86_64-unknown-linux-musl/release/xref
"$BIN" build-info

# 10k / 100k 合成矩阵（实际归档命令；输出必须在仓库之外；新目录自动写专用
# marker，--force 仅对 marker 身份匹配的专用输出目录生效）
XREF_OUT=/tmp/openxref-nav-10k
python3 tools/bench-navigation-scale.py run --fixture synthetic --files 10000 \
  --seed 20261229 --samples 20 --warmup 1 --cold 1 --threads 8 \
  --binary "$BIN" --out "$XREF_OUT" --force
python3 tools/bench-navigation-scale.py verify --report "$XREF_OUT/report.json" \
  --expect-binary-sha256 19595bb18a89c0fb626f94b4f5a075647a103465ef9879a2505875b2d9a80525 \
  --expect-commit 81f9a96fe35c934d23a0f86af286c5ed955cfd33
# 100k 同上，--files 100000 --out /tmp/openxref-nav-100k

# 公开 Linux v6.12 7 文件切片（从 manifest 的 source_template 下载
# kernel/sched/*.{c,h} 保留相对路径并校验 manifest SHA-256）
python3 tools/bench-navigation-scale.py run --fixture linux \
  --linux-slice-dir /path/to/linux-slice --out /tmp/openxref-nav-linux \
  --binary "$BIN" --samples 20 --warmup 1 --cold 1 --force
python3 tools/bench-navigation-scale.py verify --report /tmp/openxref-nav-linux/report.json

# 真实 Git/TCP A/B smoke（rename/same-path/wrong-pin/cross-gen controls）
python3 tools/bench-navigation-scale.py run --fixture smoke \
  --out /tmp/openxref-nav-smoke --binary "$BIN" --samples 20 --warmup 1 --cold 1 --force

# 1M 仅 preflight（从不执行 1M；执行需 --allow-1m）
python3 tools/bench-navigation-scale.py preflight --files 1000000 --out /tmp/openxref-nav-preflight

# 测试（公开真实 Git/TCP smoke + verifier 独立重算/负控 + 旧归档 bytes）
XREF_BIN="$BIN" python3 tools/test_bench_navigation_scale.py -v
```

归档报告离线复核（当前 harness SHA 固定校验）：

```bash
for f in docs/data/navigation-scale-10k-81f9a96.results.json \
         docs/data/navigation-scale-100k-81f9a96.results.json \
         docs/data/navigation-scale-linux-v6.12-sched-81f9a96.results.json \
         docs/data/navigation-scale-git-smoke-81f9a96.results.json; do
  python3 tools/bench-navigation-scale.py verify --report "$f" \
    --expect-binary-sha256 19595bb18a89c0fb626f94b4f5a075647a103465ef9879a2505875b2d9a80525 \
    --expect-commit 81f9a96fe35c934d23a0f86af286c5ed955cfd33
done
```

## 已知限制与未完成项

- 本次 review 修复后的本地验证：Windows `XREF_BIN=target/release/xref.exe
  python tools/test_bench_navigation_scale.py -q` **22 tests OK**；WSL Linux
  同测试 **22 tests OK**；4 份归档离线 verifier（expect binary SHA `19595bb...`
  / commit `81f9a96...`）全部 `ok: true`；1M 仍仅 preflight 不虚构。
- 归档 10k/100k/Linux/smoke 仅重绑 identity（harness/build fingerprint）与
  query_manifest.bindings/digest（harness binding），未重跑原始实测事件，
  也未改 manifest queries 列表及 queries/results/requests/controls/corpus
  内容；预检文件 bytes 不变。
- 合成语料不是 AOSP/真实项目；Linux 只是公开 7 文件切片，不是完整内核树。
- 测量是单机 loopback 串行真实 HTTP，不含并发/网络/生产部署 SLO；每 query
  cold/reopen 仅 1 个样本，单独记录不与 warm 混算。
- tree legacy、file window、basename、basename-prefix、legacy files 响应没有
  公开 work 字段，报告明确 `work_availability.available=false` 仅给原始语料
  oracle `candidate_count`，未伪造 work；files/prefix 与 descendants 透传的
  work 已逐请求独立复算核对。
- #235 极端长 cursor（>32 KiB 输出不可回放）是既有生产缺陷边界，本票只记录
  不修复，未将其伪造为可续页。
- 1M 只做资源 preflight（preflight 通过但按票面 opt-in/范围未执行，不提供 1M
  实测数字）；实际归档上限为 100k。
- 测试归档目标以本地/CI `XREF_BIN` 运行；公开归档报告不含本地绝对路径、
  用户名/主机名、私有 root 或日志内容。
