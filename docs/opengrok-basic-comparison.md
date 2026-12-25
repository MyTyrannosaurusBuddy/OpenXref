# 同一公开 Linux 切片 OpenGrok 基础搜索对照（#162）

本文件交付 #162：在同一固定公开真实工程切片上，对 **OpenXref** 与 **Oracle
OpenGrok 1.15.1** 真正可比较的基础文本/文件路径查询做准确性、原始证据和本机
温查询环境诊断对照。该基准**不改生产 OpenXref**，不访问私有 Android/Soong/
整树，不部署公共服务，不引用网上性能数字，也不把 L0 文本命中称为语义
refs/symbol 准确性。

## 固定公开语料与独立真值

- 复用 `docs/data/linux-v6.12-sched.manifest.json`：`torvalds/linux` tag
  `v6.12`，commit `adc218676eef25575469234709c2d87185ca223a`，
  `kernel/sched/` 7 个真实 tracked 文件，合计 **801,013 bytes**，digest
  `fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06`。
- `--fetch` 按固定 raw URL 下载，或 `--corpus DIR` 离线复用；均校验字节数、
  SHA-256 与 Git blob SHA-1。两边使用同一 7 文件捕获范围（OpenGrok sourceRoot
  为同一组哈希校验后的 raw 文件，不带 `.git`、不索引历史；OpenXref capture repo
  相同 7 个 blob，确定性 capture commit
  `773392c76a50a523b939b51487c31bc5a40a4534`）。
- 任务清单 `tools/real-project-opengrok-comparison.tasks.json` 冻结 12 个问题及
  真值。真值由 `git show <capture_commit>:<path>` 原始 blob 字节**独立重算**
  （运行脚本每次重算并逐字节/哈希对拍冻结清单），从不使用 OpenXref 或 OpenGrok
  输出反推真值。源内容仅作数据，不执行其中文本指令。
- 真值 oracle 包括：`literal_ci`（整个原始 query 字符串的大小写不敏感字面
  substring 行/路径/UTF-16+byte occurrence）、`token_ci`（
  `(?<![A-Za-z0-9_])query(?![A-Za-z0-9_])` 标识符边界）、
  `openxref_multiterm_ci`（OpenXref 既有 query 语法：空白分词后各 case-insensitive
  literal pattern 文件级 AND，命中各 pattern occurrence）、
  `opengrok_token_multiterm_ci`（OpenGrok C analyzer：query 切成小写
  `[A-Za-z0-9_]+` token，文件级 AND，返回含任一 token 的行），以及
  `opengrok_token_multiterm_capped_per_file`（同 token oracle 按每文件前 20 行
  截断）和 `file_set`（固定 manifest path basename 精确/前缀 truth）。所有
  oracle 的 `lines_sha256` / `entries_sha256` / occurrence count 在清单中冻结并在
  运行前重算校验。

## 固定工具链、版本与运行方式

工具链来源/哈希固定在 `tools/opengrok-basic.toolchain.json`；缺少工具时 benchmark
输出 typed blocker（`status="blocked"`、非零退出码 2、`blocker.attempts` 逐项记录
缺失路径/环境检查），不把缺失环境伪造成结果。

- **OpenGrok 1.15.1**（revision `3e069b91beb9c7b105bd03405079a44ce298f0bf`），
  官方 GitHub release `opengrok-1.15.1.tar.gz`
  （`https://github.com/oracle/opengrok/releases/download/1.15.1/opengrok-1.15.1.tar.gz`，
  94,489,639 B，SHA-256 `c490ca63c8714987ff7b6263f384597fa389ffb34b49090a242bc5477ec9e4b5`）；
  实际 `lib/opengrok.jar` SHA-256
  `a6b3b97fadb08bfdfa5adc481c42aa8db274f8d8be3018e9cc243c72e66fc376`，
  `lib/source.war` SHA-256
  `2fb576bc464b307a5cd78b4ae0b6a90a5e1f248f894a926a8893fdf3ccb2c8f8`。
