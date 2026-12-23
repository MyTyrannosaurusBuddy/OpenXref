# Android 17 beta3 多仓基线执行记录（#121，脱敏）

本文件只保留可公开的占位符、脱敏 ID 与汇总结果；`<AOSP_TREE>` 的真实路径、
精确 repo/revision、查询集配置、部署主机/域名与原始 JSON/日志证据全部保留在
用户授权的非公开环境，不进入公仓。

## 1. 结论摘要

- 在 `<AOSP_TREE>` 上选定 3 个独立 AOSP repo（脱敏 `repo-a`/`repo-b`/`repo-c`）
  分别建立独立单仓固定快照；3 个快照均为 clean provenance，`source_revision`
  的 `commit`/`observed_head` 与各自源树 Git HEAD 一致。
- 部署目标 `<DEPLOY_URL>` 已新建并上线，服务 `repo-a` 的固定单仓快照
  `fixed-pin-A`；真实 HTTP 200、身份、路径定位、源码窗口、xref、refs 正控与
  错 pin/缺失文件/缺参/错误方法/未知项目等负控全部通过，既有 `xnu` 项目与
  OpenGrok 根应用回归正常。
- 一次全量索引 + 一次 no-op 在同一固定输出上完成：全量 wall `109.27 s`、峰值
  RSS `512 MiB`、索引磁盘体积 `1,263,591,056 bytes`；no-op wall `0.74 s`、
  峰值 RSS `25 MiB`、`noop=true` 且 generation 不变。
- 冻结 API 轻操作与重搜索对照测量 `accounting_ok=true`、全阶段
  `busy=0/partial=0/error=0`；空载轻操作 80 请求 p50/p95 `0.642/2.047 ms`，
  并发阶段 120 轻请求 p50/p95 `5.092/25.407 ms`。
- **未完成/不声称**：全树索引与全树部署、单快照多仓统一身份（受 #33 对真实
  AOSP `.repo` stub manifest 的最小契约缺口限制，见 §4）；本票未修改
  manifest/schema/解析器/产品功能，也没有把多个 repo 拼成单仓冒充多仓。

## 2. 环境与语料预检

| 项 | 结论（脱敏） |
|---|---|
| `<AOSP_TREE>` | 存在且可读；manifest 默认 revision 为授权指定的 Android 17 beta3 revision（精确值仅存授权环境） |
| 资源/权限 | 授权账户可读源树；索引/部署输出位于独立新建项目目录；源树未改动（核验后 `git status --porcelain` 仍为空） |
| 选定语料 | 3 个独立单仓：`repo-a`（主部署）、`repo-b`、`repo-c`（身份/同名对照）；精确 repo 名称、路径与 revision 仅存授权环境 |
| 部署目标 | 新建 `<DEPLOY_URL>` 子路径；使用独立后端进程/索引/web bundle，不覆盖既有 `xnu` 项目 |

说明：完整 `<AOSP_TREE>` 顶层 `.repo/manifest.xml` 是 `<include name="default.xml"/>`
stub，实际默认 manifest 位于 `.repo/manifests/default.xml`；当前 #33 的
`parse_manifest` 将 include 解析为相对 `.repo/manifest.xml` 所在目录（`.repo/`），
因此顶层整树索引会在 manifest 加载阶段失败（详见 §4）。本轮遵循票面“不在本票
重做 manifest/schema/解析器/产品功能”的要求，改用选定的独立单仓快照探路并如实
记录缺口，没有拼接多仓。

## 3. 固定索引构建与 no-op 测量

构建命令形态（真实路径用参数提供，日志/原始证据保留在授权环境）：

```bash
RAYON_NUM_THREADS=32 XREF_TIMING=1 <XREF_BIN> index <REPO_SOURCE> -o <INDEX_DIR> --json
```

| 脱敏 repo | 固定快照 | discovered | captured/files | skipped_total | parsed | symbols | refs | 索引字节数 | 全量 wall | 全量峰值 RSS | no-op wall | no-op 峰值 RSS |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `repo-a`（部署） | `fixed-pin-A` | 9,915 | 9,830 | 85 | 5,276 | 300,586 | 1,560,034 | 1,263,591,056 | 109.27 s | 524,136 KB | 0.74 s | 25,556 KB |
| `repo-b` | `fixed-pin-B` | 1,597 | 1,276 | 321 | 879 | 33,664 | 195,166 | 134,970,505 | 13.09 s | 104,824 KB | 0.12 s | 10,928 KB |
| `repo-c` | `fixed-pin-C` | 1,470 | 1,453 | 17 | 108 | 4,191 | 20,649 | 30,971,295 | 2.32 s | 55,124 KB | 0.15 s | 10,204 KB |

