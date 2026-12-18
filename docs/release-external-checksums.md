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