- **Apache Tomcat 10.1.62**，官方 archive
  `apache-tomcat-10.1.62.zip`
  （`https://archive.apache.org/dist/tomcat/tomcat-10/v10.1.62/bin/apache-tomcat-10.1.62.zip`，
  15,292,448 B，SHA-256 `6786ffd97dc0d3f7776bd0aa4ae3dcf9a2e0f77c92414e72579bfe36271a50b1`；
  `lib/catalina.jar` SHA-256
  `95c690953cba0227c7c558bbf4f8e73b61db2407f3c625b727bec1c204d70609`）。
  每次运行把 Tomcat 复制到独立临时目录：解压 pinned `source.war` 到临时
  `webapps/source`，仅在该临时副本中把 `WEB-INF/web.xml` 的 `CONFIGURATION`
  指向临时 `etc/configuration.xml`、把 `conf/server.xml` HTTP connector 改为临时
  free port + `address="127.0.0.1"`、关闭 shutdown port；默认 Tomcat webapps 仅在
  临时副本中移除。不修改工具链原件或生产部署。
- **Universal Ctags 6.2.1（双 profile，禁止来源冒充）**：
  - `windows_msys2_reference`（本归档 Windows 真实运行 profile）：MSYS2 官方包
    `mingw-w64-x86_64-ctags-6.2.1-2-any.pkg.tar.zst`（971,876 B，SHA-256
    `3c15cd20c4c0033d484f15256f0205e1b8aa8f5532bc8a4d9d6de39d46129ee1`，另 10 个
    固定依赖包见 toolchain manifest）；严格固定 `ctags.exe` SHA-256
    `499bf496bbdb71aed4c37033d57d1c07c388c7e5aa3f5da5b16d0652db9210cd`；报告必须
    记录 `source_attribution=msys2_packages` 与完整 11 包 provenance，不允许声称
    native source archive。
  - `posix_native_source`（POSIX native 构建 profile）：官方源码 release
    `universal-ctags-6.2.1.tar.gz`
    （`https://github.com/universal-ctags/ctags/releases/download/v6.2.1/universal-ctags-6.2.1.tar.gz`，
    3,122,094 B，SHA-256
    `2c63efe9e0e083dc50e6fdd8c5414781cc8873d8c8940cf553c01870ed962f8c`）仅作为明确标注的参考来源；
    runner 仅接受 `Universal Ctags 6.2.1` 且 `--version` 含 `Compiled:` /
    `Optional compiled features:` 的 native 二进制，`packages=[]`。默认记录
    **实际观察到的 `--ctags` 路径（launcher/executable）** 的 SHA-256/bytes、
    `is_script_wrapper`（shebang 检测）、完整 version output 与 source archive，
    `source_attribution=observed_native_binary_reference_source_unverified`，
    `source_archive_verification.status=reference_only_not_independently_verified`，
    明确不声称该路径来自 pinned 官方源码归档；不要求跨平台 executable hash 相同。
    只有显式传入 `--ctags-source-evidence <evidence.json>`，且 evidence 绑定实际
    observed executable hash/bytes、`source_archive_file` 本地归档文件被 runner 实际读取且
    SHA-256/bytes 等于 pinned 归档、`build_method` 非空时，才记
    `source_attribution=local_source_build_evidence_matched`、
    `source_archive_verification.status=matched_local_source_build_evidence` 并保留
    evidence 文件 hash/bytes；脚本 wrapper/forwarder 不允许声称 matched local evidence。
    verifier 与 runner 同规则：接受未验证 observed-launcher 语义但拒绝未提供 evidence 就声称
    `universal_ctags_source_release`、缺/错本地归档文件绑定、evidence 与 executable 错配、
    wrapper 声称已匹配、native profile 冒充 MSYS2 包或 Windows profile 冒充 native 源码；
    未知/缺失 profile 在运行前 typed blocker。两者 `--version` 首行均为
    `Universal Ctags 6.2.1, Copyright (C) 2015-2025 Universal Ctags Team`。
- **JDK 21**：Adoptium Temurin `21.0.10+7-LTS`（Windows x64，`java -version` 完整
  输出固定在 toolchain manifest/report）；OpenGrok indexer 日志报告
  `Java version: 21.0.10+7-LTS`、`OpenGrok v1.15.1 rev 3e069b91...`。
- **OpenGrok indexer/run**：临时 sourceRoot 7 文件，临时 dataRoot/config，命令模板
  `java -jar <opengrok.jar> -c <ctags> -s <sourceRoot> -d <dataRoot> -v -W
  <configuration.xml>`；无 history（`history_enabled=false`）、无 projects 模式、
  无 SCM history；索引后启动临时 Tomcat，等待
  `/source/api/v1/system/ping` 200；查询走真实 loopback
  `GET /source/api/v1/search?full=...|path=...`。
