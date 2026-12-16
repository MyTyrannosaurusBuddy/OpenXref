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
      "sha256": "c9e0b89d88b626af05f3dd8e5f921a89456d225c305701492115995c52e60703",
      "bytes": 5245297
    }
  ]
}
```

- `version` 遵循 `validate-package-version.sh` 规则（`v...` 或
  `ci-<7..40 lowercase hex>`）；`build_sha` 必须为 40 位小写 hex。
- 每项 `platform` 遵循 `validate-os-label.sh` 规则；`filename` 必须严格等于
  `openxref-<version>-<platform>.tar.gz`，不接受近似文件名。
- `sha256`/`bytes` 来自归档实际字节；`create` 对同一 platform/filename 重复、
  缺失文件、空文件、非规范文件名明确失败。
- `verify --manifest ... --artifacts-dir ... --expect-version V --expect-build-sha S`
  校验：
  - manifest 结构严格（必需字段、类型、sha256/version/build_sha/platform 合法性）；
  - manifest 的 version/build_sha 必须等于调用方期望值（防止清单自身被同步改写）；
  - manifest 内 platform/filename 不得重复，filename/platform/version 必须互相一致；
  - `artifacts-dir` 中每个列表归档必须存在、SHA-256 与字节数精确匹配；归档字节
    任何改动都明确报 `archive sha256 changed`；
  - 同版本命名空间下出现未列入 manifest 的 `openxref-<version>-*.tar.gz` 也会
    明确失败，避免漏报平台。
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

实际结果：

- 真实归档 `openxref-ci-5c5e5b0-linux.tar.gz` 5,245,297 bytes，
  sha256 `c9e0b89d88b626af05f3dd8e5f921a89456d225c305701492115995c52e60703`；
- 正例：`wrote external manifest ... (1 artifact(s))`、
  `verified 1 external archive(s): linux=c9e0b89d88b6`，退出 0；
- 反例：复制归档并追加一个字节后对同一 manifest 校验，退出 1，明确报
  `archive sha256 changed for openxref-ci-5c5e5b0-linux.tar.gz: actual 68aecefe... != manifest c9e0b89d...`。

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

`deploy/release/test-external-manifest.py` 共 7 项，使用真实临时 `.tar.gz`
归档覆盖：create/verify 绑定 filename/platform/version/build_sha、缺失归档、
重复 platform/重复 filename、归档字节改动、期望 version/build_sha 不匹配、
同版本未列归档、非法创建输入。CI Release gate unit tests 运行该测试。