- `repo-a` 跳过细分：`size=1`、`nul=82`、`encoding=2`、`other=0`；L0-only 文件
  4,554、L1 文件 5,276；includes 24,958；trigram bytes 9,199,336。
- 三次 no-op 均返回 `noop=true`、退出码 0，且各自 `CURRENT` generation 不变
  （`repo-a` `elapsed_ms=739`，`repo-b` `120`，`repo-c` `152`）。
- 构建进程使用 `RAYON_NUM_THREADS=32`；共享主机硬件细节与原始 timing/RSS
  全文只留授权环境。语料规模仅指所选冻结语料，不代表或外推全树。

## 4. 源码身份与同名路径/符号对照

对三个独立单仓快照分别查询 `/api/v1/workspace`：

| 脱敏 repo | snapshot label | `source_revision.status` | `commit`/`observed_head` 匹配各自源 HEAD | `dirty` | `kind` | `repositories[]` |
|---|---|---|---|---|---|---|
| `repo-a` | `fixed-pin-A` | `clean` | true | false | `git` | `[]` |
| `repo-b` | `fixed-pin-B` | `clean` | true | false | `git` | `[]` |
| `repo-c` | `fixed-pin-C` | `clean` | true | false | `git` | `[]` |

对照结果：

- **同名相对路径**：相对路径代号 `path-code-01`（真实映射在授权环境）在三个独立
  快照中均存在；三次 `/api/v1/file` 响应的前 10 行均与各自 repo 的源文件逐字节
  一致（响应文本 SHA-256 = 源文件对应窗口 SHA-256），且三个响应哈希互不相同。
- **同名符号**：符号查询代号 `sym-code-01`（真实查询在授权环境）在三个独立快照中
  均返回符号结果；抽样结果的路径均存在于各自源 repo，`symbol_id` 属于各自
  snapshot 的符号空间。
- **结论边界**：以上证明的是“三个独立单仓快照内，路径/符号内容与各自 repo/
  revision 身份绑定正确”；**不能**证明单一快照内多个 repo 的同名路径/符号归属。

**#33 可执行的最小契约（记录，不在本票修改；作为后续 #33 子票的直接输入）**：

1. **repo 根 manifest 的 `<include name=...>` 解析基准**：repo 约定下
   `.repo/manifest.xml` 中的 include 相对 manifest 目录解析；真实
   `<AOSP_TREE>/.repo/manifest.xml` 为 `<include name="default.xml"/>` stub，
   实际文件存在 `.repo/manifests/default.xml`，`.repo/default.xml` 不存在；当前
   `parse_manifest` 以包括文件父目录（`.repo/`）为基准，整树顶层索引在 manifest
   加载阶段失败，无法产出按 mount 的 `workspace_repositories`。
   **最小验收输入**：以顶层 `<AOSP_TREE>` 为 root 的索引能解析默认 manifest
   include 链并产出按 mount 排序/区分同名项目的 `workspace_repositories`
   （缺文件/缺 Git/无法验证的 mount 仍显式 unknown，不读 live Git）；本轮不要求
   全树索引必须完成，但不能在 manifest 加载阶段整体失败。
2. **按 manifest 选取项目子集作为单个多仓 workspace 快照的能力**：当前单仓根
   没有 `.repo` 映射，`/api/v1/workspace` 按契约返回 `repositories=[]` 仅根
   `source_revision`，没有“从 manifest 项目列表选定子集”的入口。
   **最小验收输入**：提供参数/配置选择 manifest 中若干项目（真实子集清单留授权
   环境，占位符/参数接收）并从同一快照产出按 mount 的 `workspace_repositories`；
   同一快照内 2+ 个 repo 各自 clean revision 可验证、同名相对路径/符号绑定到
   各自 repo/revision（含移动/新增/删除、同名 project 跨 mount 区分），缺/错
   pin 不回落 CURRENT；单仓根 `repositories=[]` 语义保持不变。
3. 未在本票修改 `repo.rs`/schema/parser 或伪造 `.repo` manifest；未把多仓拼成
   单仓冒充。

## 5. `<DEPLOY_URL>` 部署验收

部署使用独立二进制/索引/静态目录（均基于主仓固定 SHA `8cb99379b32787fa7701dab53701f20c67e39020`，
binary `dirty=false`、format 22、builder commit 与 binary 一致），在授权环境配置
共享反向代理新增项目映射，并重启一次共享 Tomcat（重启后既有 OpenGrok 根与 `xnu`
均回归 200）。不修改既有 `xnu` 索引/二进制/web。

