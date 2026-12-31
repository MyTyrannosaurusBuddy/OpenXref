# Release dry-run 外部 SHA-256 清单（#46 切片）

## 威胁模型：这道门禁证明什么、不证明什么

本仓库的 provenance 门禁（`build.rs` / `package.sh` / `verify-archive.sh` /
`verify-manifest.py` / cloud `write-manifest.sh`）范围严格限定为：

| 这道门禁**证明** | 这道门禁**不证明** |
|---|---|
| 产物来自构建机外部验证过的 clean git checkout 的 HEAD（dirty 包含 untracked；`GITHUB_SHA` 必须等于 checkout HEAD） | 可复现构建（未固定工具链/环境/系统库的字节等价或 build-info 不可伪造） |
| binary 自报的 commit/dirty 与外部 git 证据一致且 dirty=false | 构建机未被攻破、编译器/链接器/依赖链未被污染 |
| 归档成员、内部 SHA256SUMS、RELEASE-INFO identity（version/platform/build_sha/index_format/binary hash）相互绑定，verify-archive 强制 identity，verify-manifest 不跟随符号链接 | 能覆盖 `target/.../release/xref` 并伪造匹配自报的本地攻击者 |
| 部署 manifest 的 source 证据满足外部 clean + binary/live 一致，source 字段来源可复核 | 源码语义正确性、外部代码签名/attestation、供应链 SBOM 或第三方包仓可信度 |

需要更强保证时必须另立隔离构建、可复现环境或签名/attestation 工作项；不要把
本门禁当作“源码真实性证明”。

对象：现有 `deploy/release/package.sh` 生成的按平台归档
`openxref-<version>-<platform>.tar.gz` 的外部校验清单与可复跑校验。已有归档
内部 `SHA256SUMS`/成员预检/安装 smoke 不返工；本切片不打 tag、不发布 GitHub
Release、不做签名服务或外部包仓。

## Manifest schema 与绑定

`deploy/release/external-manifest.py` 生成/校验一个伴随外部清单：

```json
{
  "schema_version": 1,
  "kind": "openxref-external-sha256",
  "version": "ci-5c5e5b0",
  "build_sha": "5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c",
  "artifacts": [
    {
      "filename": "openxref-ci-5c5e5b0-linux.tar.gz",
      "platform": "linux",
      "sha256": "8fff99f070a39277c5c1e52b06d9d4a2974d77c1b007b69e294e0c6d55896850",
      "bytes": 5247585
    }
  ]
}
```

- `version` 遵循 `validate-package-version.sh` 规则（`v...` 或
  `ci-<7..40 lowercase hex>`）；`build_sha` 必须为 40 位小写 hex。
- **Archive identity binding**：`deploy/release/package.sh` 以打包时外部 git
  证据（clean checkout 的 40 位 HEAD）为权威，同时校验本地 binary 的
  `build-info` commit 与外部 HEAD 一致且 `dirty=false`，计算实际打包 binary
  的 SHA-256，并在生成内部 `SHA256SUMS` 之前写入归档根下
  `RELEASE-INFO.json`：
  ```json
  {
    "schema_version": 1,
    "kind": "openxref-release-identity",
    "version": "ci-5c5e5b0",
    "platform": "linux",
    "build_sha": "5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c",
    "build_version": "0.1.0",
    "index_format": 22,
    "binary": "xref",
    "binary_sha256": "34d3581b...",
    "dirty": false
  }
  ```
  `platform` 语义就是传给 `package.sh` 的 OS label，也是归档文件名中
  `openxref-<version>-<platform>.tar.gz` 的平台字段（本地可用 `linux`/
  `windows`，release.yml 矩阵使用 runner label
  `ubuntu-latest`/`windows-latest`/`macos-latest`；不是归一化 OS family）。
- `external-manifest.py create`/`verify` 会以纯 tar 流读取归档内
  `RELEASE-INFO.json` 并流式校验归档内 `xref`/`xref.exe` 的 SHA-256，
  **不解包执行归档内 binary**。以下情况明确失败：identity 缺失/重复/字段非法、
  `dirty != false`、identity 的 version/platform/build_sha 与文件名/manifest/
  调用方期望不一致、归档根名不匹配、binary 哈希与 identity 不一致。
- 原有外部 manifest 字段与校验保持不变：每个列出的归档必须存在、SHA-256 与
  字节数精确匹配（归档字节变化明确 `archive sha256 changed`）；缺失/重复
  platform/filename、同版本未列归档、期望 version/build SHA 不匹配均失败。
- 该清单是外部可复跑校验清单，不是数字签名/attestation；信任锚是调用方提供
  的期望 version 与 build SHA（CI 中为 `$GITHUB_SHA`）。

## 本地真实归档正反例（已实跑）

使用干净 release binary commit `5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c`
和仓库 `web/dist` 实际运行：

```bash
export XREF_BIN=$PWD/target/x86_64-unknown-linux-musl/release/xref
out=/tmp/ext-final-dist
bash deploy/release/package.sh ci-5c5e5b0 linux "$out"
python3 deploy/release/external-manifest.py create \
  --version ci-5c5e5b0 \
  --build-sha 5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c \
  --out "$out/openxref-ci-5c5e5b0-external-sha256.json" \
  "$out/openxref-ci-5c5e5b0-linux.tar.gz"
python3 deploy/release/external-manifest.py verify \
  --manifest "$out/openxref-ci-5c5e5b0-external-sha256.json" \
  --artifacts-dir "$out" \
  --expect-version ci-5c5e5b0 \
  --expect-build-sha 5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c
```

实际结果（加入归档内 `RELEASE-INFO.json` 后重打包）：

- 真实归档 `openxref-ci-5c5e5b0-linux.tar.gz` 5,247,585 bytes，
  sha256 `8fff99f070a39277c5c1e52b06d9d4a2974d77c1b007b69e294e0c6d55896850`；
- 正例：`wrote external manifest ... (1 artifact(s))`、
  `verified 1 external archive(s): linux=8fff99f070a3`，退出 0；
- 反例 1（同一有效归档误填另一 build SHA）：`create --build-sha
  307bce12908cae93dfaefc86ccc95a5fae0d913c` 退出 1，明确报
  `archive identity build_sha '5c5e5b08...' != declared '307bce12...'`；
- 反例 2（同一 Linux 归档放到 Windows 文件名下）：`create` 退出 1，明确报
  `archive identity platform 'linux' != filename/manifest platform 'windows'`；
  手工伪造 Windows manifest 再 `verify` 同样被 identity platform 校验拒绝；
