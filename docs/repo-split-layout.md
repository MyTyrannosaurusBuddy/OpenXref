# 官方 Repo split Git layout 固定捕获与 mount history 验收（#268）

本文件记录 [issue #268](https://github.com/MyTyrannosaurusBuddy/OpenXref/issues/268)
（父 #33/#45，承接 #261/#262/#266）在**公开临时本地最小 fixture**上的
真实官方 `git-repo` 布局验收。基线提交
`43752dded4b51aa093cd12fae34da08e5f92c8e5`；**没有生产代码修改**（仅新增
可移植回归测试、可复现脚本与本报告/文档范围更新）。不访问、不引用公司
Android/AOSP checkout，不扩大授权，不声称支持全树/Soong/部署/所有 worktree
模式。

## 结论摘要

- 真实官方 `git-repo` 默认布局（`.repo/projects/<path>.git` 保存 Git 状态，
  `.repo/project-objects/<name>.git/objects` 保存对象，mount 内 `.git` 是
  指向 `../.repo/projects/<path>.git` 的 symlink，project 的 `objects` 再
  symlink 到 project-objects）与当前 #33 捕获、#261 固定历史 core、
  #262 路由、#266 `xref serve --mount-history-root` CLI **完全兼容**，实测
  正例/负控/只读/零 Git 证据全部通过，无需修改生产代码。
- 另以真实 `git init --separate-git-dir` 小型控制验证：Git 元数据完全位于
  mount（及 workspace）之外、mount 内只有普通 `.git` gitfile 时，固定捕获、
  canonical 授权 root、同 OID alternate checkout 拒绝、固定 A/B pin、只读
  查询与零 Git 拒绝语义仍成立；跨平台 Rust 测试
  `crates/xref-index/tests/git_mount_history_split_gitdir.rs` 覆盖该控制。
- 实际官方 Repo 布局的**必要读取边界**仍由 operator 显式授权的 Repo
  checkout 自身决定：授权 root 必须等于固定快照记录的 `root + mount`
  canonical 路径；Git 自己通过该 mount 的 `.git` symlink 解析到其
  `.repo/projects/<mount>.git` 与 `.repo/project-objects/...` 对象库，
  xref 不搜索任意外部 Git 目录，也不接受 `.repo/projects`、
  `.repo/project-objects`、错 mount root 或同 OID alternate checkout 作为
  root（均在 Git 前 typed 拒绝）。

## 固定版本与环境

真实证据运行环境（Linux/WSL，2026-12-30）：

- OS：Linux x86_64（kernel/libc 详情已脱敏）。
- Python：版本详情已脱敏（`/usr/bin/python3`）。
- Git：`git version 2.53.0`，从官方 kernel.org 源码包
  `git-2.53.0.tar.xz`（SHA-256
  `5818bd7d80b061bbbdfec8a433d609dc8818a05991f731ffc4a561e2ca18c653`）
  本地构建安装在临时目录并置于 `PATH` 前；历史 core 要求 Git >= 2.45
  （`GIT_NO_LAZY_FETCH`）。WSL 系统自带 Git 2.43.0 未用于历史验证。
- 官方 `git-repo`：来源
  `https://gerrit.googlesource.com/git-repo`，固定 annotated tag `v2.75`，
  解引用完整 commit `16f1a021f00cb62b8cc8b46e60b4a62060a37dac`，
  launcher 文件 `repo` SHA-256
  `d5a78beb87231cadcab6cf40a4db7ea563db70e67a21c249c99090fed6b448a7`，
  `VERSION = (2, 75)`。脚本先拉取固定 tag，验证 `HEAD`/`v2.75^{commit}`
  均为上述完整 commit、`git describe --tags --exact-match HEAD` 为
  `v2.75`、launcher SHA-256 匹配后，才执行该本地 launcher；`.repo/repo`
  checkout 的 HEAD、tag、version 与 launcher 拷贝 SHA-256 在 `repo init`
  后再次验证。`--no-repo-verify` 仅关闭 launcher 自身 GPG 校验，由固定
  commit/tag + SHA-256 校验替代；执行的是固定内容 launcher，不运行网络上
  未知/浮动脚本。`repo init`/`repo sync` 的项目与 manifest remote 全部为
  本地 `file://` 自建 bare 仓库，拉取固定 git-repo 之外无网络操作。
- 脚本自身 `tools/verify_repo_split_layout.py` 同一内容的两种行尾 hash
  （避免误判版本）：Git LF blob（Linux/git 仓库内容）
  `f2c54d4d5738a86e1875c3d39da284a7079e34bc6207608cc5e2317d7ba1d65b`；
  Windows CRLF checkout（工作树 autocrlf 转换后）
  `86890dc63b523e5f6110d31dde932f8836e37573090831a5ef7f0ff6e2b3eda7`。
  本次开发端 WSL 运行使用 LF 内容，GitHub Linux runner checkout 同样为 LF；
  构建的 `xref` 二进制 SHA-256：
  `e3e9d95c564654801a5e91e4cdc49f57e47174b7842864f8085f85838f3259b2`
  （开发端临时 release 二进制，随构建 commit/环境变化；GitHub run 的二进制
  SHA-256 另记录在 `artifact-provenance.json` 与运行证据中）。
- 本次运行的完整命令序列（含每条命令 cwd/timeout/exit 与 stdout/stderr
  摘要哈希）写入临时工作目录 `commands.json`，完整证据写入 `evidence.json`；
  这些临时目录不入库。固定可复现的 SHA 与树指纹列于下文。

## 复现脚本与关键命令

```bash
# Linux/WSL；确保 PATH 中的 git >= 2.45
python3 tools/verify_repo_split_layout.py \
  --xref /path/to/xref \
  --workdir /tmp/openxref-repo-split-new \
  --evidence-out /tmp/openxref-repo-split-evidence.json
```

脚本要求 `--workdir` 不存在或为空目录，不删除既有文件，不接触既有
checkout；成功率非零退出。

本次证据运行中脚本实际执行的关键命令（均带 timeout 并由脚本记录）：

1. `git clone --branch v2.75 --single-branch https://gerrit.googlesource.com/git-repo <workdir>/git-repo-source`，随后校验固定 commit/tag/launcher SHA-256。
2. 自建裸 remote：`git init --bare --initial-branch=main <workdir>/remotes/project-a`、`.../project-b`、`.../manifest`；seed 仓库按固定时间戳提交 A 历史后 `git push -q origin main`。
3. 本地 pinned manifest `manifest-src/default.xml`（`fetch="file://<workdir>/remotes"`，声明 `revision="main"`）提交并推送为 `manifest` bare 仓库。
4. `python3 <workdir>/git-repo-source/repo init -u file://<workdir>/remotes/manifest -b main -m default.xml --repo-url=file://<workdir>/git-repo-source --repo-rev=v2.75 --no-repo-verify --no-clone-bundle --no-use-superproject --no-git-lfs`
5. 写入 `.repo/local_manifests/override.xml`（`<extend-project name="project-b" revision="refs/heads/main"/>`），执行 `repo sync -q -j1 --no-clone-bundle --no-tags` 生成真实 split layout。
6. `xref index <workspace> --out <index> --json` 发布 A；通过 seed 仓库提交并推送 B 后再次执行真实 `repo sync`，再 `xref index` 发布 B；之后在 `mount-a`/`mount-b` 直接提交 live C 并写入 dirty/untracked 文件，再 `xref index` 发布 C。
7. `xref serve --index <index> --bind 127.0.0.1 --port <free> --snapshot <A|B|C> --mount-history-root <mount>=<absolute root>...`（C 阶段使用默认 CURRENT，即 C），通过真实 loopback HTTP 调用 `GET /api/v1/file/mount-history`（含 `HEAD`/错误请求）；每个服务进程带独立 `GIT_TRACE` 文件。
8. 独立原生 Git oracle：固定 `recorded_commit` 上执行 `rev-list` + 逐 commit `diff-tree --no-commit-id --name-only -r -m --root -z <commit> -- <path>` + `show -s --format=%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%s`，以及对固定 commit 的 `show <commit>:src/same.c`/`rev-parse <commit>:src/same.c` 核对历史条目与 blob。

## Fixture 与 manifest hash

- 两个自建 local Git remote：`project-a`、`project-b`；本地 pinned manifest
  checkout 三个普通 Repo project checkout：`mount-a`（`project-a`）、
  `mount-a2`（同一 `project-a` 复用 object store）、`mount-b`（`project-b`）。
- Manifest `default.xml` 声明 `revision="main"`；本地
  `.repo/local_manifests/override.xml`（SHA-256
  `e28519aaea7a4eeefe5727bc5d7c16417af48517a29ef4b0d494893e7e23998a`）
  对 `project-b` 声明 `refs/heads/main`。捕获 provenance 中 `mount-b` 的
  `revision_override` 记录该声明元数据；`mount-a`/`mount-a2` 无 override；
  所有 `recorded_commit` 都是实际 40 位 Git OID，不是 `main` 声明。
- 本次运行 fixture 固定值（确定性提交，时间戳/作者固定）：
  - `project-a` commits：`a1` `90cf5540bbb8f826575a05492e95375cc2b3980b`、
    `a2` `8ee41feac37e934f1931ed6c3104c8fcb6912e03`、`a3`
    `1e351ef63ac94c951b51ba6a004e6e244fa3519c`、`a4`（A 最终）
    `19a95d2886bf120254ba87c1c10f6d9a9b491de5`；B `a5`
    `0f2b78761397ee4a5c168995061cfe828493276c`。
  - `project-b` commits：`b1` `e7030e851c51c0bb74bf926fe2e94b98e1bb48f6`、
    `b2` `729d7a9ddaaa187841d308d48bbd0a07eb71f509`、`b3`
    `17e9a25d0a889ac3080a766de34b75d4381c463a`、`b4`（A 最终）
    `cf8a288b9675fcbb2a81b5e650360288fed19a62`；B `b5`
    `55affbd5b893b87f5784215986414687a2d05003`。
  - live C（仅直接提交在 `mount-a`/`mount-b`，未推送、未进入 A/B 快照）：
    `c59d496c0602134781ca2fd94c6904b784f4ba0e`（`mount-a`）、
    `96d207d259d26fdc08c4708e2e78a9ccff292943`（`mount-b`）；`mount-a2`
    保持干净在 B `0f2b...`。
  - manifest XML SHA-256：
    `a33b14e9edede57a8ab86370878869ba46abf80ea9adc5291a9b01fb3c66a0f8`；
    manifest commit `1c6063762aa62176bcb1168be91b6ac7d75e23c4`（该文件含
    指向本次临时目录的绝对 `file://` remote URL，故 manifest hash/commit
    随 `--workdir` 变化；项目提交与文件内容 hash 不随路径变化）。
  - fixture 内容 descriptor SHA-256（manifest hash + 所有 seed 文件内容 hash）：
    `62bec624cee6ea129d845f28da89c54938b107161993474b17c4acf650bb5f82`。
    Seed 文件内容示例：`project-a/src/same.c` B 前
    `2283d3659b9413767efd6bb37f8c07f1eeff88d917dee592cc906322b4f48a03`；
    `project-b/src/same.c` A
    `cd2cfd3c4ad04aa0fdb6513801abb5b34b0487a16ff58e2751d9300fd915f66f`；
    `project-a/src/中文 空格+a%b.c`
    `1c15ba2c66624f6d2f552149adf973b00b940784a7fb3aef8b2f22532d70a1a5`。

## 真实官方 Repo 实际布局记录

`repo init/sync` v2.75 生成（非手写 `.repo`）：

- `.repo/manifest.xml` 是普通 stub 文件（含 `<include name="default.xml" />`，
  SHA-256 `33d794c99c197c2eb0726ff2cc8c4bcd532e0f3fcd75eaea3fbd10bd53675d25`）；
  `.repo/manifests/` 为真实目录，其 `.git` symlink 指向 `../manifests.git`；
  `.repo/manifests/default.xml` 与 manifest 源同为上述 `a33b14...`；
  `.repo/project.list` 为 `["mount-a", "mount-a2", "mount-b"]`。
- 每个 project mount：

| mount | project name | mount 内 `.git` | 实际 gitdir / `--git-common-dir` / `--absolute-git-dir` | project objects symlink | 真实 objects 路径 | shallow | 实际 commit |
|---|---|---|---|---|---|---|---|
| `mount-a` | `project-a` | symlink → `../.repo/projects/mount-a.git` | `.repo/projects/mount-a.git`（三者为同一目录，无 `commondir` 文件） | `.repo/projects/mount-a.git/objects` → `../../project-objects/project-a.git/objects` | `.repo/project-objects/project-a.git/objects` | false | `19a95d...` |
| `mount-a2` | `project-a` | symlink → `../.repo/projects/mount-a2.git` | `.repo/projects/mount-a2.git`（独立 gitdir/HEAD/index/refs，无 `commondir`） | 同上 → `../../project-objects/project-a.git/objects` | 与 `mount-a` **同一** `.repo/project-objects/project-a.git/objects` | false | `19a95d...` |
| `mount-b` | `project-b` | symlink → `../.repo/projects/mount-b.git` | `.repo/projects/mount-b.git`（无 `commondir`） | `.repo/projects/mount-b.git/objects` → `../../project-objects/project-b.git/objects` | `.repo/project-objects/project-b.git/objects` | false | `cf8a28...` |

- 实际 `git -C mount rev-parse --show-toplevel` 等于 mount 自身 canonical
  路径；`git -C mount rev-parse --path-format=absolute --git-path objects`
  解析到对应 `.repo/project-objects/<name>.git/objects`。即：Git 状态在
  `.repo/projects/<mount>.git`，对象库共享/定位在 `.repo/project-objects`，
  mount 内以 `.git` symlink 连接。同一 project name 的 `mount-a` 与
  `mount-a2` 复用同一 `project-a` object store，但各有独立 project gitdir；
  `project-b` 对象库独立。
- `xref index` 对每个 mount 的捕获 provenance 均为 `kind=git`、
  `status=clean`、`dirty=false`，`commit==observed_head==head_before==head_after`，
  `matched_head_blobs==captured_files==files`（A/B：`mount-a`/`mount-a2`
  各 4 个捕获文件，`mount-b` 3 个；`mount-a/src/skipped.bin` 为 NUL 二进制
  按既有规则跳过、不被捕获），`worktree_dirty_count=0`，无修改/未跟踪条目。
  provenance block 不含 host 绝对路径或 `.repo`/`project-objects` 路径。

## separate-git-dir 小控制（跨平台）

`crates/xref-index/tests/git_mount_history_split_gitdir.rs` 使用真实
`git init --separate-git-dir <tmp>/separate-git-state/<name>.git`（Git 元数据
在 mount 与 workspace 之外）：

- mount 内 `.git` 是普通 gitfile（`gitdir:` 指向外部目录），不在 mount 内
  有 `objects`；`rev-parse --show-toplevel` 等于 mount，`--absolute-git-dir`
  与 `--git-common-dir` 指向外部 state gitdir，`--is-shallow-repository=false`。
- 两个 mount 同名项目/相同相对路径 `src/same.c` 历史不同；A/B 固定捕获写
  实际 commit OID，非 manifest 声明；A/B 后 live C + dirty/untracked 不污染
  旧固定 snapshot；独立 Git oracle 与 #70 单根 core 逐字段对拍一致；原始
  blob 内容按固定 commit 仍可读。
- 全部拒绝场景在 `GIT_TRACE` 下零 Git 子进程：错/旧 pin、非法/无归属/
  未捕获路径、缺失 mapping、错 mount root、外部 Git state gitdir 作为 root、
  同 OID alternate checkout（clone 后 detach 到同一 commit）作为 root、相对
  root、C 的 dirty provenance 与 vendor 非 Git unknown provenance。
- 查询阶段只读：workspace（含 mount 与 gitfile）、外部 split state Git
  元数据/对象库、index 目录逐文件哈希前后完全不变，无 `index.lock`；
  `GIT_TRACE` 仅见只读 plumbing（每次查询恰一个 `rev-list`，无
  status/checkout/fetch/reset/gc/remote helper/live HEAD）。

该测试不冒充官方 Repo 布局；它作为便携三平台控制与普通 standalone 回归、
Linux 官方 Repo 实测互补。

## A/B/C 固定快照、HTTP oracle 与负控

本次运行生成（generation id 与时间相关，以下为实际运行值；manifest/content
固定哈希见后）：

| snapshot | generation | mount-a / mount-a2 实际 commit | mount-b 实际 commit | 状态 |
|---|---|---|---|---|
| A | `gen-1798577247199` | `19a95d...`（`project-a` a4） | `cf8a28...`（`project-b` b4） | 全部 clean |
| B | `gen-1798577247620` | `0f2b78...`（`project-a` a5，经真实 `repo sync`） | `55affb...`（`project-b` b5，经真实 `repo sync`） | 全部 clean |
| C（CURRENT） | `gen-1798577247769` | `mount-a`: null（dirty，live HEAD `c59d...`）；`mount-a2`: `0f2b78...` clean（live 保持 B） | null（dirty，live HEAD `96d2...`） | `mount-a`/`mount-b` dirty，`mount-a2` clean |

正例 HTTP（真实 `xref serve --mount-history-root` + loopback TCP）：

- A 固定 server（A 快照发布后 B 已发布、live C 已 dirty 仍固定 A）：
  - `mount-a/src/same.c` 与 `mount-a2/src/same.c`：均 200，
    `snapshot_id=gen-1798577247199`，`project_name=project-a`，
    `recorded_commit=19a95d...`，entries `[a4, a2, a1]`，与各自 mount 的
    独立 Git oracle 完全一致；两响应 `mount`/`workspace_path` 各自独立
    （同 project 共享 object store 但不同 mount identity 不混淆）。
  - `mount-b/src/same.c`：200，`project_name=project-b`，
    `recorded_commit=cf8a28...`，entries `[b4, b3, b1]`，与 `mount-a` 不同
    OID/不同历史、不混用；同相对路径 `src/same.c` 在异 mount 各自确定。
  - `mount-a/src/中文 空格+a%b.c`：literal Unicode/空格/`+`/`%` 路径 200，
    entries `[a4, a1]`，与 oracle 一致。
- B 固定 server（live `mount-a`/`mount-b` 已 dirty 在 C，仍固定 B）：
  - `mount-a/src/same.c` 与 `mount-a2/src/same.c`：200，
    `recorded_commit=0f2b78...`，entries `[a5, a4, a2, a1]`，与 B 时刻
    oracle 一致；不含 live C commit `c59d...`。
  - `mount-b/src/same.c`：200，`recorded_commit=55affb...`，entries
    `[b5, b4, b3, b1]`；不含 live C commit `96d2...`。
  - B 发布后 A 固定 pin 的 `recorded_commit`/entries 仍为 A 原值；A 原始
    commit/blob 保留：`a4` blob `200403452cf09cf2d1543e75c8580d7fe4dfa83b`、
    内容 hash `2283d365...`；`b4` blob
    `6c2fd946ae9326e664c60b3d53547d0a3efd83c0`；`b5` blob
    `fe0ed1f20e01bb3ba0bc55c83cc6e66ec141e859`。
- C 默认 CURRENT server：
  - `mount-a/src/same.c`、`mount-b/src/same.c`（pin `gen-...7769`）→
    `409 mount_file_provenance_unavailable`（dirty 不可用空成功）。
  - `mount-a2/src/same.c` → 200，记录 B commit `0f2b78...`、entries
    `[a5, a4, a2, a1]`，与 oracle 一致（clean 邻 mount 不受 dirty 影响）。

负控全部 typed fail closed（响应闭集 `code/error/retryable`，`retryable=false`、
无 `entries`，正文不含任何本地绝对 root/index/workspace/alternate/Repo
元数据或对象库路径；每个拒绝阶段 trace 文件为空，**零 Git**）：

| 负控 | 结果 |
|---|---|
| 错 pin（B/C/wrong on A server；A/C on B server；A on C server） | `409 snapshot_mismatch` |
| `mount-a/../escape.c` 非法路径 / `root=/tmp/other` 额外参数 | `400 bad_request` |
| 无 mount 归属 `loose.c` | `404 not_found` |
| 未捕获 `mount-a/skipped.bin`、`mount-a/src/missing.c` | `404 mount_file_uncaptured` |
| `HEAD` 请求 | `405` + `Allow: GET`，空 body |
| 同 OID alternate checkout（clone `project-a` 后 detach 到 A commit，映射 `mount-a=<alternate>`） | `409 mount_file_authorization_unavailable` |
| 同 project 同 OID 邻 mount 错 root（`mount-a2=<workspace>/mount-a`） | `409 mount_file_authorization_unavailable` |
| 外部 Git 元数据/对象库作为 root（`mount-b=.repo/project-objects/project-b.git`；`mount-a=.repo/projects/mount-a.git`） | `409 mount_file_authorization_unavailable` |
| 缺失 operator mapping（仅映射 `mount-b` 查询 `mount-a`） | `409 mount_file_authorization_unavailable` |
| C 的 dirty provenance（`mount-a`/`mount-b`） | `409 mount_file_provenance_unavailable` |
| 非 Git/unknown provenance（小 manifest fixture `vendor/non-git`） | `409 mount_file_provenance_unavailable` |

校验使用 #261 既有 clean/dirty/unknown、pin、路径段与授权规则，未修改
#262/#266 授权语义；同 OID alternate checkout 即使在其它路径拥有完全相同
commit/对象，也因 canonical root 不等于固定快照 `root + mount` 在 Git 前
拒绝。

## 只读、GIT_TRACE 与文件指纹证据

- 所有拒绝阶段的 `GIT_TRACE` 文件为空（`a/b/c`、wrong-root、metadata-root、
  missing-mapping、unknown 全部 `nonempty=false`，零 Git 子进程）。
- 正例 trace 仅包含共享 #70 core 的只读 plumbing：
  - A 4 次 HTTP 查询：`version` 4、`rev-parse` 8、`config` 8、`cat-file` 15、
    `ls-tree` 4、`rev-list` 4、`diff-tree` 16；
  - B 3 次：`rev-list` 3、`cat-file` 15、`diff-tree` 15、`ls-tree` 3、
    `rev-parse` 6、`config` 6、`version` 3；
  - C 1 次：`rev-list` 1、`cat-file` 5、`diff-tree` 5、`ls-tree` 1、
    `rev-parse` 2、`config` 2、`version` 1。
  - 无 status/checkout/switch/fetch/pull/push/reset/restore/commit/add/gc/
    prune/repack/pack-objects/worktree/stash/clean，无 `git-remote-*` remote
    helper，无 `rev-parse HEAD`/`--verify HEAD` 查询。
- 查询阶段前后逐文件内容/符号链接树指纹完全一致（`fingerprints_equal=true`）：
  - workspace（含全部 `.repo/projects`/`project-objects` 与 3 个 mount）：
    `a0f900276c23b34e19ee33774d4b9655c3b58de483eb25f0bb190f49aa4b2b2f`
  - index：`2752d689bba0a3cfe52ab7ce130d43f5f1d2b5482d6085cbb0291a3259544bed`
  - remotes：`08408fea49cb8e7e0b845b3647eabbb9e3f02b50d4a0c657c0ddeda406b179b6`
  - alternate checkout：`81f924282a1c7df2e27d8fc78fe4c2d8503b370f2c1a03b00efa747006cb51d9`
  - unknown-workspace/unknown-index 同样不变。
- A/B/C generation manifest 哈希前后不变：A
  `1a98f1f901d17eaef966e477374d1593d58bee820e1b1328e8a30e1529305c22`、
  B `bd3974012613d341eb6825518ccde9767d08027d96da99441e18c7af8fbd0bd0`、
  C `20d260a7d729d23e6a89a4581ab4b1305fd232dbc8ffbbfcc58bd1cb8a7607e5`；
  `CURRENT` 前后均为 C generation；无 `index.lock`。
- 与既有 #262 测试同口径，index 目录指纹排除 `xref serve` 的
  `SearcherPool` 只读打开产生的 `.reader-leases`、`*-wal`、`*-shm` 运行时
  记账文件；所有语义 index 文件、generation manifest/content/segments、
  `docids.sqlite`、facts 与 `CURRENT` 均覆盖且未变。脚本在 evidence 中显式
  记录了该排除项。

## 测试与 CI 回归

- 新增便携三平台 Rust 集成测试：
  `crates/xref-index/tests/git_mount_history_split_gitdir.rs`
  （真实 `git init --separate-git-dir` 控制，A/B/C、oracle/core、负控零 Git、
  只读指纹与 `GIT_TRACE`）。
- 新增可复现 Linux/WSL 验收脚本：`tools/verify_repo_split_layout.py`
  （真实官方 git-repo v2.75 `repo init/sync`，不提交生成语料）。
- 新增一次性显式 opt-in GitHub Actions workflow
  `.github/workflows/repo-split-layout-evidence.yml`（仅 `workflow_dispatch`，
  不加入常规 push/PR CI）：在原生 `ubuntu-latest` runner 上执行上述固定脚本，
  打包并上传 `repo-split-layout-evidence` artifact（机器可读 `evidence.json`、
  `commands.json`、实际 `git-traces/*.log`、可下载的
  `repo-split-fixture.tar.gz` 与逐文件/符号链接 SHA-256 清单/来源元数据）。
  `tools/package_repo_split_fixture.py` 仅从该次真实 `repo init/sync` 生成的
  workdir 打包三个合成 mount 与 `.repo/{projects,project-objects,manifests,
  manifests.git,manifest.xml,local_manifests,project.list}`，保留相对 symlink，
  排除 `.repo/repo` 工具源码、index、remotes/seed/unknown/alternate 目录与
  运行时 `.reader-leases`/`*-wal`/`*-shm`，并在上传前离线解包、验证相对
  symlink/Git object store 与重新构建 index。实际运行证据（exact SHA、
  run/job/artifact IDs、原始 SHA-256 与完整文件/符号链接清单）记录于下方
  “GitHub runner 独立证据”一节。
- 既有 CI 的 Linux/Windows（`.github/workflows/ci.yml`）与 macOS
  （`.github/workflows/ci-macos.yml`）均执行
  `cargo test --locked --workspace`，新集成测试自动进入三平台回归，常规 CI
  无需新增工作流步骤；真实官方 Repo 脚本需要 Linux symlink 布局与 Git >=2.45，
  由一次性 `workflow_dispatch` 的 `repo-split-layout-evidence` workflow 在
  原生 Linux runner 留证，不加入每次常规 CI，也不伪装成三平台 Repo 实测。
- 本地实际运行（全部通过）：
  - Linux/WSL 真实官方 Repo 脚本：正例/负控/只读/GIT_TRACE 全部通过
    （本文全部证据）；WSL `cargo test --locked -p xref-index --test
    git_mount_history_split_gitdir` 1 passed；既有 WSL
    `git_mount_history` 5 passed、`git_mount_history_trace` 1 passed。
  - Windows `cargo test --locked -p xref-index --test git_mount_history
    --test git_mount_history_trace --test git_mount_history_split_gitdir
    --test git_history`：9+5+1+1 = 16 passed；
    `-p xref-server --test file_mount_history --test file_mount_history_trace`：
    6+1 = 7 passed；`-p xref-cli --test mount_history_serve`：3 passed。
  - `cargo fmt --all -- --check` 通过；Windows 与 WSL `cargo clippy --locked
    -p xref-index -p xref-server -p xref-cli --tests -- -D warnings` 通过。
  （新增文件不修改生产代码或既有测试预期。）

## GitHub runner 独立证据

以下证据由一次性显式 opt-in workflow `.github/workflows/repo-split-layout-evidence.yml` 在 **GitHub 原生 Linux runner** 上实际执行上述固定脚本产生（不是手写 `.repo`，也不是本地开发端 WSL 证据的替代）：

- evidence commit：`c0f7d286806662ac299aabcacd02102dd375847b`
- workflow run：`52624622009` attempt 1（`repo-split-layout-evidence`，success，created `2026-12-29T22:10:17Z`，finished `2026-12-29T22:13:01Z`）
- job：`official-repo-split-layout`（job id `162847487634`，`https://github.com/MyTyrannosaurusBuddy/OpenXref/actions/runs/52624622009/job/162847487634`）
- artifact：`repo-split-layout-evidence`（artifact id `18188942261`，zip `56,763` bytes，GitHub 原始 digest `sha256:b68b50e64b5b7b7c639f88d4c80561c1739bcb91dadce1192acf9a4c53b9b5ad`；下载内容已直接复核一致；下载地址 `https://api.github.com/repos/MyTyrannosaurusBuddy/OpenXref/actions/artifacts/18188942261/zip`，保留至 2027-01-28）
- runner：`GitHub Actions 1000006088/Linux/X64`，`Linux 7.0.0-1024-azure x86_64`，`Python 3.12.16`，`rustc/cargo 1.99.1`，`git version 2.56.1`（>= 2.45；workflow 内置 Git <2.45 时固定构建 kernel.org Git 2.53.0 的回退路径，本次未触发）
- 固定 git-repo：`v2.75` / commit `16f1a021f00cb62b8cc8b46e60b4a62060a37dac` / launcher SHA-256 `d5a78beb87231cadcab6cf40a4db7ea563db70e67a21c249c99090fed6b448a7`；脚本 SHA-256（Linux LF）`f2c54d4d5738a86e1875c3d39da284a7079e34bc6207608cc5e2317d7ba1d65b`；构建的 release `xref` SHA-256 `6d13b17b3c783da4ba2a15f8032ca849542a5462fd02ef22e37f429d7c720560`
- 实际执行的真实 Repo 命令（`commands.json` 共 167 条命令，label/exit_code 均为 0）：`official repo init (pinned local source)`、`official repo sync A`、`official repo sync B`；`artifact-provenance.json` 记录并校验这些命令来自真实 `repo init/sync`，`evidence.json` 记录实际 `.repo/projects`/`.repo/project-objects`、A/B/C generations 与 8 组 `GIT_TRACE`（拒绝阶段 `nonempty=false`，正例只有只读 plumbing）
- 本次 run 的 A/B/C generation：A `gen-1798582373118`（mount-a/a2 `19a95d...`、mount-b `cf8a28...` clean）、B `gen-1798582373512`（`0f2b78...`/`55affb...` clean）、C `gen-1798582373598`（mount-a/b dirty、mount-a2 clean `0f2b78...`）；只读指纹 `fingerprints_equal=true`，`CURRENT` 未变，无 `index.lock`

上传 artifact 文件原始 SHA-256（均位于 `repo-split-layout-evidence` artifact 内）：

```text
8f105e59f295d64b6b35ed02400fcb279984344fc59b9204202709b760ff3e48  repo-split-fixture.tar.gz
2980703d382b99506693d642682d61dc8001646fab6b4b8c3ba6ac36335ba1ad  repo-split-fixture-manifest.json
aebe0a2e41ed5ccff1201f240146efc97a62e45bc494024320ced7a806ac0d42  artifact-provenance.json
fe7160212e96d7079ca6d182a8e0a0ce831a6dc3a5f01af3e7b647d434a5e230  repo-split-fixture-file-list.txt
a0ac13b6357b21270615425d3d4e5a7563630820c6b21870e3300d40bffcb2cd  evidence.json
49474120b88c53889ff1418c91b9a850169432735c7713f4061501003b0a5902  commands.json
abb9adff56fd73fc16664215cd13ef72dd35d83911e4c5c040d74367f96fa145  git-traces/trace-a.log
39c820bdd2a17a341fc891915af71ecd9e1f0e0ea04a1a1d90dc4994dbbe4687  git-traces/trace-b.log
81e4bb01c85e6819c3d792dc971da52a8e87aef957f9e42e12e9baa10ecdb3a5  git-traces/trace-c.log
673110e2f83253a946ecaefd43eee5be824fa69ceb17b528097093b8844724d7  offline-fixture-check.json
05ec121746162bcd2dab6fdf1b0c5ac9bedfb7106cf2b4e21da24db8bb2e3df0  offline-index-rebuild.json
36896bd792fd707cb85b9bb6abda3e2801930ac29ab06450e15adedc101b9cc9  runner-environment.txt
0f7dc91ef9d679661bcbf3fab86f2b19987e31d1180d531eb882936917dcf24a  FIXTURE-README.txt
```

artifact 内 `repo-split-fixture.tar.gz` 共 283 个 tar member / 132 files / 138 dirs / 13 relative symlinks；不含 `.repo/repo` 工具源码，不含绝对 symlink；`personal_path_scan.clean=true`（70 text files 无 `/home/`、`/Users/`、`C:\Users\`）。archive 内 4 个指向被排除 git-repo 工具 checkout 的 hook symlink 已从 fixture 排除并明确列入 `excluded_symlinks`（见下）；全部实际成员逐路径 + 文件 SHA-256 见 artifact 内 `repo-split-fixture-file-list.txt` 与 `repo-split-fixture-manifest.json`。

保留在 fixture 内的 13 个相对 symlink：

```text
repo-split-fixture/workspace/.repo/manifests/.git -> ../manifests.git
repo-split-fixture/workspace/.repo/projects/mount-a.git/hooks -> ../../project-objects/project-a.git/hooks
repo-split-fixture/workspace/.repo/projects/mount-a.git/objects -> ../../project-objects/project-a.git/objects
repo-split-fixture/workspace/.repo/projects/mount-a.git/rr-cache -> ../../project-objects/project-a.git/rr-cache
repo-split-fixture/workspace/.repo/projects/mount-a2.git/hooks -> ../../project-objects/project-a.git/hooks
repo-split-fixture/workspace/.repo/projects/mount-a2.git/objects -> ../../project-objects/project-a.git/objects
repo-split-fixture/workspace/.repo/projects/mount-a2.git/rr-cache -> ../../project-objects/project-a.git/rr-cache
repo-split-fixture/workspace/.repo/projects/mount-b.git/hooks -> ../../project-objects/project-b.git/hooks
repo-split-fixture/workspace/.repo/projects/mount-b.git/objects -> ../../project-objects/project-b.git/objects
repo-split-fixture/workspace/.repo/projects/mount-b.git/rr-cache -> ../../project-objects/project-b.git/rr-cache
repo-split-fixture/workspace/mount-a/.git -> ../.repo/projects/mount-a.git
repo-split-fixture/workspace/mount-a2/.git -> ../.repo/projects/mount-a2.git
repo-split-fixture/workspace/mount-b/.git -> ../.repo/projects/mount-b.git
```

排除的 4 个 repo 工具 hook symlink（指向被排除的 `git-repo-source/hooks`，不属于 fixture layout）：

```text
repo-split-fixture/workspace/.repo/manifests.git/hooks/commit-msg -> ../../../../git-repo-source/hooks/commit-msg (points into excluded git-repo tool source checkout/hooks)
repo-split-fixture/workspace/.repo/manifests.git/hooks/pre-auto-gc -> ../../../../git-repo-source/hooks/pre-auto-gc (points into excluded git-repo tool source checkout/hooks)
repo-split-fixture/workspace/.repo/project-objects/project-a.git/hooks/pre-auto-gc -> ../../../../../git-repo-source/hooks/pre-auto-gc (points into excluded git-repo tool source checkout/hooks)
repo-split-fixture/workspace/.repo/project-objects/project-b.git/hooks/pre-auto-gc -> ../../../../../git-repo-source/hooks/pre-auto-gc (points into excluded git-repo tool source checkout/hooks)
```

fixture 内 132 个普通文件（路径清单；逐文件 SHA-256/大小见上述 manifest/file-list 文件）：

```text
repo-split-fixture/FIXTURE-README.txt
repo-split-fixture/workspace/.repo/.repo_checkouttimes.json
repo-split-fixture/workspace/.repo/.repo_fetchtimes.json
repo-split-fixture/workspace/.repo/.repo_localsyncstate.json
repo-split-fixture/workspace/.repo/copy-link-files.json
repo-split-fixture/workspace/.repo/local_manifests/override.xml
repo-split-fixture/workspace/.repo/manifest.xml
repo-split-fixture/workspace/.repo/manifests.git/.repo_config.json
repo-split-fixture/workspace/.repo/manifests.git/FETCH_HEAD
repo-split-fixture/workspace/.repo/manifests.git/HEAD
repo-split-fixture/workspace/.repo/manifests.git/config
repo-split-fixture/workspace/.repo/manifests.git/index
repo-split-fixture/workspace/.repo/manifests.git/logs/HEAD
repo-split-fixture/workspace/.repo/manifests.git/logs/refs/heads/default
repo-split-fixture/workspace/.repo/manifests.git/logs/refs/remotes/m/main
repo-split-fixture/workspace/.repo/manifests.git/logs/refs/remotes/origin/main
repo-split-fixture/workspace/.repo/manifests.git/objects/7f/716b62404d2fc979468025e0be8e21202d012b
repo-split-fixture/workspace/.repo/manifests.git/objects/d6/67c2e086effc10db84e3f76541c77e4fdd6a0f
repo-split-fixture/workspace/.repo/manifests.git/objects/e1/cb4d46e12fa91916ffe3319afc0965040c8ab3
repo-split-fixture/workspace/.repo/manifests.git/packed-refs
repo-split-fixture/workspace/.repo/manifests.git/refs/heads/default
repo-split-fixture/workspace/.repo/manifests.git/refs/remotes/m/main
repo-split-fixture/workspace/.repo/manifests/default.xml
repo-split-fixture/workspace/.repo/project-objects/project-a.git/HEAD
repo-split-fixture/workspace/.repo/project-objects/project-a.git/config
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/0f/2b78761397ee4a5c168995061cfe828493276c
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/0f/7ab63e1419d0c130363e2998631928317e9a7e
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/19/a95d2886bf120254ba87c1c10f6d9a9b491de5
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/1e/351ef63ac94c951b51ba6a004e6e244fa3519c
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/20/0403452cf09cf2d1543e75c8580d7fe4dfa83b
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/24/dd22ff03f29b435b07dec19c276ce1cf34e290
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/2f/c9ff1233101248e02ca9e83fc263cb428b1dbe
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/4a/9bf38652c757be0cf73a42776a296bc1dc1d23
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/50/aa3eedb43477b8bc50c5fc2b977a6b4a00bc05
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/61/10bb715ba0bf51f64fae0ee1283022ecfafbe3
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/85/c71da57da72a6db52968ad9fd239a4a7a083d2
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/8e/e41feac37e934f1931ed6c3104c8fcb6912e03
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/90/cf5540bbb8f826575a05492e95375cc2b3980b
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/91/affe485e51c02a6c57953590cb780312215ffb
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/96/db3e1c616a9650209b6a2491a6a663261c7edf
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/9e/d986f682e7b42f60f2675fe6ddef5e75077476
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/b4/bfdbac8e06dc51c8253a9cb1c4d92ebbdf05d9
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/c5/9d496c0602134781ca2fd94c6904b784f4ba0e
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/d0/b2fa78e5c2c7e5f9b3092ae0cdedec9ea80ee0
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/d2/ae4384f828dad160fafdca2bbe9439590fce05
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/d9/ad817abab79d22512a22df473d152c22ec0fe3
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/dd/9fbf9d5bb2cc6d23279ed46e44294bc1c57734
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/de/cbeaf9838fd065e01d1a6f37ba561f10bfeb99
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/f0/4e604d5a0da4018dfd20a80418d63bdafe6b32
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/f1/bcf3c30fa212a5855e35812aca0d82ca147269
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/f2/bd4a80da710fa17e05f514e4285f89cb93c250
repo-split-fixture/workspace/.repo/project-objects/project-a.git/objects/f3/e845feeeed45c5b320a0551309dc5d954c42bd
repo-split-fixture/workspace/.repo/project-objects/project-b.git/HEAD
repo-split-fixture/workspace/.repo/project-objects/project-b.git/config
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/14/eb5efc068ab12ba59fe673e184828e2c313641
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/17/e9a25d0a889ac3080a766de34b75d4381c463a
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/3c/9981842a5451dfedbd41cb357e429d784f0136
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/48/a2d01dff7e0aa9d88175e4f9f42359ad294813
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/53/7ba0d2217980e409551f07065344efcd97604d
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/55/affbd5b893b87f5784215986414687a2d05003
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/5c/ccc7079e51a78fb7a6d4c40d79237c54cc7e62
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/66/ed32c84d6ab8ddf0f0c9fcb3326de9cc57e38d
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/6c/2fd946ae9326e664c60b3d53547d0a3efd83c0
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/71/72a9f933483196e71db7d709139dda1b099b91
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/72/9d7a9ddaaa187841d308d48bbd0a07eb71f509
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/7a/7ca04c789efc317d78f0c4d4500f8196695138
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/8a/8da04cd95bf22d5fa091692625b039ab845af7
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/93/8dd588344bfaaa75146f5617ffdf8b0c1b280a
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/96/d207d259d26fdc08c4708e2e78a9ccff292943
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/a8/38cc42e53ce5d3f76047a8566ebeb56b2fba18
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/cc/aa29e20f019a1aba5eb64c903888255902e919
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/cf/8a288b9675fcbb2a81b5e650360288fed19a62
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/d6/0ea30dd97b579301beed457a134cdea05b4dd1
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/db/68811f5aa3cc4924e6e0d5d33886271b590f51
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/e2/81b93cc16fb7e921c1c61a355b4459e873de8f
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/e7/030e851c51c0bb74bf926fe2e94b98e1bb48f6
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/f7/7378b8393a639bd6658081e077afb84daddff9
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/fc/4a281013966d66991a4446af22f0b5126a73c6
repo-split-fixture/workspace/.repo/project-objects/project-b.git/objects/fe/0ed1f20e01bb3ba0bc55c83cc6e66ec141e859
repo-split-fixture/workspace/.repo/project.list
repo-split-fixture/workspace/.repo/projects/mount-a.git/.repo_config.json
repo-split-fixture/workspace/.repo/projects/mount-a.git/COMMIT_EDITMSG
repo-split-fixture/workspace/.repo/projects/mount-a.git/FETCH_HEAD
repo-split-fixture/workspace/.repo/projects/mount-a.git/HEAD
repo-split-fixture/workspace/.repo/projects/mount-a.git/MERGE_RR
repo-split-fixture/workspace/.repo/projects/mount-a.git/config
repo-split-fixture/workspace/.repo/projects/mount-a.git/index
repo-split-fixture/workspace/.repo/projects/mount-a.git/logs/HEAD
repo-split-fixture/workspace/.repo/projects/mount-a.git/logs/refs/remotes/m/main
repo-split-fixture/workspace/.repo/projects/mount-a.git/logs/refs/remotes/origin/main
repo-split-fixture/workspace/.repo/projects/mount-a.git/packed-refs
repo-split-fixture/workspace/.repo/projects/mount-a.git/refs/remotes/m/main
repo-split-fixture/workspace/.repo/projects/mount-a.git/refs/remotes/origin/main
repo-split-fixture/workspace/.repo/projects/mount-a2.git/.repo_config.json
repo-split-fixture/workspace/.repo/projects/mount-a2.git/FETCH_HEAD
repo-split-fixture/workspace/.repo/projects/mount-a2.git/HEAD
repo-split-fixture/workspace/.repo/projects/mount-a2.git/config
repo-split-fixture/workspace/.repo/projects/mount-a2.git/index
repo-split-fixture/workspace/.repo/projects/mount-a2.git/logs/HEAD
repo-split-fixture/workspace/.repo/projects/mount-a2.git/logs/refs/remotes/m/main
repo-split-fixture/workspace/.repo/projects/mount-a2.git/logs/refs/remotes/origin/main
repo-split-fixture/workspace/.repo/projects/mount-a2.git/packed-refs
repo-split-fixture/workspace/.repo/projects/mount-a2.git/refs/remotes/m/main
repo-split-fixture/workspace/.repo/projects/mount-a2.git/refs/remotes/origin/main
repo-split-fixture/workspace/.repo/projects/mount-b.git/.repo_config.json
repo-split-fixture/workspace/.repo/projects/mount-b.git/COMMIT_EDITMSG
repo-split-fixture/workspace/.repo/projects/mount-b.git/FETCH_HEAD
repo-split-fixture/workspace/.repo/projects/mount-b.git/HEAD
repo-split-fixture/workspace/.repo/projects/mount-b.git/MERGE_RR
repo-split-fixture/workspace/.repo/projects/mount-b.git/config
repo-split-fixture/workspace/.repo/projects/mount-b.git/index
repo-split-fixture/workspace/.repo/projects/mount-b.git/logs/HEAD
repo-split-fixture/workspace/.repo/projects/mount-b.git/logs/refs/remotes/m/main
repo-split-fixture/workspace/.repo/projects/mount-b.git/logs/refs/remotes/origin/main
repo-split-fixture/workspace/.repo/projects/mount-b.git/packed-refs
repo-split-fixture/workspace/.repo/projects/mount-b.git/refs/remotes/m/main
repo-split-fixture/workspace/.repo/projects/mount-b.git/refs/remotes/origin/main
repo-split-fixture/workspace/mount-a/README.md
repo-split-fixture/workspace/mount-a/a.txt
repo-split-fixture/workspace/mount-a/skipped.bin
repo-split-fixture/workspace/mount-a/src/same.c
repo-split-fixture/workspace/mount-a/src/中文 空格+a%b.c
repo-split-fixture/workspace/mount-a/untracked-live.c
repo-split-fixture/workspace/mount-a2/README.md
repo-split-fixture/workspace/mount-a2/a.txt
repo-split-fixture/workspace/mount-a2/skipped.bin
repo-split-fixture/workspace/mount-a2/src/same.c
repo-split-fixture/workspace/mount-a2/src/中文 空格+a%b.c
repo-split-fixture/workspace/mount-b/b.txt
repo-split-fixture/workspace/mount-b/docs/guide.txt
repo-split-fixture/workspace/mount-b/src/same.c
repo-split-fixture/workspace/mount-b/untracked-live.c
```

workflow 在上传前解包 artifact 到独立目录并实际验证：`mount-a`/`mount-a2`/`mount-b` `.git` symlink 指向 `../.repo/projects/<mount>.git`、三个 project objects symlink 指向共享 `project-objects`、`manifests/.git` 指向 `../manifests.git`；离线重新构建 `xref index` 成功（`offline-index-rebuild.json` 记录正确捕获 13 files、2 skipped 等）；独立 Git `cat-file`/`show` 复核 A commits 与原始 `src/same.c` blob 哈希。

## 明确未覆盖范围

- 不在 Windows/macOS 上执行官方 Repo split layout（官方布局 symlink 在
  Windows 本身受限）；这两平台由 `--separate-git-dir` 便携测试和既有
  standalone 测试覆盖，不宣称官方 Repo 布局跨平台实测。
- 不访问公司 AOSP/Android 全树，不验证 Soong、部署、多仓全树/聚合历史、
  worktree 模式（`repo init --worktree`）、所有 submanifest/superproject 组合；
  只验证默认 Repo split layout（`.repo/projects` + `.repo/project-objects`）。
- Repo 布局与 shallow/promisor/partial-clone、对象缺失的组合未单独构造；
  这些能力边界沿用 #261 已验普通 standalone Git 测试（shallow 返回 typed
  incomplete，promisor/partial 与缺失对象 fail closed），本交付不扩大声称
  Repo 布局下这些边界的实测覆盖。
- 不新增 UI/MCP、热切、GC、远程 federation 或部署能力；授权语义仍严格限定
  operator 显式映射的固定快照 mount root，不搜索任意外部 Git 目录。