- **OpenXref**：clean binary version `0.1.0`，build commit
  `8dfdec541ea0c9253ab2827664d664786cb89afd`，`dirty=false`，index format
  `22`，size `21,292,544` B，SHA-256
  `09e920f14b5c82f1e88e3916f7719de6affdc6965220bace27532b0040d5f171`
  （由 clean baseline `8dfdec5` worktree 构建；报告运行时仓库 HEAD 记录为
  `f16e25f5830ab175476fd05a08515763af10b6da`）；临时 `xref index` 后启动临时
  `xref serve --snapshot <pin> --bind 127.0.0.1`；归档 pin
  `gen-1798179985019`；查询走 `/api/v1/search` 或
  `/api/v1/files/basename` / `/api/v1/files/basename-prefix`（显式 `snapshot_id`）。
  - **固定 binary/build identity 绑定**：toolchain manifest 固定 baseline commit
    `8dfdec5...`、version `0.1.0`、index format `22`、生产树指纹
    `baseline_production_tree_sha256=78fd9713...f843848`（`git ls-tree -r --full-tree
    <commit> -- crates Cargo.toml Cargo.lock` 输出的 SHA-256）、Windows reference binary
    SHA-256/size（`09e920...` / `21,292,544`）。报告必须含 `binary.build_binding`：
    - baseline commit 构建记 `kind=baseline_commit_build`；
    - 其它 clean commit 的 fresh actual build（例如当前 main 仅含 tools/docs 改动）：
      runner **直接以 `build_info.commit` 所指 Git commit 对象**（不是当前 checkout）
      执行 `git cat-file -e` 与 `git ls-tree` 计算生产树指纹，并 `git diff --quiet
      baseline build_commit -- crates Cargo.toml Cargo.lock`，要求指纹等于 manifest 固定值；
      缺对象/树不符 → typed `binary_binding_invalid` 拒绝；通过后记
      `kind=fresh_clean_build_same_production_tree`、实际 `binary_build_commit`、
      `binary_sha256`/`binary_size`、`production_tree_sha256`、
      `production_tree_compare.{baseline_tree_sha256,build_tree_sha256,git_diff_exit_code}`；
    - verifier 对 fresh build **独立运行 git ls-tree** 验证该 commit 对象的生产树指纹等于固定
      常量（缺对象/不符拒绝），不只信任报告自报 bool/sha；对 pinned Windows reference
      binary 的 sha256/size，runner 与 verifier 都要求 `binary_build_commit == baseline`；
    - 拒绝 40 个 0 的 build/capture commit、把 index format 改为非 22、或任何不一致的
      build_binding。
  - 固定切片 capture commit 要求等于确定性值
    `773392c76a50a523b939b51487c31bc5a40a4534`（`corpus.capture_commit_expected`），
    runner 与 verifier 都拒绝其它值/全 0；**`--warmup` 至少为 1**（至少 1 次丢弃
    warmup pass 是本基准必要口径），runner 直接拒绝 `--warmup 0`，verifier 也拒绝
    报告 `benchmark.warmup=0` 或 `warm_repeats.warmup_passes=0`。
  - 归档保留原 Windows 真实运行数字（索引/启动/延迟/响应 bytes/查询结果均未改写）；
    新增/补齐 `toolchain.profile`、`ctags.profile`、`ctags.source_attribution`、
    `sources.ctags_profile/sources.ctags_source_attribution/sources.ctags_source_archive` 与
    `binary.build_binding`（含 `production_tree_sha256` / `production_tree_compare`）
    合同字段，使 runner 与 verifier 对 Windows reference profile 使用同一规则。
- 运行环境：Windows 11 AMD64、Python 3.12.10；所有 capture/index/data/Tomcat/
  config/source 都在临时目录，结束时停止进程并清理；不写生产目录/索引/源码。

## 冻结 12 个查询与对照结果