- 反例 3（归档字节篡改）：追加一个字节后 `verify` 退出 1，明确报
  `archive sha256 changed ... actual 3cbf986d... != manifest 8fff99f0...`。

## 三平台 dry-run 流程与当前证据

`.github/workflows/release.yml` 已改为：

1. `package` 矩阵在 `ubuntu-latest`、`windows-latest`、`macos-latest` 上执行现有
   打包/归档校验/安装 smoke 并上传各自 `.tar.gz`；
2. 新增 `manifest` job（`needs: package`，在 tag push 和
   `workflow_dispatch` dry-run 都会运行）：修正/验证 version 后下载三平台
   artifacts，调用 `external-manifest.py create` 生成三平台合并清单，再调用
   `verify` 校验 `$GITHUB_SHA`/version/三个归档字节，上传
   `openxref-external-sha256` artifact；
3. `publish` job 仅在 `refs/tags/v*` 触发，依赖 `package` 与 `manifest`，未来
   正式发布时会把 `.tar.gz` 与外部清单一起作为 release asset；本轮**没有**
   创建 tag 或 GitHub Release；
4. CI package job 的 Linux `Package dry-run` 也会对真实 Linux 归档执行
   `external-manifest.py create` + `verify`；`Release gate unit tests` 运行
   `test-external-manifest.py`。

平台验证状态（不把未跑平台报绿）：

- Linux：已在本机使用真实 release 归档完成正反例；CI package dry-run 也覆盖
  真实 Linux 归档。
- Windows / macOS：本地未构建；只有实际触发 `release.yml` 的三平台
  `workflow_dispatch` dry-run（或未来 tag 流程）成功时，才可报告对应平台通过。
- 本切片不做签名/SLSA attestation、包仓、自动 tag 或发布；三平台 dry-run 的
  artifacts 仅保存为 GitHub Actions action artifact（不创建 Release）。

## 外部 git 证据与来源绑定（D 切片）

- **构建身份**：`crates/xref-index/build.rs` 不再接受
  `OPENXREF_BUILD_COMMIT`/`OPENXREF_BUILD_DIRTY` 覆盖；`commit` 只来自实际
  checkout 的 `git rev-parse HEAD`，`dirty` 用 `git status --porcelain`
  （包含未跟踪文件）；CI 注入 `GITHUB_SHA` 时若与 checkout HEAD 不一致构建
  直接失败；无 git 的 source-bundle 构建输出 `unknown/unknown`（unverified）。
  `deploy/build-release.sh` 拒绝外部覆盖并把无 git 构建标为未验证。
- **package 阶段**：`deploy/release/package.sh` 拒绝外部
  `OPENXREF_BUILD_*` 覆盖，要求外部 git checkout 且工作树干净（含未跟踪
  文件），要求 `XREF_BIN` 解析到本仓库 `target/release/xref(.exe)` 或
  `target/<triple>/release/xref(.exe)`（拒绝任意外部可执行文件），并要求
  binary 自报的 `commit` 等于外部 git HEAD 且 `dirty=false`；
  `RELEASE-INFO.json` 的 `build_sha` 取外部 git HEAD，不再以自报值为准。
  伪造 commit、伪造 clean、未跟踪源文件、缺 git 元数据均在 package 阶段拒绝。
- **verify 阶段**：`verify-archive.sh` 强制要求 `RELEASE-INFO.json`；
  `verify-manifest.py` 可独立运行，校验闭集 identity、`dirty=false` 及归档
  binary 的 SHA-256 绑定，**不跟随任何符号链接**（发现 symlink 即拒绝）。
- **部署 manifest**：`write-manifest.sh` 的 `source_metadata` 以外部 git
  证据为准（`OPENXREF_SOURCE_GIT_DIR` / `OPENXREF_EXTERNAL_GIT_COMMIT`+
  `OPENXREF_EXTERNAL_GIT_DIRTY` / `SOURCE_COMMIT`+`SOURCE_DIRTY`），显式记录
  `external_git_commit`、`external_git_dirty`、
  `source_file_matches_external`、`external_clean`；仅当外部 full 40-hex
  commit 匹配 binary 与 live 且外部/binary/live 都 clean 时 `match=true`。
- **脱敏核验命令**（不打印 token/凭证，只输出摘要与布尔值）：

```bash
# 构建端：checkout 与二进制自报身份
git rev-parse HEAD
test -z "$(git status --porcelain)" && echo clean || echo dirty
target/release/xref build-info | sed -n 's/^commit: //p;s/^dirty: //p'

# 归档：解包后独立验证（不执行归档内 binary）
tar -tzf openxref-<version>-<platform>.tar.gz | sed -n '1,40p'
python3 deploy/release/verify-manifest.py /path/to/extracted/openxref-<version>-<platform>
sha256sum /path/to/extracted/openxref-<version>-<platform>/xref

# 部署端：manifest 的 source 证据（只打印非敏感字段）
python3 - <<'PY'
import json
d = json.load(open("deploy/artifact-manifest.json"))
s = d["source_metadata"]
print({k: s.get(k) for k in (
    "expected_source_commit", "external_git_commit", "external_git_dirty",
    "source_file_matches_external", "observed_binary_commit",
    "observed_live_commit", "match")})
print(d["disk_live_consistent"], d["artifact_bytes_verified"], d["web_served_verified"])
PY
```

注意：`write-manifest.sh` 仍只做本地文件/进程/HTTP 身份校验，不提供签名或
SLSA attestation；信任锚是调用方提供的期望 version/commit 与外部 git 证据。

## 测试

`deploy/release/test-external-manifest.py` 共 9 项，使用真实临时 `.tar.gz`
归档覆盖：create/verify 绑定 filename/platform/version/build_sha、缺失归档、
重复 platform/重复 filename、归档字节改动、期望 version/build_sha 不匹配、
同版本未列归档、非法创建输入、错误 build SHA / Windows 文件名重命名 identity
拒绝、缺失 identity 与 dirty=false 拒绝。

D 切片新增/扩展：
- `deploy/release/test-package-provenance.sh`：临时真实 git repo + 假 release
  artifact，覆盖 clean 打包生成外部 SHA identity、伪造 commit、伪造 clean、
  未跟踪源文件、修改 tracked 文件、外部 `XREF_BIN`、环境覆盖、无 git
  source-bundle 均被拒绝；CI package job 的 Release gate unit tests 运行。