| 检查 | 实际结果 |
|---|---|
| `GET <DEPLOY_URL>/`（HTML） | 200；项目 base 资源引用正确（`/openxref/<PROJECT>/assets/...`） |
| 静态 JS asset | 200，821,854 bytes |
| `GET <DEPLOY_URL>/api/v1/health` | 200，`status=ok`、`ready=true`、`failed_checks=[]`、`workers=64`、`queue_timeout_ms=10000`、`snapshot_id=fixed-pin-A` |
| `/api/v1/stats` | 200；与 `fixed-pin-A` 构建计数一致（files 9,830 / symbols 300,586 / refs 1,560,034） |
| `/api/v1/workspace?snapshot_id=fixed-pin-A` | 200；`source_revision.status=clean`、`commit=observed_head=repo-a HEAD`、`dirty=false`、`kind=git`、`repositories=[]` |
| 路径定位 `/api/v1/tree?path=<rel-dir>&depth=1` | 200；271 entries，含目标文件/目录 |
| 源码窗口 `/api/v1/file?path=<rel-file>&start_line=0&end_line=20` | 200；20 lines / total 181 / lang `c++`；响应文本与源文件前 20 行 SHA-256 一致 |
| xref `/api/v1/xref?path=<rel-file>&line=<0-based>&character=<utf16>` | 200；`status=resolved`、`primary_symbol_id` 与预期候选一致、`targets>=1` |
| refs `/api/v1/refs?symbol_id=<id>&limit=20` | 200；首屏 20 条、`next_cursor` 存在（正常分页），`evidence_partial` 非 true、无 budget 阻断 |
| 重搜索 `/api/v1/search?q=<frozen>&limit=50` | 200；28 hits、`complete=true`、`truncated=false` |
| 负控：错 `snapshot_id`（file/workspace） | 409 `snapshot_mismatch`、`retryable=false`，不回退 CURRENT |
| 负控：不存在文件 | 404 `not_found`、`retryable=false` |
| 负控：缺少必填 `path` | 400 `bad_request`、`retryable=false` |
| 负控：经代理 `POST /api/v1/search` | 405（代理方法白名单） |
| 负控：未知项目 `/openxref/<unknown>/` | 404 |
| 负控：旧的无项目前缀 `/openxref/api/v1/stats` | 404 |
| 未知 GET API 路径 | 200 静态 SPA HTML（非 API JSON），未暴露数据 |
| 既有项目回归 | `xnu` health 200、`ready=true`；`/openxref/` 项目选择页 200 且包含新项目；OpenGrok 根 `/` 200 |
| 源树洁净 | 全部验收查询后源 repo `git status --porcelain` 为空 |
| 部署 manifest | `source_metadata_match=true`、`artifact_bytes_verified=true`、`web_served_verified=true`、`disk_live_consistent=true`；`war_verified=false`（仅 WAR 磁盘哈希） |

验收条件说明：部署主机系统 CA 信任库未包含该内网 TLS 颁发链，HTTPS 状态/内容
核验通过 `curl -k`/未校验 SSL context 完成，同时直连 Tomcat loopback HTTP 端口
复核 200 与相同身份/内容；以上 200、身份、内容哈希与负控均为实测，不把时延数字
当作通过依据。

## 6. 冻结 API 轻操作与重搜索对照（性能）

Harness：`tools/bench-frozen-api.py`；配置模板：`docs/data/aosp-frozen-api-config.template.json`
（真实查询配置/快照 ID/路径代号映射在授权环境）。测量在部署主机本地 loopback
的常驻 warm server 上进行，固定加载 `fixed-pin-A`，未改服务默认配置
（HTTP `workers=64`、`queue_timeout_ms=10000`）；测量期间无其他受控重负载；
未清空 OS/进程缓存（warm）。每次请求用客户端 `time.perf_counter()` 包裹至 JSON
解析完成，百分位为 nearest-rank；成功/忙/部分/错误分开统计；所有阶段
`planned_requests == accounted_requests`。

轻操作固定为 4 个端点（路径定位 `/api/v1/tree`、源码窗口 `/api/v1/file`、点位
`/api/v1/xref`、首屏 `/api/v1/refs`，均带固定 `snapshot_id`）；重搜索固定为一个
`/api/v1/search?...&limit=50`（查询代号 `sq-code-01`）。

| 阶段 | 并发/负载 | 请求数 | success / busy / partial / error | p50 ms | p95 ms | p99 ms |
|---|---|---:|---|---:|---:|---:|
| `light_alone`（空载轻操作） | light=1 | 80 | 80 / 0 / 0 / 0 | 0.642 | 2.047 | 2.095 |
| `heavy_alone`（重搜索空载） | heavy=1 | 20 | 20 / 0 / 0 / 0 | 22.927 | 23.692 | 24.112 |
| `mixed_light`（并发轻操作） | light=4 + heavy=8 | 120 | 120 / 0 / 0 / 0 | 5.092 | 25.407 | 30.370 |
| `mixed_heavy`（并发重搜索） | heavy=8 | 48 | 48 / 0 / 0 / 0 | 54.150 | 59.122 | 59.619 |
| `recovery`（撤重后轻操作） | light=1 | 40 | 40 / 0 / 0 / 0 | 0.779 | 2.363 | 2.434 |