归档：`docs/data/opengrok-linux-v6.12-8dfdec5.results.json`
（schema `openxref-opengrok-basic-comparison-benchmark-v1`，1,247,997 B；原 Windows
真实查询/计时/字节数字保留，仅补齐上述 profile/build_binding 合同元数据）。
归纳：**7 个真正可比较查询全部与 raw git-blob 真值一致（7/7 matched）**；
**5 个语义不等价/错误查询明确标 `non_equivalent_* / unsupported`，各自只对
自己的已记录语义 oracle 校验，不伪造等价召回**；含 1 个 no-hit 负控、1 个
OpenXref 返回上限 partial（20/184）、1 个 OpenGrok per-file cap（61/194）、
1 个 OpenGrok HTTP 400 语法错误。

| query id | 原始查询/端点 | 语义关系 | 独立 raw git 真值 | OpenXref 返回 | OpenGrok 返回 | 分类/结论 |
|---|---|---|---|---|---|---|
| `literal_detach_tasks` | q `detach_tasks`；OG `full=detach_tasks` | `equivalent_line_set` | `literal_ci`: 7 lines / 7 occ | 200；7 hits / 7 lines | 200；7 lines / 1 doc | `equivalent_correct`（7/7） |
| `literal_sugov_update_single_freq` | q `sugov_update_single_freq`；OG `full=...` | `equivalent_line_set` | `literal_ci`: 3 / 3 | 200；3 / 3 | 200；3 / 1 doc | `equivalent_correct` |
| `literal_config_smp_upper` | q `CONFIG_SMP`；OG `full=CONFIG_SMP` | `equivalent_line_set` | `literal_ci`: 122 / 122 | 200；122 / 122 | 200；122 / 4 docs | `equivalent_correct` |
| `case_variant_config_smp_lower` | q `config_smp`（大小写差异） | `equivalent_line_set` | `literal_ci`: 122 / 122（CI） | 200；122 / 122 | 200；122 / 4 docs | `equivalent_correct`（两者默认均大小写不敏感） |
| `literal_no_hit` | q `NO_SUCH_LITERAL_OPENGROK_BENCH_162` | `equivalent_line_set` | `literal_ci`: 0 / 0 | 200；0 / 0 complete=true | 200；0 / 0 docs | `equivalent_correct` no-hit 负控 |
| `token_boundary_pick_next_task_fair` | q `pick_next_task_fair` | `non_equivalent_tokenization` | `literal_ci`: 8 / 8；`token_ci`: 6 | 200；8 hits / 8 lines（substring） | 200；6 lines / 3 docs（token） | `non_equivalent_tokenization`；仅 OpenXref 多 2 行（fair.c 8965/13580），不支持直接等价召回 |
| `substring_vs_token_update_load_avg` | q `update_load_avg` | `non_equivalent_tokenization` | `literal_ci`: 43 / 43；`token_ci`: 20 | 200；43 / 43（substring） | 200；20 / 1 doc（token） | `non_equivalent_tokenization`；OpenXref 多 23 行（`__update_load_avg` 等变体） |
| `space_multiterm_static_void_sugov` | q `static void sugov_update_single_freq`（空格） | `non_equivalent_space_multiterm` | 整 phrase `literal_ci`: 1 / 1；OpenXref multi-term oracle 49 lines/72 occ；OpenGrok token multi 48 lines | 200；72 hits / 49 lines | 200；48 lines / 1 doc | `non_equivalent_space_multiterm`；两者均为空白分词 AND，非整 phrase；OpenXref 多 1 行（cpufreq_schedutil.c:624） |
| `punctuation_include_return_cap` | q `#include`；OX limit=20，OG maxhitsperfile=20 | `non_equivalent_punctuation_return_cap` | `literal_ci`: 184 / 184；OG token include 全量 194 lines，capped20 oracle 61 lines | 200；**20 hits / 20 lines, complete=false, truncated=true, next_offset=20** | 200；**61 lines / 4 docs**（20/doc cap） | 非等价标点/分词 + 返回上限 partial；OG 多 41 行；不把截断当完整召回 |
| `query_syntax_error_include_linux_sched` | q `#include <linux/sched.h>`（标点+空格） | `non_equivalent_query_syntax_error` | 整 phrase `literal_ci`: 1 / 1；OpenXref multi oracle 75 lines/76 occ | 200；76 hits / 75 lines | **400 HTTP error**（Tomcat HTML 765 B，text/html） | `non_equivalent_query_syntax_error`；错误与 no-hit/0 命中明确分开 |
| `exact_filename_fair_c` | OX `/api/v1/files/basename?basename=fair.c`；OG `path=fair.c` | `equivalent_file_set_on_fixed_corpus` | `file_set`: `[kernel/sched/fair.c]` | 200；1 file（size 373040, lang c） | 200；1 doc | `equivalent_file_set_on_fixed_corpus`（仅固定语料文件集合；不泛化语义等价） |
| `candidate_filename_pelt` | OX `/api/v1/files/basename-prefix?prefix=pelt`；OG `path=pelt` | `equivalent_file_set_on_fixed_corpus` | `file_set`: `[kernel/sched/pelt.c, kernel/sched/pelt.h]`（`sched-pelt.h` 非 pelt 前缀） | 200；2 files | 200；2 docs | `equivalent_file_set_on_fixed_corpus` |