- `deploy/release/test-verify-archive.sh`：强制 RELEASE-INFO.json、binary
  SHA 绑定、dirty=false，以及独立 `verify-manifest.py` 拒绝 symlink；
- `deploy/cloud/test-source-match.sh`：新增 expected dirty true/unknown 不匹配
  用例。CI Release gate unit tests 运行这些测试。

## 本地发布包升级/回退兼容门禁（#46 review 切片）

对象：两个固定、本地已构建的 release bundle（`.tar.gz`）。本切片只改
`deploy/release`、测试和兼容说明；不改核心索引格式、不做自动迁移、不签名、
不打 tag、不发布 GitHub Release。

- `deploy/release/upgrade-rollback-smoke.sh`（bash 入口）和
  `deploy/release/upgrade-rollback-smoke.py`（实现）：
  1. 对旧/新两个归档都先调用 `verify-archive.sh`（成员预检、必选文件、
     `SHA256SUMS` 精确覆盖、`RELEASE-INFO.json` 闭集 schema、打包 binary
     SHA-256 绑定）再解包；要求两包同一 `platform`、归档 SHA-256 不同、
     `build_sha` 不同。随后用各自的 `build-info` 校验 binary 自报
     commit/version/dirty/index_format 与 `RELEASE-INFO.json` 一致。
  2. 读取独立 golden `deploy/release/upgrade-rollback.golden.json`
     （sha256 `89b8602f1ec876f48f289f65db71a1de5c9324df56006a1d7904754c38ac46b9`）：
     写死 `versions.old_format_21/old_format_22/new_format_22` 的
     `index_format` 与 `extractor_version`、固定 `a.c` fixture 内容、预期
     search 命中（2 条、精确 path/kind/text/行/字节/UTF-16 点位/highlight）及
     file 响应期望（`path=a.c&start_line=0&end_line=2`、`path`、行窗、
     `total_lines=3`、`lang`/`encoding`、两行文本、`snapshot_id`）。支持
     `--golden` 覆盖路径；执行前校验 golden 结构与差分（旧/新 manifest 的
     format 与 extractor 必须匹配 golden 对应角色，否则失败）。
  3. 用旧包 binary 在私有临时目录生成 golden 固定 fixture 索引。
  4. 同格式（`same-format-read`）：新包必须通过显式 `--snapshot <generation>`
     的 `xref search --json` 和 `xref serve` 读取旧索引；serve 检查 health
     `ready=true` / `failed_checks=[]` / `snapshot_id`、capabilities 与 stats 的 build
     commit/dirty/index_format/snapshot、bundled web 根资产（`assets/`），
     以及 HTTP search **内容期望**与 HTTP file **内容期望**（path/行窗/逐行
     文本/`snapshot_id` 均逐项比对，`snapshot_id` 必须存在且等于旧代，不接
     受缺失/None）。文本/行内容比较前统一把 CRLF/CR 规范成 LF 并去掉尾部
     EOL（path/行窗/length 仍精确比较）；任何不一致都打印具体 scope
     （如 `file 'a.c' field lines[0]`）与 expected/actual 后非零退出。随后用
     旧包回退执行 CLI search + serve，同样逐项校验 golden 内容；读取前后对
     保留索引树做 SHA-256 对比，要求旧代 payload 字节不变。
  5. 格式不支持（`unsupported-format-reject`）：新包 CLI search 与 serve 必须
     都非零退出，错误文本必须包含 `format`、明确的不支持/incompatible 语义、
     `rebuild` 以及旧/新两个 format 数字；拒绝前后做**严格**树对比（连 SQLite
     sidecar 也计入），证明 `CURRENT` 与旧文件未变；随后旧包回退仍打开原代并
     通过同一 golden 搜索/文件内容校验。
  6. `--dry-run` 只做归档校验、解包、bundle identity/format 与 golden 版本键
     检查，**不执行**包内 binary，extractor/generation/sidecar 输出为
     `not-executed (dry-run)`。
- 树对比会对 `CURRENT`、manifest、`index.sqlite` 主库、content packs、
  segments 及其它所有文件做 SHA-256；唯一忽略的路径是 SQLite 只读 WAL 打开
  可能创建/刷新的临时 sidecar `index.sqlite-wal` / `index.sqlite-shm`（真
  `xref serve`/`search` 实测会生成），主库与其它遗留文件仍逐字节比较；
  不支持格式的拒绝检查不接受任何 sidecar 变化。sidecar 不再被无条件跳过：
  校验只允许 `generations/<old_generation>/index.sqlite-wal`（必须 0 字节或
  不存在）与同目录 `index.sqlite-shm`，其它位置或非空 WAL 失败，并在报告的
  `sqlite_sidecars` 字段记录实际存在性与大小。
- 输出字段：`mode`、旧/新 `archive` 路径与 `archive_sha256`、`build_sha`、
  `platform`、`index_format`、`extractor_version`、`old_generation`、
  `golden_sha256`、`sqlite_sidecars`、`checks`、`dry_run`、`host_platform`。
  `checks` 执行模式包含 `content-golden`、`sidecars-validated`。
- `verify-archive.sh` 在存在 `cygpath` 时也把 tarball 路径转换为 POSIX 路径，
  使 Windows Git Bash 下 `--dry-run` 能通过 Python 传入的 native 路径完成
  解包/校验（Linux/WSL 行为不变）。

### 固定 bundle（本地 Linux 归档）

均用各 commit 对应的 clean git worktree + 匹配 build commit 的 musl Linux
binary 与同 commit web 构建，通过该 commit 的 `deploy/release/package.sh`
打出（`package.sh` 已校验外部 git HEAD、clean 与 binary 自报一致）：

| 角色 | 归档 | archive SHA-256 | build SHA | format | extractor |
|---|---|---|---|---|---|
| 旧包（format 21） | `openxref-ci-89b9297-linux.tar.gz` | `2cf74b050c0f33c80c686702c6357529a1965b6d98547b0678cd3d1206208547` | `89b9297136df453f8e68260beae228bc852c9f08` | 21 | 实际运行 43 |
| 旧包（format 22） | `openxref-ci-c2fad54-linux.tar.gz` | `26f3930544a1303ca0474a44dcdafbf7a4602f1c57ff46a205fbc4d745f9a38e` | `c2fad5449f14003ec95d00125d267972d1fdf599` | 22 | 实际运行 43 |
| 新包（format 22） | `openxref-ci-25a86c7-linux.tar.gz` | `7c41131cdff9ba036744d75bf1c637095f121e480e4e45cd257bbc9b422de425` | `25a86c791f2e1ecdd0427e72d20341a4b58012fb` | 22 | 实际运行 43 |