按端点轻操作（`light_alone` / `mixed_light`，各端点样本数 20 / 30）：

| 端点（kind） | empty：p50 / p95 ms | mixed：p50 / p95 ms |
|---|---|---|
| tree（路径定位） | 0.442 / 0.543 | 3.892 / 5.356 |
| file（源码窗口） | 0.391 / 0.454 | 1.352 / 1.818 |
| xref（点位） | 0.666 / 0.702 | 5.992 / 9.123 |
| refs（引用首屏） | 1.990 / 2.094 | 21.088 / 30.370 |
| search（重搜索） | 22.927 / 23.692（20 样本） | 54.150 / 59.122（48 样本） |

- 并发重叠：mixed 轻窗口 `254.709 ms`；mixed 重搜索 48 条中，窗口前完成 8、
  窗口内完成 32、窗口后 8（分桶合计 48）。
- 并发健康采样：15 个样本，`active_jobs_max=12`、`available_workers_min=52`、
  `overloaded=0`、`ready_false=0`；结束后 health 200 `ready=true`、
  `failed_checks=[]`。
- 口径限制：以上是授权环境共享 Linux 主机本地 loopback 的当前固定语料基线，
  不是 SLO，不含 HTTPS 代理/Tomcat 跳数，不外推全树或线上并发。

## 7. 脱敏可复跑命令

```bash
# 1) harness 自身回归测试（本地 mock HTTP，无需私有数据）
python3 tools/test_bench_frozen_api.py -v

# 2) 对已部署/本地只读服务复跑冻结负载（配置由运营方按模板提供，含真实占位符值）
python3 tools/bench-frozen-api.py \
  --base-url <BASE_URL> \
  --config <operator-frozen-config.json> \
  --out <results.json> \
  --light-rounds 20 --heavy-rounds 20 \
  --mixed-light-rounds 30 --recovery-rounds 10 \
  --light-concurrency 1 --heavy-concurrency 1 \
  --mixed-light-concurrency 4 --mixed-heavy-concurrency 8 \
  --health-interval-ms 20 \
  --env-condition "<condition-label>"
```

配置模板字段：`light[]`（`label`/`kind`/`path`）与 `heavy[]`（`label`/`kind`/`path`）
均需指向 `/api/v1/...`；`kind` 取 `tree`/`file`/`xref`/`refs`/`search`。

## 8. 实际完成范围与未完成条件

**已完成**：

- 选定 3 个独立 AOSP repo 单仓快照，完成源 revision 身份、同名路径内容一致性与
  同名符号绑定核验；
- 主部署固定快照完成全量 build + no-op，并记录 wall/峰值 RSS/索引字节/文件/
  符号/refs/跳过计数；
- 在授权环境新建 `<DEPLOY_URL>` 子路径并上线选定单仓固定快照，完成正控
  （HTTP 200、health、identity、tree/file/xref/refs/search）与负控（错 pin、
  缺失文件、缺参、405、未知项目、旧无前缀 API），既有 `xnu`/OpenGrok 回归正常；
- 完成冻结 API 轻操作/重搜索空载与并发测量（含记账、健康采样与恢复）；
- 提交脱敏 harness + 回归测试 + 配置模板 + 本执行记录，并在 CI 运行 harness 测试。

**未完成/明确限制**：

- 未索引/部署 `<AOSP_TREE>` 全树，也未完成全量多仓统一快照；
- 单快照多仓同名路径/符号归属因 §4 的 #33 可执行最小契约未满足而未证明，且本票
  按要求未改 manifest/schema/解析器/产品功能，不拼接多仓冒充；
- **部署主机 TLS 环境限制**：部署主机 CA 信任库缺内网 TLS 颁发链，HTTPS 200 与
  内容核验使用 `curl -k`/未校验 SSL context 完成（另有直连 Tomcat loopback HTTP
  200 复核相同身份/内容）；完整 HTTPS 证书链校验未在部署主机完成，不能视为完整
  HTTPS/TLS 链校验已通过；
- 未编译 AOSP、未导入真实 Soong SCIP、未做 OpenGrok 对照、不承诺 SLO（票面外）；
- 真实部署域名/主机/路径/精确私有 revision/查询配置/原始证据只保留在用户授权的
  非公开环境，公仓与 CI 不包含这些坐标或源码内容。