- 上述 `equivalent_line_set` 比较是行级 `(path, line1)` 集合与冻结 raw blob
  truth 的全集相等；OpenXref 的 occurrence 坐标（0-based UTF-16 character 与
  byte range）也逐个与冻结 oracle 对拍；OpenGrok 返回行号（1-based）与 path
  对拍。OpenGrok 长行 snippet 会被其 API 截断（如 `#include <linu`），该截断
  保留在原始响应/归一 `line_text` 中，不伪造为完整源码行；标签/HTML 实体归一
  后用于原始响应自洽校验。
- **文本命中不是语义 refs**：以上全部为 L0 literal/token 文本与文件路径定位；
  OpenGrok ctags 定义/symbol 与 OpenXref L1 refs/语义 resolution 不在本票比较
  范围，不声称语义准确率。

## 计时、请求/响应字节、返回上限与温热条件

- **索引时间（单独一次，非查询延迟）**：`xref index` 对 7 文件 capture repo
  **2153.515 ms**；OpenGrok indexer 对同 7 文件 **3423.155 ms**。OpenXref server
  ready **538.576 ms**；OpenGrok Tomcat webapp ready **19537.847 ms**。均记在
  `toolchain.index_ms` / `toolchain.server_start_ms`，不计入 warm 查询延迟。
- **查询延迟与温热条件**：两边独立索引并 ready 后先执行 **1 个丢弃 warmup
  pass**（全部 12 查询×两产品），随后立即 **3 个 measured warm repeats**（同一
  机器/同一 JVM/同一已加载 OpenXref snapshot，无重启、无并发；无冷缓存对照）。
  每次 repeat 跨 12 查询总查询墙钟：
  - OpenXref samples `[68.424, 164.102, 126.224]`，min/median/max =
    **68.424 / 126.224 / 164.102 ms**
  - OpenGrok samples `[232.733, 161.500, 232.699]`，min/median/max =
    **161.500 / 232.699 / 232.733 ms**

  每查询延迟（3 次 warm samples 的 min / median / max，ms）与第 0 次 repeat
  的 GET 请求 URL 字节 / 响应体字节（headers 不计）：

| query id | OpenXref latency min/median/max (ms) | OpenGrok latency min/median/max (ms) | OpenXref req_URL_B / resp_B | OpenGrok req_URL_B / resp_B |
|---|---|---|---:|---:|
| `literal_detach_tasks` | 3.577 / 3.628 / 3.765 | 13.308 / 13.329 / 36.211 | 69 / 1,983 | 72 / 835 |
| `literal_sugov_update_single_freq` | 2.533 / 2.656 / 12.583 | 6.332 / 6.800 / 21.523 | 81 / 959 | 84 / 422 |
| `literal_config_smp_upper` | 9.775 / 9.821 / 23.149 | 22.214 / 23.357 / 28.336 | 67 / 27,805 | 70 / 8,880 |
| `case_variant_config_smp_lower` | 10.102 / 10.222 / 10.253 | 24.892 / 26.588 / 44.893 | 67 / 27,805 | 70 / 8,880 |
| `literal_no_hit` | 2.106 / 24.758 / 25.425 | 4.331 / 4.332 / 27.545 | 91 / 154 | 94 / 73 |
| `token_boundary_pick_next_task_fair` | 3.833 / 14.610 / 28.653 | 22.154 / 33.943 / 39.789 | 76 / 2,289 | 79 / 801 |
| `substring_vs_token_update_load_avg` | 5.813 / 5.984 / 29.660 | 12.526 / 12.793 / 14.493 | 72 / 11,157 | 75 / 2,156 |
| `space_multiterm_static_void_sugov` | 3.123 / 3.644 / 30.136 | 6.511 / 17.726 / 23.861 | 97 / 19,640 | 100 / 5,445 |
| `punctuation_include_return_cap` | 2.022 / 2.596 / 11.235 | 15.444 / 15.765 / 17.989 | 66 / 4,612 | 71 / 5,188 |
| `query_syntax_error_include_linux_sched` | 2.703 / 3.000 / 12.988 | 3.958 / 4.233 / 4.596 | 91 / 17,188 | 94 / 765 |
| `exact_filename_fair_c` | 1.135 / 1.194 / 1.351 | 8.794 / 9.469 / 31.318 | 78 / 173 | 66 / 139 |
| `candidate_filename_pelt` | 1.210 / 18.261 / 21.246 | 4.224 / 4.734 / 18.621 | 81 / 244 | 64 / 206 |