说明：本门禁切片不改 runtime/索引格式，因此新包固定使用当前已发布/已部署的
`25a86c7` release；未为门禁单独重建 `#46` 提交的 binary。

### 实跑命令与结果

hermetic 测试（假 release bundle 从同一 golden 注入期望搜索/文件响应，覆盖
dry-run 不执行 binary、同格式读取/回退、SQLite wal/shm sidecar 容忍与非法
WAL/越界 sidecar 拒绝、不支持格式拒绝/不改旧代/回退、遗留代被改写检测、错误
接受不支持格式检测、配对/归档篡改拒绝、golden 版本不匹配拒绝、HTTP 200 但
文件内容被改（`return 0`→`return 999`）在**新包读取与旧包回退**都非零退出并
打印 `file 'a.c' field lines[0] mismatch: expected ..., got ...`、搜索命中
文本被改打印 `search hit[0] field text mismatch ... path 'a.c' line 0`、
缺失 `snapshot_id` 失败、CRLF 内容规范化后通过）：

```bash
python3 deploy/release/test-upgrade-rollback.py -v
# Ran 15 tests ... OK
```

固定 bundle 真二进制命令：

```bash
# 旧 format 21 -> 新 format 22（不支持格式拒绝 + 回退原包）
bash deploy/release/upgrade-rollback-smoke.sh \
  /tmp/openxref-46/dist/openxref-ci-89b9297-linux.tar.gz \
  /tmp/openxref-46/dist/openxref-ci-25a86c7-linux.tar.gz

# 旧 format 22 -> 新 format 22（同格式新版读取 + 回退原包）
bash deploy/release/upgrade-rollback-smoke.sh \
  /tmp/openxref-46/dist/openxref-ci-c2fad54-linux.tar.gz \
  /tmp/openxref-46/dist/openxref-ci-25a86c7-linux.tar.gz

# cross-platform dry-run（不执行包内 binary）
bash deploy/release/upgrade-rollback-smoke.sh --dry-run \
  /tmp/openxref-46/dist/openxref-ci-89b9297-linux.tar.gz \
  /tmp/openxref-46/dist/openxref-ci-25a86c7-linux.tar.gz
```

平台记录（**实跑**与**只做 dry-run** 分开，不把未跑平台报绿）：

- **实跑（Linux x86_64，返工后）**：Linux x86_64，Python 3。
  上述两条真二进制命令均退出 0，`host_platform: linux/x86_64`，
  `golden_sha256: 89b8602f1ec876f48f289f65db71a1de5c9324df56006a1d7904754c38ac46b9`：
  - 不支持格式：`mode: unsupported-format-reject`，旧/新 format `21/22`，
    extractor `43/43`，`checks: archive-verify, old-index, content-golden,
    sidecars-validated, new-format-rejected, old-index-unchanged,
    rollback-old-read, rollback-index-unchanged`；旧包回退通过 golden 搜索
    （2 hits）与文件窗口（`lines[0]`/`lines[1]`、`snapshot_id`）逐项校验；
    `sqlite_sidecars: generations/<old>/index.sqlite-shm=32768;
    generations/<old>/index.sqlite-wal=0`（旧 generation 由旧包在临时目录新建）。
  - 同格式：`mode: same-format-read`，旧/新 format `22/22`，extractor `43/43`，
    `checks: archive-verify, old-index, content-golden, sidecars-validated,
    new-read, old-index-unchanged, rollback-old-read,
    rollback-index-unchanged`；新包读取与旧包回退均通过同一 golden 搜索/文件
    内容校验，`sqlite_sidecars` 记录 `shm=32768`、`wal=0`。
  - 本地 `--dry-run` 同样通过（`extractor_version`/`old_generation`/
    `sqlite_sidecars` 为 `not-executed (dry-run)`，`checks` 含
    `golden-versions`）。
- **历史 cross-platform dry-run（Windows，仅验证归档身份）**：Windows x86_64 +
  Git Bash + Python 3，对 Linux 归档执行 `--dry-run`（上述
  89b9297→25a86c7 与 c2fad54→25a86c7 两条）均退出 0，
  `host_platform: windows/amd64`，`dry_run: true`，`golden_sha256` 同上，
  `extractor_version`/`old_generation`/`sqlite_sidecars` 为
  `not-executed (dry-run)`；未执行归档内 Linux binary，不把该历史结果当作
  Windows 真二进制升级/回退通过。
