# Release dry-run 外部 SHA-256 清单（#46 切片）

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
- **Archive identity binding**：`deploy/release/package.sh` 在打包时运行本地
  受信 binary 的 `build-info`，要求 `commit` 为 40 位小写 hex、`dirty=false`，
  计算实际打包 binary 的 SHA-256，并在生成内部 `SHA256SUMS` 之前写入归档根下
  `RELEASE-INFO.json`：
  ```json
  {
    "schema_version": 1,
    "kind": "openxref-release-identity",
    "version": "ci-5c5e5b0",
    "platform": "linux",
    "build_sha": "5c5e5b085e4b8ab03a75c86ed5bf8d4b43c1928c",
    "build_version": "0.1.0",
    "index_format": 21,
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

## 测试

`deploy/release/test-external-manifest.py` 共 9 项，使用真实临时 `.tar.gz`
归档覆盖：create/verify 绑定 filename/platform/version/build_sha、缺失归档、
重复 platform/重复 filename、归档字节改动、期望 version/build_sha 不匹配、
同版本未列归档、非法创建输入、错误 build SHA / Windows 文件名重命名 identity
拒绝、缺失 identity 与 dirty=false 拒绝。CI Release gate unit tests 运行该测试。