- **字节口径**：所有查询均为 GET；`request_body_bytes=0`，另记录实际发送的
  `request_url_bytes`（path+query UTF-8 字节）；`response_body_bytes` 是真实
  loopback HTTP 响应 decoded body 精确字节（不含 header）；每 repeat 记录
  `response_body_sha256`，并把每 repeat 原始 UTF-8 响应体（JSON 或 Tomcat
  error HTML）纳入报告（第 0 次在 `raw_response`，后续在 repeat `raw_body_text`），
  verifier 独立重解析每个原始响应、核对 sha/bytes 与归一结果一致。OpenGrok
  JSON 的 `time` 字段每次变化，但归一结果 require 在 3 次 repeat 中一致。
  未估算 token，不把字节数当 token。
- **返回上限**：OpenXref `/search` limit 最大 200，本归档 query 9 显式 limit=20
  返回 20/184 并记录 `complete=false, truncated=true, next_offset=20`，其余
  查询均完整（最大 122 hits）。OpenGrok 固定 `maxresults=1000`（文档上限），
  默认 `maxhitsperfile=0`；query 9 显式 `maxhitsperfile=20` 返回 61/194 行并记录
  独立 capped oracle，不当作完整召回。两者返回计数与 raw truth 总数分开记录。
- **错误**：query 10 OpenGrok 返回 HTTP 400 + Tomcat HTML error body 765 B
  （`content_type=text/html;charset=utf-8`），报告保存原始 body/sha/字节并标
  `error.kind=opengrok_query_syntax_error`；不是 no-hit。OpenXref 所有查询 200；
  无网络/连接异常。
- 仅作本机温查询环境诊断基线，**不是生产 SLO，不是全树/并发/冷缓存/人类 UI
  基准，不宣称全树领先或 OpenGrok 整体性能**。

## 报告验证器与测试

- `tools/verify_opengrok_comparison_report.py` fail-closed 校验：
  - 冻结 query manifest 与 toolchain manifest 内部完整性（oracle line/occurrence
    hash/count、corpus/toolchain 版本与来源）；report 必须精确 12 query id/顺序，
    truth/request/semantics/comparison_kind 与冻结清单逐字段相等。
  - corpus commit/7 文件 hashes/digest、capture commit/raw git-show truth 声明；
    clean binary build-info (`dirty=false`, 40-hex commit)、toolchain 固定
    OpenGrok 1.15.1/rev、Tomcat 10.1.62、Universal Ctags 6.2.1、JDK 21 参考
    version/output、所有 pinned jar/war/catalina/ctags/package 哈希与来源/
    run_method 逐项对拍；indexer 日志/hash/config/options/history=false/7 文件、
    temp webapp loopback 声明、index/server timing、pin。
  - 每产品每 repeat 精确 request target/params（OpenXref 必须带报告 pin；
    OpenGrok 参数固定）、request URL/body bytes、status、response body
    bytes/sha、return_limits、normalized counts/hash、raw response 独立解析
    与归一结果相等（第 0 次 raw_response、重复 raw_body_text 逐次校验）、预期
    HTTP 400 错误字段；OpenXref hits/occurrence 与 OpenGrok line/path 集合分别
    与冻结 raw blob oracle 核对；OpenGrok cap/truncation 与不完整声明。
  - comparable 7 query 要求两产品行/文件集合与共同 oracle 相等、missing/extra
    空、classification/equivalent=true；non-equivalent 5 query 要求
    `equivalent=false, unsupported=true`、classification 精确、各自匹配自己的
    oracle、difference 计数/sample/sha 与冻结 oracle 推导一致；partial 仅 query 9；
    错误 query 不计等价匹配。
  - 逐 query latency 与 response bytes/normalized hash samples 聚合 min/median/
    max、跨 query repeat totals、summary、warm 条件、字节/上限定义、limitations
    边界全部一致；缺失/额外/乱序 query、错 corpus/binary/toolchain/pin、改原始
    响应但不同步归一、删/增/改 hits/lines/files、伪造 counts/timing/aggregate、
    改 classification/differences/limitations 等均返回 typed JSON 错误与非零
    退出码。