- **原生 Windows x86_64 实跑（#69，Windows x86_64 + Git Bash 5.2.37 +
  Python 3 + Rust 1.99.1 + Node 24.14.1）**：为同一组固定提交在本地
  clean detached worktree 构建 Windows x86_64 包（web 用各自提交的源码
  `npm run build`，binary `cargo build --release -p xref-cli`，再用各提交的
  `deploy/release/package.sh ci-<short> windows dist` 打包；Windows Git Bash
  下显式传 `XREF_BIN=target/release/xref.exe`，未修改 package/release 流程）。
  本地固定包目录
  `C:/workspace/tmp/opencode/openxref-69/dist/`，日志
  `gate-old21-new22.log` / `gate-old22-new22.log`：

  | 角色 | 归档 | archive SHA-256 | build SHA | format | extractor |
  |---|---|---|---|---|---|
  | 旧包（format 21） | `openxref-ci-89b9297-windows.tar.gz` | `8d2616451cdae0cd3360517e5029e13c192faf1668de1fd45630cdf415b1026b` | `89b9297136df453f8e68260beae228bc852c9f08` | 21 | 实际运行 43 |
  | 旧包（format 22） | `openxref-ci-c2fad54-windows.tar.gz` | `4e0e204197897e4c9b6477207b040239de1130603aeb2d271f91d575a09b9390` | `c2fad5449f14003ec95d00125d267972d1fdf599` | 22 | 实际运行 43 |
  | 新包（format 22） | `openxref-ci-25a86c7-windows.tar.gz` | `cdf96b9a9ca61f6f91ee3c328d924f0498146f0ace15aa0d7400e2c50dfb144a` | `25a86c791f2e1ecdd0427e72d20341a4b58012fb` | 22 | 实际运行 43 |

  实跑命令与结果（均退出 0，`dry_run: false`，
  `host_platform: windows/amd64`，`golden_sha256:
  89b8602f1ec876f48f289f65db71a1de5c9324df56006a1d7904754c38ac46b9`）：

  ```bash
  bash deploy/release/upgrade-rollback-smoke.sh \
    C:/workspace/tmp/opencode/openxref-69/dist/openxref-ci-89b9297-windows.tar.gz \
    C:/workspace/tmp/opencode/openxref-69/dist/openxref-ci-25a86c7-windows.tar.gz
  # exit 0; mode: unsupported-format-reject; old/new format 21/22;
  # old_generation: gen-1797671942430;
  # checks: archive-verify, old-index, content-golden, sidecars-validated,
  #   new-format-rejected, old-index-unchanged, rollback-old-read,
  #   rollback-index-unchanged
  # sqlite_sidecars: generations/gen-1797671942430/index.sqlite-shm=32768;...-wal=0
  # 新包 CLI/serve 均拒绝 format 21 且原创建 generation 文件逐字节未变；
  # 旧包回退读取 golden 搜索 2 hits / 文件窗口 / snapshot_id 校验通过

  bash deploy/release/upgrade-rollback-smoke.sh \
    C:/workspace/tmp/opencode/openxref-69/dist/openxref-ci-c2fad54-windows.tar.gz \
    C:/workspace/tmp/opencode/openxref-69/dist/openxref-ci-25a86c7-windows.tar.gz
  # exit 0; mode: same-format-read; old/new format 22/22;
  # old_generation: gen-1797671951025;
  # checks: archive-verify, old-index, content-golden, sidecars-validated,
  #   new-read, old-index-unchanged, rollback-old-read,
  #   rollback-index-unchanged
  # sqlite_sidecars: generations/gen-1797671951025/index.sqlite-shm=32768;...-wal=0
  # 新包 CLI search + serve(health/capabilities/stats/search/file/web assets)
  # 读取旧 generation 通过 golden 内容校验；旧包回退同样通过；
  # 前后 CURRENT 与 retained generation 文件 SHA-256 对比未变
  ```

  `old_generation` 为每次实跑临时目录中旧包新建 generation 的实际值；
  CURRENT 与旧 generation 树的逐字节不变由门禁的 `old-index-unchanged` /
  `rollback-index-unchanged` 检查记录。该实跑只验证这两对本地 Windows 包，
  未修改发布流程/tag/迁移，未重跑 Linux 或 macOS。
- **原生 macOS arm64 实跑（#73，GitHub 原生 `macos-latest` runner，
  workflow run `50749379458`，工作流提交 `d8b79fb`）**：在同一个
  macOS arm64 runner 上，为固定提交分别建 clean detached worktree，执行各
  commit 的 `web: npm ci && npm run build`、`GITHUB_SHA="" cargo build --release
  --locked -p xref-cli`、`deploy/release/package.sh ci-<short> macos <dist>`
  打出三份本地归档（`package.sh` 校验 clean HEAD/binary 自报一致；未修改发布
  流程/tag/迁移/签名），再以现有 `upgrade-rollback-smoke.sh` 实跑两组原生
  Gate。主机：macOS arm64（系统/工具版本详情已脱敏）；
  `host_platform: darwin/arm64`，`dry_run:
  false`，`golden_sha256: 89b8602f1ec876f48f289f65db71a1de5c9324df56006a1d7904754c38ac46b9`，
  两次最终成功行均为 `upgrade rollback smoke ok`。

  | 角色 | 归档 | archive SHA-256 | build SHA | format | extractor |
  |---|---|---|---|---|---|
  | 旧包（format 21） | `openxref-ci-89b9297-macos.tar.gz` | `4e6519ff240f2fddf110ab0d24f9008db1db8c859a164fb474ade28e0b59d30c` | `89b9297136df453f8e68260beae228bc852c9f08` | 21 | 43 |
  | 旧包（format 22） | `openxref-ci-c2fad54-macos.tar.gz` | `cc2ac313055fb3e41f7d15c2a157a2ec28b0e88efd64e7c55db38ed3a2db6d88` | `c2fad5449f14003ec95d00125d267972d1fdf599` | 22 | 43 |
  | 新包（format 22） | `openxref-ci-25a86c7-macos.tar.gz` | `c20e0cf3152ecf7c1f1fcae211b88acf6b02e92b45c744bd2400c4702bef3d8e` | `25a86c791f2e1ecdd0427e72d20341a4b58012fb` | 22 | 43 |

  两次实跑均使用**同一个新包 digest** `c20e0cf3152ecf7c1f1fcae211b88acf6b02e92b45c744bd2400c4702bef3d8e`：

  - 21→22（`mode: unsupported-format-reject`，`old_generation:
    gen-1797837596327`）：`checks: archive-verify, old-index, content-golden,
    sidecars-validated, new-format-rejected, old-index-unchanged,
    rollback-old-read, rollback-index-unchanged`；`sqlite_sidecars:
    generations/gen-1797837596327/index.sqlite-shm=32768;...-wal=0`；新包
    CLI/serve 均拒绝 format 21 且旧索引树逐字节未变，旧包回退读取 golden
    搜索/文件/`snapshot_id` 通过。
  - 22→22（`mode: same-format-read`，`old_generation:
    gen-1797837597502`）：`checks: archive-verify, old-index, content-golden,
    sidecars-validated, new-read, old-index-unchanged, rollback-old-read,
    rollback-index-unchanged`；`sqlite_sidecars:
    generations/gen-1797837597502/index.sqlite-shm=32768;...-wal=0`；新包
    CLI/serve 读取旧代通过 golden，旧包回退同样通过，CURRENT/索引树前后
    逐字节未变。

  原始 Gate 日志与上述三份归档、`archive-sha256.txt`、`host-info.txt` 保存在
  GitHub Actions artifact `openxref-macos-upgrade-gate`（run `50749379458`）
  与本地副本 `C:/workspace/tmp/opencode/openxref-73/`；完整日志
  同时附在 issue #73 评论。该验证工作流为独立手动
  `.github/workflows/macos-upgrade-gate.yml`，只用于构建固定位点并实跑既有
  Gate（早期两次手册 workflow 失败原因分别是未清 `GITHUB_SHA` 导致 build.rs
  拒绝错误 stamp 与验证步骤误写 `host_platform: macos/` 而 Python 报告
  `darwin/arm64`，均非 Gate 缺口且已修正）；未改 release workflow/tag/签名/
  迁移，未重跑 Linux/Windows。

