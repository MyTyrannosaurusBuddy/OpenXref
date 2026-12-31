# 真实 Git linked worktree 固定捕获与身份验收（#271）

本文件记录 [issue #271](https://github.com/MyTyrannosaurusBuddy/OpenXref/issues/271)
（父 #33，承接 #268）在**公开临时本地 Git fixture** 上的真实 `git worktree add`
linked worktree 验收。基线提交
`b628a3e7019f45727325a909a1b8a46f4fff1f87`；**没有生产代码修改**（仅新增
跨平台回归测试与本文档/范围说明）。不访问公司/AOSP checkout，不扩大授权，
不扩展 Repo 方言、Soong、全树、远程 federation、Web/MCP，也没有新增 history
接口。

## 结论摘要

- 自建普通 Git primary checkout + 两个真实 `git worktree add` linked worktree
  （`.git` 是 gitfile `gitdir: <primary>/.git/worktrees/<name>`；每个 worktree
  有独立 admin gitdir/HEAD/index/branch/dirty，但 `--git-common-dir` 与对象库
  均为 primary `.git`）。现有 #33 捕获与 #261/#262/#266 固定快照 mount history
  **完全兼容**该布局：两个相对 mount 同时捕获时实际 commit、branch、dirty/unknown
  和同相对路径名内容互不混淆；A/B/C 固定 pin 的内容/metadata 不漂移；同 OID
  错 root 在 Git 前拒绝。
- 没有发现需要生产代码修复的缺陷：`source::observe` 的 `.git` 存在性检查 +
  `git rev-parse --show-toplevel` canonical 等于根目录、每 worktree `HEAD` /
  `git status` / `git ls-tree`，以及 `history.rs` 对 Git worktree top-level 的
  校验，对 linked worktree gitfile 与 #268 split layout 同样成立。未破坏
  standalone / `.repo` / Repo split layout 既有行为。
- 公开暂存副本中**故意无效/缺失 gitdir** 的 `.git` gitfile、garbage gitfile、
  或没有 `.git` 的普通目录：捕获可继续但明确 `unknown`/`directory`，绝不回退
  继承外部 primary 或无授权路径的 HEAD/commit；捕获与 history 查询不改写源
  worktree、gitfile、`.git` 对象/refs 或旧 generation/CURRENT（明确的 fixture
  构造与 `xref index` 发布除外），不自动 fetch/reset/checkout。
- 常规三平台 CI（`cargo test --locked --workspace`）无需新增步骤即可自动跑新
  集成测试。实际本地验证：Windows 原生 + WSL Linux（见下）；**macOS 原生
  linked-worktree 实验未在本地运行**，不冒称已本地验证。

## 固定版本与环境

- 真实 fixture 的 commit/日期/作者固定、显式 `git init --object-format=sha1`、
  文件内容为 LF 字节且 `core.autocrlf=false`/`commit.gpgsign=false`，Windows
  与 WSL/Linux 生成的 commit/tree/blob SHA 完全一致（见下节）。Git 版本：
  - Windows 原生：`git version 2.53.0.windows.2`。
  - WSL/Linux：`git version 2.53.0`（复用 #268 构建的
    `/tmp/issue268/git-install/bin/git`，满足 history core `>=2.45` /
    `GIT_NO_LAZY_FETCH` 要求）。
  - WSL 系统 Git `2.43.0` 仅运行 capture/HTTP 非 history 子集（3 + 2 passed）；
    history opt-in 仍需 Git `>=2.45`，未放宽该既有最低版本。
- WSL 发行版 Linux（Linux），Git fixture 使用真实 `git init`、
    `git worktree add -b`、`git commit`、`git worktree` admin 目录、真实文件
   写入；HTTP 使用真实 loopback TCP `xref serve`。
- 固定 SHA（Windows/Linux 一致，测试内直接断言）：

| 对象 | SHA-1 |
|---|---|
| primary initial commit（branch `main`） | `b0ff8438d9fa098ed35ddbeedd593e8028bd470a` |
| mount A commit A（branch `branch-a`） | `946044385502288fdc9688e3ab4842e25652c3d5` |
| mount B commit B（branch `branch-b`） | `7436df54be2709b07d2418bd9e1ce45c92e28188` |
| mount A commit B（branch-a 移动后，修改 `src/same.c`、删除 `src/gone.c`、修改 `src/keep.c`） | `a84d7a7757a7847b5e6ad8904ede49ca5cba6029` |
| A `src/same.c` blob | `41e6629587b653445885abddd31395179c55bf5b` |
| B `src/same.c` blob | `8246b3927a8594d50e1081644ac33bd2444d4f76` |
| AB `src/same.c` blob | `7b7e965dbd4a521e52d64459283637491ba3bd0e` |
| A `src/中文 空格+a%b.c` blob | `6dab9889983665a91555b7144ae06bbbce62d709` |
| B `src/中文 空格+a%b.c` blob | `adf76938b910aa8516531ebedc774f9643d093aa` |

- fixture 布局（全部为公开临时目录，路径含空格与非 ASCII）：

```text
<tmp>/primary/                         普通 Git primary checkout（branch main）
<tmp>/workspace/.repo/manifest.xml     project shared/project -> "mount one 空格"（声明 revision="branch-b"）
                                        project shared/project -> "mount 二 中文"（声明 revision="branch-a"）
                                        project vendor/project  -> "vendor/non-git"
<tmp>/workspace/mount one 空格/        linked worktree A（实际 branch-a）
<tmp>/workspace/mount 二 中文/         linked worktree B（实际 branch-b）
<tmp>/workspace/vendor/non-git/        普通无 Git 邻接目录
```

主 manifest 故意把两个 mount 的 `revision` 声明写成交叉的 sibling branch 名
（A 声明 `branch-b`、B 声明 `branch-a`）；捕获身份只取各 mount 实际 HEAD，声明
branch 不进入 `source_revision`/workspace block，也不泄漏到 HTTP。

## 实际 Git linked worktree 布局与 oracle

真实 `git worktree add` 生成后由测试直接记录/断言（Windows 与 WSL 实际输出
路径前缀不同，结构一致）：

| 项 | mount A (`mount one 空格`) | mount B (`mount 二 中文`) |
|---|---|---|
| `.git` 类型 | 普通文件 gitfile | 普通文件 gitfile |
| gitfile 内容 | `gitdir: <primary>/.git/worktrees/mount-one-空格` | `gitdir: <primary>/.git/worktrees/mount-二-中文` |
| `rev-parse --show-toplevel` canonical | 等于 mount A 自身 | 等于 mount B 自身 |
| `rev-parse --git-dir` / `--absolute-git-dir` canonical | `<primary>/.git/worktrees/mount-one-空格`（与 B 不同） | `<primary>/.git/worktrees/mount-二-中文`（与 A 不同） |
| `rev-parse --git-common-dir` canonical | `<primary>/.git` | `<primary>/.git`（与 A 相同） |
| `rev-parse --path-format=absolute --git-path objects` canonical | `<primary>/.git/objects` | `<primary>/.git/objects`（共享） |
| `rev-parse HEAD` | commit A `946044...` | commit B `7436df...` |
| `rev-parse --abbrev-ref HEAD` | `branch-a` | `branch-b` |
| `git status --porcelain=v1 --untracked-files=all` | 空（clean） | 空（clean） |
| 对象共享 oracle | `git cat-file -t <commit_b>` = `commit` | `git cat-file -t <commit_a>` = `commit` |

- primary `main` 停在 initial commit `b0ff...`，与两个 worktree HEAD 均不同。
- 独立 Git oracle 同时验证固定 commit/tree/blob：`git rev-parse <commit>:<path>`
  与 `git show <commit>:<path>` 对拍固定 blob SHA 与真实磁盘字节（含
  `src/中文 空格+a%b.c`）；`src/same.c` 同路径在 A/B 分别是不同 blob
  `41e662...` / `8246b392...`，A 移动分支后为 `7b7e965d...`。
- 捕获测试额外断言 Git 命令产生版本字符串以 `git version ` 开头（实际环境记录
  见上节；不把环境版本写入 manifest）。

## 固定捕获、A/B/C pin 与 HTTP 行为

`crates/xref-index/tests/linked_worktree_capture.rs` 与
`crates/xref-cli/tests/linked_worktree_capture.rs` 覆盖：

1. **A（full manifest 与 CLI `--mount` 两个相对 mount 同时捕获）**
   - `xref index <workspace> -o <index> --mount "mount one 空格" --mount "mount 二 中文"`
     实际发布 A：`selection.selected_mounts` 排序后为两个规范化 mount，
     `captured_files=8`（每个 mount 4 个文件）。
   - 每个 mount 的 `workspace_repositories.repositories[]` 条目保留独立
     `mount`、同名 `name="shared/project"`、`files=4`、
     `source_revision.kind=git`、`status=clean`、
     `commit==observed_head==head_before==head_after` 为各自实际 commit，
     `dirty=false`，`matched_head_blobs==captured_files==4`，
     `worktree_dirty_count=0`，`source_fingerprint` 均为 64 位小写 hex 且两
     mount 不同；`revision_override=null`。block 中不含 host 绝对路径、
     `.git/worktrees`、manifest 声明 branch 名或 sibling commit 泄漏。
   - 普通无 Git 邻接目录作为 workspace 映射 mount 时
     `kind=directory, status=unknown, commit/observed_head/dirty=null`，文件
     仍按普通目录捕获；直接索引该邻接目录同样是 directory unknown。
   - 从 standalone linked root（`mount one 空格` 工作树根自身，直接
     `xref index <linked-root>`）捕获：`workspace_repositories` 缺席，顶层
     `source_revision` clean 绑定该 linked root 实际 commit A；dirty 后直接
     重建为 `status=dirty, commit=null, observed_head=commit A`。
   - 捕获期前后逐文件哈希源 workspace（含 gitfile/worktree 文件）与 primary
     （含 `.git` refs/objects/worktrees admin/index/logs/HEAD）完全一致；无
     `index.lock`；`GIT_TRACE` 显示捕获只调用只读 `rev-parse`/`status`/
     `ls-tree`，无 fetch/pull/push/reset/checkout/switch/restore/commit/add/
     worktree/stash/clean/gc/prune/repack/pack-objects。
   - **identity 说明**：两个 mount 的 Git `--git-common-dir` 相同（允许共享
     仓库/对象库设计），但 manifest/HTTP 不输出 common-dir 或宿主路径；每个
     repository 的 `mount` 身份、`source_revision.commit` / `capture.
     source_fingerprint` 及其所属 `snapshot_id`/generation 彼此可区分且绑定
     到固定快照。

2. **B（只移动 mount A 的 branch-a，修改 + 删除 tracked 文件）**
   - mount A 新 commit `a84d7a...`：修改 `src/same.c`、删除 `src/gone.c`、
     修改 `src/keep.c`；mount B 保持 `7436df...` 不变。
   - 重建发布新 generation B（`noop=false`）：A mount `files=3`、clean、
     commit `a84d7a...`、captured/matched=3；B mount `files=4`、clean、
     commit `7436df...`；A fingerprint 变化而 B fingerprint 不变。
   - 旧 A generation manifest 字节不变；已打开旧 A `Searcher` 的 metadata/
     文件内容仍为 A（`src/same.c` A 内容仍可读、`src/gone.c` 仍存在），不随
     分支移动或 `CURRENT` 换代漂移。
   - HTTP 固定 pin A/B：`/api/v1/workspace?snapshot_id=...` 返回各自 A/B
     commit/clean/dirty=false/selection/fingerprint；`/api/v1/file` 读
     `mount one 空格/src/same.c` 与 `mount 二 中文/src/same.c` 同名不同内容，
     `/api/v1/search` 只命中对应 mount 路径；A 中 `gone_alpha`/`sentinel_alpha_a`
     在 B pin 不存在（B 中 `gone_alpha` 404），旧 A 服务进程仍返回 A 内容；
     错/旧 pin 返回 typed `409 snapshot_mismatch`，未知扩展参数按全局约定忽略。
   - 特殊路径 `src/中文 空格+a%b.c` 经 URL 编码后 `/file`、`/search` 与
     mount-history 均按字面 UTF-8 路径工作。

3. **C（dirty + unknown）**
   - mount A 工作树修改 `src/same.c`、未暂存删除 `src/keep.c`、新增未跟踪
     `src/untracked 空格.c`；mount B 保持 clean；`vendor/non-git` 保持无 Git。
   - 重建 C：mount A `kind=git, status=dirty, commit=null, observed_head=
     a84d7a..., dirty=true`，`modified_in_index=[src/same.c]`、
     `untracked_in_index=[src/untracked 空格.c]`，`worktree_dirty_count>=3`
     且 sample 含 `" M src/same.c"` / `" D src/keep.c"` /
     `"?? src/untracked 空格.c"`；mount B 仍 clean 绑定 `7436df...`；
     `vendor/non-git` 仍 directory unknown。
   - HTTP workspace C 对 mount A 返回 `revision="unknown"`、
     `revision_status="dirty"`、`commit=null`、`observed_head=a84d7a...`、
     `dirty=true`，仍从固定 C 快照读取脏字节/未跟踪文件并搜索；旧 A/B 固定
     server 与 manifest 在 C 发布后逐字段/字节不变，不读 live HEAD/CURRENT。
   - 两个 worktree 的 live HEAD 与 branch ref 保持实际值——不把声明 branch
     或 sibling 的 HEAD 当作当前 mount 实际 commit。

## 无效/缺失 worktree gitdir 负控与边界

- 对**公开临时副本**（不改原 fixture）构造三类映射 workspace mount 与直接
  standalone 根：
  - `broken-missing`：`.git` gitfile 指向不存在的
    `<copy>/missing-worktree-gitdir`；
  - `broken-garbage`：`.git` 内容不是 gitdir；
  - `plain-no-git`：只有普通文件、没有 `.git`。
- 捕获均可继续且诚实分类：
  - 两个 broken mount 在工作区 block 中为 `kind=unknown, status=unknown,
    commit=null, observed_head=null, dirty=null`，安全 reason 为
    `could not be verified as a Git work tree root`（minimal capture 只含
    `captured_files`/`source_fingerprint`）；直接索引 broken root 为
    `kind=git, status=unknown` 且 commit/observed/dirty=null；block/HTTP 不
    泄漏 host 路径、缺失 gitdir 路径、`.git/worktrees`、primary/sibling
    commit 或声明 branch。
  - `plain-no-git` 为 `kind=directory, status=unknown`，commit/observed/
    dirty=null。
- **不误继承外部 primary**：
  - 将 `inside-broken`（无效 gitfile）与 `inside-plain`（无 `.git` 普通
    子目录）放进 primary worktree 内直接捕获：前者保持 git unknown（null
    observed/commit），后者保持 directory unknown；测试先用原生 Git oracle
    确认 `git -C inside-plain rev-parse --show-toplevel` 会解析到 enclosing
    primary，再断言 xref 顶层 provenance 没有继承 primary HEAD。
  - 上述捕获前后原 workspace/primary `.git` 对象/refs/HEAD/logs 逐文件哈希
    不变；副本 gitfile 不变；原 fixture 源文件不变；不存在自动
    fetch/reset/checkout 或未经授权路径搜索。
- **边界**：不新增自动 discovery 或对任意嵌套拓扑的递归扫描；linked
  worktree 仅通过现有公开入口（根目录直接索引、`.repo` manifest 映射或
  CLI `--mount` 显式选择）捕获。broken/missing gitdir 的“继续捕获为 unknown”
  是既有 `source::observe` 的 fail-safe 行为，不是修复/重建 worktree 元数据。

## 现有 history opt-in 的 linked root 验证（无新接口）

- 库级 `recent_mount_file_history_for_snapshot`（#261）与 CLI
  `xref serve --mount-history-root <MOUNT>=<ABS_LINKED_ROOT>`（#266）直接
  接受真实 linked worktree mount 根（`.git` gitfile / admin gitdir / shared
  common-dir 对象库），无需生产改动：
  - 发布 A 后移动 branch-a 并发布 B，A 成为旧固定 pin（`CURRENT=B`）。
    用旧 pin A 查询两个授权 linked root：200，`recorded_commit` 分别为各自
    A 实际 commit（非 B/live），`mount`/`project_name`/`workspace_path`/
    `repo_relative_path` 正确，`entries` 与独立原生 Git `git log --format`
    oracle 完全一致；两 mount 条目/commit 不同；特殊 Unicode/空格路径条目
    与 oracle 一致。
  - 同 OID alternate checkout：从 primary clone 后 `checkout --detach` 到
    旧 A commit（同一 40 位 OID、同一 blob、不同 canonical root）；将其作为
    `MOUNT_A` 的授权 root 查询旧 pin A：库返回 `MountRootMismatch`，CLI
    HTTP 返回 typed `409 mount_file_authorization_unavailable`，错误不回显
    任何本地 root，且独立 `GIT_TRACE` 为**空**（零 Git 子进程）。同 pin
    错误（A server 上 B pin）返回 `409 snapshot_mismatch`；缺少 mapping 返回
    `MountNotAuthorized`/authorization 错误。
  - standalone linked root 也满足现有 `recent_file_history` 的“单一 Git
    worktree top-level”校验：在 branch-a 已移动后仍可按旧 commit 读 linked
    root 历史并与 oracle 对拍。
  - 正例 `GIT_TRACE` 仅含共享 #70 core 的只读 plumbing（`version`、
    `rev-parse --show-toplevel`/`--is-shallow-repository`/`--git-path`、
    `config`、`cat-file`、`ls-tree`、`rev-list`、`diff-tree`），无 status/
    fetch/checkout/reset/commit/add/worktree/gc/prune/repack/pack-objects/
    remote helper，也无 `rev-parse HEAD`/`--verify HEAD`；查询前后 workspace
    （含 gitfile）、primary（含 `.git` admin/objects/refs）、alternate 与
    index 逐文件哈希不变，无 `index.lock`。
- 仍沿用既有限制：Git >=2.45、`GIT_NO_LAZY_FETCH=1`、单授权 mount、无跨仓/
  全树/rename follow/迁移后 alternate root；未新增 history 接口或放宽
  partial/promisor/shallow 语义。

## 测试与复现

新增测试（公开临时 Git，无私有坐标，固定 fixture SHA）：

- `crates/xref-index/tests/linked_worktree_capture.rs`（4 tests）：真实
  gitfile/`rev-parse`/branch/status/object-store oracle；A/B/C 固定捕获与
  `source_revision` dirty/unknown；旧 generation 不可变；只读树指纹；standalone
  linked root；普通无 Git 邻接目录；broken/missing gitdir 公开副本与
  inside-primary 负控；旧 pin mount history（库级）+ 同 OID 错 root。
- `crates/xref-cli/tests/linked_worktree_capture.rs`（3 tests）：真实
  `xref index`（`--mount` 与 full manifest）+ 真实 TCP `xref serve` 固定 A/B/C
  pin 的 `/workspace`、`/file`、`/search` 正/负例；standalone linked root/plain
  目录 HTTP；broken/missing gitdir 公开副本的 CLI 捕获/HTTP unknown/只读/无泄漏；
  捕获 `GIT_TRACE`；`--mount-history-root` 旧 pin/错误 pin/同 OID 错 root、
  零 Git trace 与只读指纹。

实际运行结果（本 worktree，全部通过）：

| 环境 | 命令 | 结果 |
|---|---|---|
| Windows（Git 2.53.0.windows.2） | `cargo test --locked -p xref-index --test linked_worktree_capture` | 4 passed |
| Windows | `cargo test --locked -p xref-cli --test linked_worktree_capture` | 3 passed |
| WSL/Linux（Git 2.53.0） | `cargo test --locked -p xref-index --test linked_worktree_capture` | 4 passed |
| WSL/Linux（Git 2.53.0） | `cargo test --locked -p xref-cli --test linked_worktree_capture` | 3 passed |
| WSL/Linux（系统 Git 2.43.0） | 同上 `-- --skip linked_worktree_history` / `-- --skip cli_mount_history` | 3 + 2 passed（仅 capture/HTTP） |
| Windows（既有回归） | `cargo test --locked -p xref-index --test source_provenance --test git_history --test git_mount_history_split_gitdir` | 7 + 9 + 1 passed |
| Windows（既有回归） | `cargo test --locked -p xref-index --test workspace_mounts --test workspace_mount_subset` | 4 + 5 passed |
| Windows（既有回归） | `cargo test --locked -p xref-server --test workspace_provenance_normalization` | 3 passed |
| Windows（既有回归） | `cargo test --locked -p xref-server --test api_v1 workspace` | 6 passed（80 filtered） |
| Windows（既有回归） | `cargo test --locked -p xref-cli --test mount_history_serve` | 3 passed |
| WSL/Linux（Git 2.53.0，既有回归） | `cargo test --locked -p xref-index --test source_provenance --test git_history --test git_mount_history_split_gitdir` | 7 + 9 + 1 passed |
| Windows | `cargo fmt --all -- --check`；`cargo clippy --locked --workspace --all-targets -- -D warnings` | passed |

WSL 复现（Git 2.53.0 置于 PATH 前；系统 Git 2.43 仅跑 capture 子集）：

```bash
export PATH=/tmp/issue268/git-install/bin:/workspace/.cargo/bin:/usr/local/bin:/usr/bin:/bin
cargo test --locked -p xref-index --test linked_worktree_capture
cargo test --locked -p xref-cli --test linked_worktree_capture
```

## 未覆盖/不声称范围

- 未在原生 macOS 上本地运行 linked-worktree fixture；常规 `ci-macos.yml`
  会在可用 runner 上执行 `cargo test --locked --workspace`，但本报告不冒称
  已有 macOS 本地实测证据。Windows 原生已实测（Git 2.53.0.windows.2），
  Linux 经 Linux 实测（Git 2.53.0；系统 2.43.0 仅 capture/HTTP）。
- 不新增自动 linked worktree discovery / nested worktree 拓扑支持；不改变
  Repo 方言（groups/remote/default revision/remove-project/local override 其他
  形式）、Soong、AOSP 全树/部署、远程 federation、Web/MCP、Repo `--worktree`
  模式，也未宣称 Repo split layout 与 shallow/promisor/缺对象组合。
- provenance 不新增 branch/common-dir 字段：实际 branch 只作为 Git oracle
  对拍与“不得冒充 commit”的验证，固定身份仍是捕获期真实 commit + mount +
  `source_fingerprint`（以及其所属 `snapshot_id`）；声明 branch 不入身份。
- history opt-in 保留既有 Git >=2.45、单授权 mount、只读 plumbing 与所有
  拒绝语义；未开发新 history 接口，不改 Web/MCP/索引格式。