- `tools/test_bench_opengrok_basic.py` 共 **33 tests**：真实归档通过验证器
  （12 queries / 36 query-repeat / 72 product-repeat / 7 comparable matched /
  5 non-equivalent / 1 expected HTTP error / 1 truncated），另有 manifest truth
  篡改、缺失/额外/乱序 query、corpus/binary/toolchain/pin 篡改、request target/
  params/bytes 篡改、raw response/normalized/repeat 篡改、结果/返回上限/错误
  篡改、comparison/differences 篡改、timing/aggregate/summary/limitations 篡改、
  warmup=0/warmup_passes=0、capture_commit 40 个 0、binary commit 40 个 0、
  binary+index format 同时改 1、build_binding/fresh-clean-build 绑定与 kind
  篡改；**真实 Git commit 对象** runner/verifier 负控（生产树不同的真实 commit、
  缺 Git 对象、reference sha/size 改标 fresh commit；HEAD 合法 fresh same-tree
  正控 + runner baseline reference 正控）；native ctags profile 正控（默认 observed
  launcher/forwarder 明确未验证 + 显式 local evidence 匹配正控）+ 冒充 MSYS2/
  旧 `universal_ctags_source_release`/错 source archive/缺 build features/零 hash/
  profile 标签不符/Windows 冒充 native/未验证带 evidence/wrapper 声称已匹配/
  缺本地归档文件绑定/错归档 hash/evidence executable 错配/launcher 错配/sources
  attribution 不一致等负控；CLI 退出码与 JSON、benchmark `--out` 既有文件/
  dangling symlink/existing-file symlink 拒绝、非法 repeats/`--warmup 0`/缺 parent、
  缺失工具 typed blocker + 尝试记录、错误哈希 blocker 等负控。
- CI package job 已加入离线 `OpenGrok basic comparison benchmark verifier and
  negative controls` 测试步骤（只跑 verifier/负控与归档，不下载工具、不启动
  OpenGrok/网络）。

## 实际输出

```text
$ python tools/bench-opengrok-basic.py --binary target\release\xref.exe --fetch \
  --opengrok-home <og>/opengrok-1.15.1 --tomcat-home <tc>/apache-tomcat-10.1.62 \
  --ctags <ctags>/ctags.exe --java <jdk21>/bin/java.exe \
  --repeats 3 --warmup 1 --out docs/data/opengrok-linux-v6.12-8dfdec5.results.json
report_bytes=1247997

$ python tools/verify_opengrok_comparison_report.py \
  --report docs/data/opengrok-linux-v6.12-8dfdec5.results.json
{
  "schema": "openxref-opengrok-basic-report-verification-v1",
  "ok": true,
  "status": "success",
  "query_count": 12,
  "comparable_queries": 7,
  "comparable_matched": 7,
  "non_equivalent_queries": 5,
  "expected_http_error_queries": 1,
  "truncated_queries": 1,
  "checked_query_repeats": 36,
  "checked_product_repeats": 72,
  "pin": "gen-1798179985019",
  "binary_commit": "8dfdec541ea0c9253ab2827664d664786cb89afd",
  "binary_dirty": false,
  "corpus_commit": "adc218676eef25575469234709c2d87185ca223a",
  "opengrok_version": "1.15.1",
  "ctags_version": "6.2.1",
  "java_version": "21.0.10+7-LTS"
}

$ python tools/test_bench_opengrok_basic.py -v
Ran 33 tests in 10.578s
OK
```

## 可复跑命令