限制：门禁只验证给定两个同平台 package 的读取/拒绝/回退，不验证新包对旧索引
执行 `xref index`/迁移、跨平台打包矩阵或签名/发布；真实运行要求宿主可执行包内
binary；golden 绑定 `old_format_21/old_format_22/new_format_22` 的 format 与
extractor 版本及固定 fixture 内容，版本或内容变化须显式更新 golden 与 hermetic
测试期望；文件/命中文本按 CRLF/CR→LF 规范化比较（path/行窗/snapshot_id 精确），
不验证行尾字节本身；身份信任锚仍是当前仓库的 `verify-archive.sh`/
`verify-manifest.py` 和 `RELEASE-INFO.json`（同 D 切片威胁模型，不是可复现构建或
签名证明）。真实实跑已覆盖 Linux x86_64（固定 Linux 包）、原生
Windows x86_64（#69 固定 Windows 包：21→22 拒绝/旧包回读、22→22 读回/回退）
与原生 macOS arm64（#73 GitHub `macos-latest` runner 固定 macOS 包：两组同样
模式通过，见上）；CI 的 `Release gate unit tests` 运行 15 项 hermetic 测试；
未改 package/install dry-run 或 release workflow 主干。

## #260 当前主线三平台可安装制品候选验收与真实安装 smoke

对象：基线 `d7d0a15ded5f6b70d45999d053ff8b8a290eca76` 上的 V1 可安装候选
门禁；本切片只收敛候选验证与 `install-smoke.sh`，不创建 tag/GitHub Release、
不做签名服务、外部包仓、生产部署、许可变更、生产路由或索引格式变更，也不做
自动迁移。**三平台 `workflow_dispatch` dry-run 已在候选构建 commit
`505d6a332d6c960aa01020d6d3a3e81e63d987b0` 上实际执行并回填：run
`52526555413`（version `v0.0.0-dryrun-260c`），Ubuntu/Windows/macOS 三个
原生 package job 与 manifest job 全 success，publish job skipped；本文档
回填在随后独立 docs 提交中，未改变任何归档字节或构建身份。**

### 两层身份与兼容边界

- **构建身份（source/build identity）**：`package.sh` 以 clean checkout 的
  外部 40 位 `HEAD` 为权威，要求 binary `build-info` 的 commit/dirty 与之一致，
  并在 `RELEASE-INFO.json` 绑定 version/platform/build_sha/build_version/
  index_format/binary_sha256；`verify-archive.sh`/`verify-manifest.py`
  （含内部 `SHA256SUMS` 闭集、拒绝 symlink）与 `external-manifest.py`
  （合并外部清单的 version/build_sha/platform/bytes/SHA256）逐层校验。
  `install-smoke.sh` 再校验 `RELEASE-INFO.json`、打包 binary SHA-256、
  `xref build-info`、`web/build-info.json` 的 commit/dirty 均等于期望 full
  build SHA（不是短 SHA），并要求 `--version` 报告匹配的 `build_version`。
- **兼容身份（compatibility identity）**：索引 `manifest.json` 的 `format`
  必须等于 `RELEASE-INFO.index_format`（当前 22），builder commit/dirty 等于
  构建身份；`source_revision` 记录实际捕获的语料 Git clean commit（与
  `runtime_build`/tool commit 明确分离），`stats`/`workspace`/`capabilities`/
  `health` 的 `snapshot_id`/`generation`/`index_format`/`build` 必须一致。
  旧格式升级/回退矩阵沿用上文既有验收（format 21/22，extractor 43，Linux/
  Windows/macOS 固定包 SHA-256 见上文三张表），#69/#73 不返工、不重跑，也不
  宣称支持自动迁移。

### 真实 install smoke（`deploy/release/install-smoke.sh`）

入口保持兼容 `install-smoke.sh <install-root> [port] [expected-commit]`；
`port` 省略/空/`0` 动态选择空闲 loopback 端口，显式端口若被占用立即失败，
不复用/误认其它 listener。实现在 `deploy/release/install-smoke.py`，固定公开
小 Git 语料与 golden 在 `deploy/release/install-smoke.golden.json`：

- 在系统临时目录下创建含空格与 Unicode 的私有临时目录（如
  `openxref smoke 测试 ...`），从解包根目录的 `xref`/`xref.exe` 与 `web/`
  执行，`cwd` 为该临时目录；不依赖源码构建目录或全局 `xref`。
- 生成固定公开小 Git 语料（`README.txt` + `src/a.c`，固定作者/日期、
  `core.autocrlf=false`、空 hooks/global config；确定性 commit 在 golden 中写死）；
  执行 `xref index`、显式 `--snapshot` 的 `xref search --json`（逐项比对
  path/kind/text/行/byte/UTF-16 坐标/highlight golden）与 `xref xref --json`
  （definition 与 reference 两个点位 golden：status/via_reference/target
  name/kind/location/definition）。
- 启动真实 `xref serve -i <index> --static-dir <root>/web --port <port>`：
  有界等待（20s）`health` 的 `ready=true`、`failed_checks=[]`、
  `status/readiness/liveness`，验证 `build` full commit/dirty/index_format/
  version、`snapshot_id`/`loaded_generation`；逐项验证 `capabilities`
  （api_version/snapshot/index_format/build/必需 endpoints/full_text）、
  `stats`（files/indexed_files/symbols/refs 与 build/snapshot）、`workspace`
  （repositories/selection、`runtime_build`、`source_revision` 的 kind=git/
  status=clean/commit/observed_head/dirty 与 capture 关键计数）。固定
  `snapshot_id` 的 HTTP file/search/point xref 均比对实际 golden 内容/位置；
  错误 pin 在 CLI search/point xref 及 HTTP search/file/xref 均必须被拒绝
  （HTTP 409 `snapshot_mismatch`）。
- 请求 `GET /`，逐字节/ SHA-256 对比解包 `web/index.html`；用 HTML parser
  区分真实同源可执行 app `<script src>`/module entry 与 `<link
  rel="stylesheet">` 必需资源（外链/可选 anchor/icon 不冒充入口）：仅
  classic JavaScript（无 `type`/JS MIME）或 `type="module"` 且无 `nomodule`
  的本地脚本计为可执行入口，`application/json`/`text/plain`/`importmap`/
  `speculationrules` 等数据块不算；至少一个可执行本地 JS entry 必须存在并
  成功 HTTP 200 + 字节/SHA-256 与解包文件一致，仅 stylesheet 或非执行
  script 不能替代；被 HTML 引用的本地 stylesheet/script 缺失或越界明确
  失败，不只 grep success。
- 启动等待每轮先检查子进程是否提前退出；服务退出/失败在 finally 中终止
  （POSIX 进程组）并等待回收，清理私有临时目录；失败有界，不写归档、不改
  解包树或任何旧代。

负控由 `deploy/release/test-install-smoke.py`（14 项 hermetic，Linux/Windows
Git Bash 可跑；Windows 上 shebang 假 binary 经 bash `exec` 启动）覆盖：正确
构造的合法 fixture 不误拒；错误 expected build SHA、binary build-info
commit 不符、index manifest source_revision 不符、错误/缺失归档（经现有
`verify-archive.sh`）、同 SHA 但其它 snapshot 的 HTTP 200、同 SHA 但其它
fixture/错误的 HTTP 200、HTTP build commit 错误、CLI search 空/文本错误、
静态 asset 被改、HTML 引用 JS 缺失但保留 CSS 且内部 `SHA256SUMS`/归档相干
（`verify-archive` 通过但 install smoke 必须拒绝，恢复原 JS 后通过；缺失
必需 stylesheet 同样拒绝；`application/json`/`text/plain`/`importmap`/
`speculationrules`/`nomodule` 伪装 script 不算可执行入口、classic script 与
type=module 正控通过）、HTTP/CLI wrong pin 被接受、显式端口占用（且
不启动/不附着 serve）、子进程提前退出均有界失败；测试还断言失败/拒绝时没有
遗留 serve 进程（通过日志与快速返回断言）。CI `Release gate unit tests`
运行该测试，package dry-run 以动态端口运行真实 `install-smoke.sh`。

### 三平台 dry-run 流程与待回填证据

`.github/workflows/release.yml` 现有主干保留并小改：

- `package` 矩阵（`ubuntu-latest`/`windows-latest`/`macos-latest`）仍执行
  `package.sh` 产出实际原生归档（`xref`/`xref.exe` + 同 commit 构建的
  `web/dist`）、`verify-archive.sh`、强化后的 `install-smoke.sh`（动态端口），
  并新增 `Record runner identity` 记录实际 `RUNNER_OS`/`RUNNER_ARCH`、
  `rustc -vV` host triple、`uname`、Python/Node 版本到 step summary 和
  `openxref-<version>-<matrix.os>-runner-info.txt` artifact。manifest 的
  `platform` 字段是矩阵标签（`ubuntu-latest`/`windows-latest`/`macos-latest`），
  不是归一化 OS family；实际 CPU/target triple 以上述 runner info 为准。
- `manifest` job 下载三平台 artifacts 合并，调用 `external-manifest.py
  create`/`verify` 绑定同一 `$GITHUB_SHA`/version/各归档平台/字节数/SHA256，
  并新增检查 artifact 恰为三个预期平台、输出每个归档 digest；step summary
  写明 `workflow_dispatch` dry-run 时 **publish job skipped**（不创建 tag 或
  GitHub Release）。`publish` job 仍仅 `push` + `refs/tags/v*` 触发。
- 已实际触发 `workflow_dispatch`（输入 `v0.0.0-dryrun-260c`）并完成
  run `52526555413`（head_sha
  `505d6a332d6c960aa01020d6d3a3e81e63d987b0`，attempt 1）：

| 平台 | 原生 job | runner 实际 OS/arch/triple | archive digest (sha256) | archive bytes | manifest digest | run id / artifact id |
|---|---|---|---|---|---|---|
| Linux x86_64 | `package (ubuntu-latest)` job `162509015433` | Linux X64 `x86_64-unknown-linux-gnu`；`uname`: Linux 7.0.0-1024-azure x86_64 | `ef20cb49df83dde68b2286fba23a1e1b8e7ca69d06524de9ab6c2c0389552aa9` | 6,972,238 | `b1a234308aef43346eb80c8f28d90dd37499ffa97205d2c67f50ac86849fa9a7` | run `52526555413` / artifact `18145478776` |
| Windows x86_64 | `package (windows-latest)` job `162509015127` | x64 `x86_64-pc-windows-msvc`；`uname`: MINGW64_NT-10.0-26100 x86_64 | `cece76d6555ffbef59803dffdabecb7b9830e1f54bbd77ccba319494a6be6424` | 6,581,646 | `b1a234308aef43346eb80c8f28d90dd37499ffa97205d2c67f50ac86849fa9a7` | run `52526555413` / artifact `18145739718` |
| macOS arm64 | `package (macos-latest)` job `162509015547` | macOS ARM64 `aarch64-apple-darwin`；`uname`: Darwin 25.6.0 arm64 | `feec3760733cc60846f044fcbb06fc259e85cc79ab03fd27b4f567e157b28344` | 6,400,190 | `b1a234308aef43346eb80c8f28d90dd37499ffa97205d2c67f50ac86849fa9a7` | run `52526555413` / artifact `18147810816` |

合并外部清单 artifact：`openxref-external-sha256` id `18145599609`（zip sha256
`63fe45188a2860335372218c5d036ab2af59b959f229cc5c301eb50fab8e114c`），
manifest job `162514110234` success，文件
`openxref-v0.0.0-dryrun-260c-external-sha256.json` 854 bytes / SHA-256
`b1a234308aef43346eb80c8f28d90dd37499ffa97205d2c67f50ac86849fa9a7`；
publish job `162514320261` 明确 skipped。各平台 runner-info 与归档同 artifact
上传（Linux/Windows/macOS artifact zip sha256 分别
`7615962ed8339f3bb029b5e515b3e3d39b631c26ece8f26b20415193d1db0f0e`、
`9f25fb7466ec928d68fd030e4924a7efe501053d21073e24a2bd51bc0744dc45`、
`6009da11b4ba5af68fef4d274d17227bb0ffca03689f05dd65df8c58f124a6b8`）。
本地下载四个 artifact 后，在扁平临时目录重跑
`python deploy/release/external-manifest.py verify ... --expect-version
v0.0.0-dryrun-260c --expect-build-sha 505d6a3...` 通过
`verified 3 external archive(s): macos-latest=feec3760733c,
ubuntu-latest=ef20cb49df83, windows-latest=cece76d6555f`；另在 WSL Linux
用解包后公开 Linux artifact 重新执行 `verify-archive.sh` 与
`install-smoke.sh <root> 0 505d6a3...` 通过（输出
`install smoke identity: build_sha=505d6a332d6c960aa01020d6d3a3e81e63d987b0
index_format=22 snapshot_id=gen-1798550086089 port=39081`、
`install smoke static assets verified: assets/index-Csm7fO4h.js,
assets/index-BJhqRQ0E.css`、`install smoke ok`）。