```bash
# 1) 取得固定工具链（任选固定缓存目录；下载后按 toolchain manifest 校验 sha256）
#    OpenGrok 1.15.1 官方 release tar.gz 解压得到 opengrok-1.15.1/lib/{opengrok.jar,source.war}
#    Apache Tomcat 10.1.62 官方 zip 解压得到 apache-tomcat-10.1.62/
#    ctags 必须匹配 toolchain manifest 的固定 profile 之一：
#      windows_msys2_reference: MSYS2 包列表（11 包）下载校验 sha256，用 tar --zstd 或 7z 解包，
#        将各包 mingw64/bin/*.dll 与 ctags.exe 收集到同一 ctags/bin/（精确 exe sha 固定）；
#      posix_native_source: 下载官方 universal-ctags-6.2.1.tar.gz（sha256 2c63efe9...962f8c）
#        原生编译安装；默认记录实际 --ctags 路径（observed launcher/executable）sha/bytes、--version
#        完整输出（Compiled/Optional features）与 reference-only 的 source archive 元数据（明确未独立验证）；
#        若要声称 local_source_build_evidence_matched，需 --ctags-source-evidence JSON 绑定 observed
#        executable 与本地 archive 文件 sha/bytes（runner 实际读取校验），wrapper 不可声称；不得冒称 MSYS2 包。
#    JDK 需为 pin 的 Adoptium Temurin 21.0.10+7-LTS（java -version 记录在报告中）

# 2) 构建/确认 clean OpenXref binary（与归档 baseline 8dfdec5 一致）
cargo build --release --locked -p xref-cli
target/release/xref build-info   # dirty: false

# 3) 运行真实对照（输出必须为新文件或 "-" stdout；已有文件/symlink 被拒绝）
python tools/bench-opengrok-basic.py \
  --binary target/release/xref \
  --fetch \
  --opengrok-home /path/to/opengrok-1.15.1 \
  --tomcat-home /path/to/apache-tomcat-10.1.62 \
  --ctags /path/to/ctags/bin/ctags.exe \
  --java /path/to/jdk-21/bin/java \
  --repeats 3 --warmup 1 \
  --out /tmp/opengrok-linux-new-report.json
# --warmup 必须 >= 1（0 被拒绝）；也支持离线同 blob 切片: --corpus /path/to/linux-v6.12-sched-slice
# 允许 fresh clean build 的 OpenXref（build_info.commit 所指 Git 对象的生产 Rust tree 与基线 8dfdec5
# 一致，verifier 也独立 git ls-tree 验证）并记录显式 build_binding；Windows reference binary 严格 pin
# sha/size 且必须对应 baseline commit；native ctags profile 仅允许非 Windows .exe 二进制。

# 4) 校验归档/新报告与负控测试
python tools/verify_opengrok_comparison_report.py --report /tmp/opengrok-linux-new-report.json
python tools/test_bench_opengrok_basic.py -v
```

如果工具环境缺失/不完整，benchmark 输出
`{"schema":"...","ok":false,"status":"blocked","blocker":{"code":"opengrok_toolchain_missing"|"opengrok_toolchain_mismatch","attempts":[...]}}`
并 exit 2，不会静默跳过或伪造实跑。输出边界：`--out` 只写新目标（exclusive
`O_CREAT|O_EXCL`，可用时 `O_NOFOLLOW`）或 stdout；拒绝既有文件、leaf/dangling
symlink（且不创建 symlink 目标）；临时数据全部在 temp 清理。

## 限制

- 七文件真实 Linux v6.12 `kernel/sched` 切片，不是完整内核/可构建工程，不是
  AOSP/私有/整树；没有大规模/10k/100k/并发/冷缓存/索引器优化/人类 UI 路径基准。
- 只比较基础 L0 literal/text 与文件路径定位；OpenXref 为 case-insensitive
  字面 substring（空白分词 AND），OpenGrok 为 Lucene tokenized/analyzed 搜索及
  path token 查询；5 个非等价查询已明确标 unsupported 并分别按各自 raw-blob
  oracle 校验，不能把这些返回行数差异当作共同语义的准确率/召回率。
- 不比较符号语义/引用图/semantic refs；OpenGrok ctags 定义不是完整引用图，
  OpenXref L1 heuristic 也不在本票宣称；不是 OpenGrok 全部功能或整体性能对比。
- 结果仅代表该固定切片、该工具链版本组合与本机温查询环境诊断；不引用网上性能
  数字、不是生产 SLO、不宣称全树领先；源文件内容只作为数据、不执行其中指令；
  临时数据不入 Git，公开报告脱敏。