三个原生 package job 的实际 `Install smoke` 输出（run `52526555413`）：

```text
# package (ubuntu-latest)
xref 0.1.0
install smoke identity: build_sha=505d6a332d6c960aa01020d6d3a3e81e63d987b0 index_format=22 snapshot_id=gen-1798549580355 port=54737
install smoke static assets verified: assets/index-Csm7fO4h.js, assets/index-BJhqRQ0E.css
install smoke ok: /home/runner/work/_temp/archive/openxref-v0.0.0-dryrun-260c-ubuntu-latest

# package (windows-latest)
xref 0.1.0
install smoke identity: build_sha=505d6a332d6c960aa01020d6d3a3e81e63d987b0 index_format=22 snapshot_id=gen-1798549732304 port=53930
install smoke static assets verified: assets/index-Csm7fO4h.js, assets/index-BJhqRQ0E.css
install smoke ok: D:\a\_temp\archive\openxref-v0.0.0-dryrun-260c-windows-latest

# package (macos-latest)
xref 0.1.0
install smoke identity: build_sha=505d6a332d6c960aa01020d6d3a3e81e63d987b0 index_format=22 snapshot_id=gen-1798549953119 port=49204
install smoke static assets verified: assets/index-Csm7fO4h.js, assets/index-BJhqRQ0E.css
install smoke ok: /Users/runner/work/_temp/archive/openxref-v0.0.0-dryrun-260c-macos-latest
```

本地已实跑（**不是**上述三平台 dry-run 的替代，也不把旧固定包冒充当前
主线候选；真实 OS/arch、命令与输出）：

- **Linux x86_64** 对既有 clean 公开 Linux binary
  `623e1cd1cb58fbb2002081ba2a418b91bb07c359`（format 22，非当前基线；web
  目录为最小 `index.html`/asset/build-info）构造解包根执行
  `bash deploy/release/install-smoke.sh <root> 0 623e1cd1cb58fbb2002081ba2a418b91bb07c359`
  退出 0，实际输出：
  ```text
  xref 0.1.0
  install smoke identity: build_sha=623e1cd1cb58fbb2002081ba2a418b91bb07c359 index_format=22 snapshot_id=gen-1798543360353 port=37139
  install smoke static assets verified: assets/app-real.js
  install smoke ok: /tmp/tmp.qKGKMdQ4kp/root
  ```
- **Windows x86_64（Windows + Git Bash + Python 3.14）** 对既有固定包
  `openxref-ci-25a86c7-windows.tar.gz`（build SHA
  `25a86c791f2e1ecdd0427e72d20341a4b58012fb`，archive SHA-256
  `cdf96b9a9ca61f6f91ee3c328d924f0498146f0ace15aa0d7400e2c50dfb144a`，
  见上文 #69 表）经 `verify-archive.sh` 解包后执行
  `bash deploy/release/install-smoke.sh <extracted-root> 0 25a86c791f2e1ecdd0427e72d20341a4b58012fb`
  退出 0，实际输出：
  ```text
  xref 0.1.0
  install smoke identity: build_sha=25a86c791f2e1ecdd0427e72d20341a4b58012fb index_format=22 snapshot_id=gen-1798543808092 port=57384
  install smoke static assets verified: assets/index-BekjEUMU.js, assets/index-C2qRKHAA.css
  install smoke ok: /workspace/tmp/issue260-real-windows/extract/openxref-ci-25a86c7-windows
  ```
  该次同时验证 Windows 原生 `xref.exe`、真实 `web/dist` 与固定 Git
  fixture/source_revision。
- **Hermetic 测试实跑**：

  ```bash
  python3 deploy/release/test-install-smoke.py -v
  # WSL/Linux: Ran 14 tests ... OK
  # Windows Git Bash (python): Ran 14 tests ... OK (OS/arch 见上)
  ```

- 旧格式矩阵既有验收 SHA（**沿用上文原表，不返工**）：固定 build SHA
  `89b9297136df453f8e68260beae228bc852c9f08`（format 21）、
  `c2fad5449f14003ec95d00125d267972d1fdf599`（format 22）、
  `25a86c791f2e1ecdd0427e72d20341a4b58012fb`（format 22）；Linux format
  21/22 归档 `2cf74b050c0f33c80c686702c6357529a1965b6d98547b0678cd3d1206208547`/
  `26f3930544a1303ca0474a44dcdafbf7a4602f1c57ff46a205fbc4d745f9a38e`，
  新包 `7c41131cdff9ba036744d75bf1c637095f121e480e4e45cd257bbc9b422de425`；
  Windows #69 归档 `8d2616451cdae0cd3360517e5029e13c192faf1668de1fd45630cdf415b1026b`/
  `4e0e204197897e4c9b6477207b040239de1130603aeb2d271f91d575a09b9390`，
  新包 `cdf96b9a9ca61f6f91ee3c328d924f0498146f0ace15aa0d7400e2c50dfb144a`；
  macOS #73 归档 `4e6519ff240f2fddf110ab0d24f9008db1db8c859a164fb474ade28e0b59d30c`/
  `cc2ac313055fb3e41f7d15c2a157a2ec28b0e88efd64e7c55db38ed3a2db6d88`，
  新包 `c20e0cf3152ecf7c1f1fcae211b88acf6b02e92b45c744bd2400c4702bef3d8e`（详见
  上文三表）。

未覆盖/限制：macOS x86_64 不在本矩阵、不宣称验收；本切片未做正式发布、
tag、GitHub Release、签名/SLSA attestation、外部包仓、生产部署、许可变更、
自动迁移或跨平台真机重跑旧格式矩阵；三平台真实 workflow artifact/digest
已由上述 run `52526555413` 产出并核对（候选构建 commit
`505d6a3`；本文件记录回填不影响归档字节），publish job 始终 skipped；
旧格式升级/回退矩阵沿用上文既有固定包验收，不重跑。
