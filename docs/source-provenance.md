# 单仓/非 Git 目录源码 provenance（#33 切片）

目标：索引时记录可验证的源码 revision/状态，写入该 generation 的不可变
`manifest.json`，通过已有带 `snapshot_id` pin 的 `GET /api/v1/workspace`
只读展示。Git HEAD 只是观测值，不是捕获内容的证明；不能证明精确 commit 时
必须降级为 `dirty` 或 `unknown` 并说明原因。

## 覆盖范围

- 普通单仓：索引根目录本身是 Git worktree 根目录（根下有 `.git` 目录、
  linked worktree 的 `.git` gitfile 或 split-layout symlink，且
  `git rev-parse --show-toplevel` 规范化后等于根目录）。#271 已用真实
  `git worktree add` linked worktree 验证：`.git` gitfile 指向 primary
  `.git/worktrees/<name>`，各 worktree 独立 HEAD/branch/dirty 但共享
  `--git-common-dir` 对象库；声明 branch/sibling HEAD 不作为当前 mount
  commit，详见 `docs/linked-worktree-capture.md`。
- 非 Git 目录：根目录没有 `.git`，直接从工作目录捕获。
- `.repo` 映射的两个真实本地 Git mount（本切片）：对每个已映射 mount 单独
  观测实际 Git 状态，按 mount 区分同名项目，不把 manifest 的 branch 声明、
  父仓或 builder commit 当作子仓 revision。
- `.repo/local_manifests/*.xml` 的**单一 local override 形式**（#58）：
  `<manifest><extend-project name="<已存在且名称唯一项目>" revision="<非空声明>"/></manifest>`。
  声明只作为 `revision_override` 元数据分别呈现；实际 `source_revision.commit`
  / `observed_head` / HTTP `revision` 始终来自真实 mount HEAD。非法/不支持
  形式 fail closed（构建报错，不发布/不改旧快照）。
- 标准 repo root manifest stub 与 include 根解析由 #126 支持；固定快照
  manifest 项目子集捕获（按规范化 workspace-relative mount 路径，可选
  `--mount` 重复参数）由 #127 支持（均见下节）。仍不覆盖：AOSP 全量多仓/
  嵌套 worktree 自动发现、完整 repo manifest/local manifest 方言（主 manifest 的
  `remove-project`/`extend-project`、local override 的 `remove-project`/
  `project`/`include`/path override、groups/remote/default revision 选择等）、
  远端同步、repo filter、历史导航、完整多仓库分布式模型。

## 多仓 `.repo` mount 的版本化元数据（#33 新切片）

当根目录存在 `.repo/manifest.xml` 且映射了项目 mount 时，generation manifest
增加可选的有版本区块：

```json
{
  "schema_version": 1,
  "kind": "openxref-workspace-repositories",
  "mode": "repo_manifest_mounts",
  "repositories": [
    {
      "name": "project/name",
      "mount": "mount-one",
      "files": 1,
      "source_revision": { "schema_version": 1, "kind": "git", "status": "clean", "commit": "...", "observed_head": "...", "dirty": false, "reason": "...", "capture": {} }
    }
  ]
}
```

- 每个映射 mount 在捕获前后各做一次真实 Git 观测（仅当 mount 自身是 Git
  worktree 根）；捕获文件按最长 mount 前缀归组，使用 mount 相对路径与
  HEAD tree blob 逐文件对拍。只有 clean、worktree 前后稳定且所有捕获文件
  匹配 HEAD blob 时才记录 `commit`；dirty/unknown 时 `commit=null`。
- `mount` 字段保证不同 mount 的同名 `name` 项目互不碰撞；条目按 mount 排序。
  使用 `--mount` 子集时，`repositories[]` **只包含所选 mount**，并在同一区块
  增加可选 `selection`（见 #127 节）。
- 不记录 manifest 声明 branch 作为版本，不记录远端 URL、宿主绝对路径或
  builder commit；缺失/非 Git/无法验证的 mount 明确输出 `kind=unknown` 或
  `directory`、`status=unknown`、`commit=null` 及安全 reason。
- `is_noop` 同时比较该区块（含 `selection`）与捕获文件/provenance：一个 mount
  仅同字节换 HEAD、选择集合变化或 local override 变化必须发布新 generation
  （内容 facts 可复用），相同内容、选择与 revision 重跑才 no-op；旧 generation
  manifest 保持不可变。
- 旧 manifest 无 `workspace_repositories` 时仍可加载；API 退回到既有
  `repo_counts()` 列表，每项 `revision`/`revision_status` 均为 `unknown`
  并给 legacy reason（同名 mount 在旧存储中会合并计数）。不支持的
  `schema_version` 或畸形条目同样明确降级为 unknown，绝不查询时读 live Git。

## Local manifest 单项目 revision override（#58）

- 支持位置：`.repo/local_manifests/` 目录下按文件名排序的常规 `*.xml` 文件
  （其它文件忽略；目录存在但不是目录或 XML 非法则报错）。
- 支持且仅支持的元素形式：
  `<manifest><extend-project name="project/name" revision="local/revision"/></manifest>`；
  `<manifest/>`/注释/空文件合法但无 override。`extend-project` 只允许 `name`、
  `revision` 两个必填非空属性（revision 上限 1024 字节、无控制字符），目标
  项目必须存在于主 manifest 且名称只对应一个 mount。多个不同项目的
  `extend-project` 合法；重复覆盖同一项目、未知项目、同名项目跨多个 mount
  的歧义覆盖、`remove-project`、`project`、`include`、额外属性、畸形 XML、
  非空文本/CDATA 等一律显式报错 fail closed（在任何 staging generation 创建
  前校验，CURRENT/旧 generation 不变）。
- 每个映射 mount 的 manifest `workspace_repositories.repositories[]` 新增：
  - `revision_override`: `null`，或
    `{"source":"local_manifest","form":"extend_project","declared_revision":"..."}`。
  该字段只说明受支持 local manifest 的有效声明；**不参与** `source_revision`
  的 commit 判定，不会把 branch/自定义 revision 冒充实际 mount HEAD。主
  manifest 的 `<project revision=...>` 仍不记录、不泄漏、不参与身份。
- 实际身份：`source_revision`、`observed_head`、`dirty`、HTTP `revision`/
  `revision_status` 仍只由真实 mount 的 Git 观测和 HEAD blob 逐文件证明决定；
  声明与 checkout HEAD 不同是合法情况，结果保持实际 commit（clean 时）或
  unknown/dirty，并在 `revision_override` 中单独呈现声明。
- HTTP `/api/v1/workspace` 的 `repositories[]` 与 generation manifest
  `workspace_repositories.repositories[]` 逐项对应（含 `name`/`mount`/`files`/
  `revision_override`/`source_revision`）；旧 manifest 缺 `revision_override`
  字段时 HTTP 归一为 `null`，不读 live Git。`is_noop` 比较整个
  `workspace_repositories` 区块：仅修改 local override 声明也会发布新
  generation（复用内容 facts），旧 generation manifest 与已加载/回滚快照保持
  原值，相同声明重跑仍 no-op。

## 标准 repo manifest stub 与 include 根解析（#126）

`crates/xref-index/src/repo.rs` 支持以下确定性的 manifest 布局（仅合成 fixture
测试；不读取真实源码/坐标）：

- **布局入口一次判定并随递归传递**：当 `.repo/manifests` 是 `.repo` 内真实
  目录（canonical 位于 `.repo` 内）时进入**标准 repo manifest 根模式**；否则进入
  **旧相对 include 模式**（无 `.repo/manifests`）。`.repo/manifests` 非目录、
  损坏或 symlink 引出 `.repo`、根 manifest canonical 越出 `.repo` 时显式失败，
  不猜测布局。
- **标准模式（`.repo/manifests` 存在）**：所有权重 include（顶层 stub 与递归
  嵌套）**只从 manifest root 解析**，不回退到 including file 父目录。
  `.repo/manifest.xml` 的 `<include name="default.xml"/>` 解析到
  `.repo/manifests/default.xml`；`.repo/manifests/layouts/main.xml` 中
  `<include name="projects.xml"/>` 只解析 `.repo/manifests/projects.xml`：
  - 仅根文件存在 → 正常加载；
  - 根文件与 `layouts/projects.xml` 同时存在 → 仍只使用根文件（子目录同名
    文件不得 shadow 根文件）；
  - 只有 `layouts/projects.xml` 存在 → 报 `manifest include not found`，绝不
    静默加载子目录文件；
  - `.repo/legacy/...` 等旧相对位置文件在标准模式下不会被回退查找。
  根 manifest 为 `.repo/manifests` 内文件的 symlink 且 canonical 仍在 `.repo`
  内时同样支持。
- **旧相对 include 模式（无 `.repo/manifests`）**：`.repo/manifest.xml` 及
  include 以 including file 的父目录为基准（如 `.repo/sub/common.xml` 的
  `again.xml` 解析为 `.repo/sub/again.xml`）；旧 fixture 行为保持不变。
- **安全边界**：include name 必须是安全相对路径（拒绝空路径、绝对路径、`..`、
  反斜杠、冒号、NUL）；根 manifest、`.repo/manifests` 目录与每个 include 目标
  canonical 后必须位于 `.repo` 真实根内，symlink 引出 `.repo` 一律报错；保留
  `MAX_DEPTH=16`、`visited`（canonical 路径 key）循环检测与缺失 include 报错，
  不静默加载错误文件。
- **身份不变**：项目仍按 mount 映射与排序；同名 project 按 mount 区分不合并；
  `source_revision` 仍只以各 mount 实际 HEAD/dirty/unknown 与捕获文件 blob
  对拍为准，不用 manifest 声明 revision 冒充 commit；旧 generation 不可变。
- **仍未支持**：主 manifest `<remove-project>`/`<extend-project>`、groups/
  remote/default revision 选择、include URL/子集选择、local manifest 其他元素
  形式、AOSP 全量多仓/嵌套 worktree、repo filter、历史导航（后续子票）。

## 固定快照 manifest 项目子集捕获（#127）

CLI 显式选择在一次固定工作区快照中只捕获所选 manifest project mount 的源
文件（仅合成 fixture；不访问真实 AOSP 源码或私有坐标）：

```sh
xref index <WORKSPACE> -o <INDEX> --mount a --mount a/tools --json
```

- **Selector 口径（重复参数，不提供清单文件）**：`--mount <MOUNT>` 可重复；
  `<MOUNT>` 是**规范化 workspace-relative mount 路径**，不是 project name。
  规范化规则与 manifest `<project path>` 一致：`\` 视为 `/`、空段与 `.` 去除、
  首尾 `/` 归一（如 `./a//` → `a`）；绝对路径（前导 `/`）、`:`、`..` 逃逸、
  NUL 与空路径明确拒绝。空选择（`--mount` 值空、空列表越界无法从 CLI 构造但
  API 拒绝 `Some(vec![])`）、规范化后重复/歧义（如 `a` 与 `./a`）、未知 mount、
  只匹配 project name（例如共享名 `shared/project`）一律 fail closed：在任何
  staging generation 创建前报错，CURRENT/旧 generation 不变，绝不静默退回
  全量或按 project name 选中全部同名 mount。无 manifest/单仓 checkout 使用
  `--mount` 同样明确拒绝，不伪装多仓。省略 `--mount` 完全保持既有全量行为。
- **所有权先于过滤（最长段边界）与进入前 discovery 剪枝**：先基于**完整**
  manifest mount map 在 `WalkBuilder` 的 `filter_entry` 进入目录前剪枝——只保留
  所选 mount、其必要祖先路径（例：选 `a/tools` 必经未选的祖先 `a`，但 `a`
  的普通旁支目录不进入）以及归属所选 mount 的普通子目录；不进入未选 nested
  mount（除非其下还有明确选择的子 mount 作为必要祖先）。文件级仍按完整
  manifest 计算最长段边界 owner（`path == mount` 或 `mount/` 前缀）再过滤，
  仅保留 owner 属于所选集合的文件；未选 mount、无主文件与未选子树在 parent
  一致性、诊断分母、捕获/跳过统计与索引内容之前被排除，不计入
  `discovered_files`/`skipped_files`/错误。因此未选且无所选后代的仓即使目录
  `chmod 000` 也不阻止所选子集索引/同选集 no-op（也不枚举其文件）；所选范围
  或必经祖先真实不可读仍按现有 walk 错误 fail closed（不吞 Permission denied），
  无 selector 全量语义保持不变。选中 `a` 不会吞掉嵌套项目 `a/tools` 或同前缀
  sibling `a2`；child-only 选 `a/tools` 只含该嵌套 mount；同时选 `a` 与
  `a/tools` 时两文件分别归属各自最长 owner，不重复计数。同名 project 按 mount
  区分，不按名称聚合。
- **捕获与身份**：只观测/捕获所选 mount；`workspace_repositories.repositories[]`
  只列所选 mount（按 mount 排序），每个条目沿用真实 Git HEAD/dirty/unknown 与
  HEAD tree blob 逐文件对拍口径；未选 mount 不进入可读文件、树、搜索、符号/refs
  与 `/api/v1/workspace` 仓列表。所选非 Git 目录/缺失 mount 明确 unknown，
  所选 dirty Git mount 明确 dirty（`commit=null`，`observed_head` 为观测值）。
- **选择元数据与有效计数**：开启子集时 `workspace_repositories` 增加：
  ```json
  {
    "schema_version": 1,
    "kind": "openxref-manifest-mount-subset",
    "mode": "explicit_mounts",
    "selected_mounts": ["a", "a/tools"],
    "captured_files": 2
  }
  ```
  `selected_mounts` 为规范化排序集合，`captured_files` 与诊断
  `captured_files`/`discovered_files`（所选 ownership 范围内）及
  `repositories[].files` 合计一致；`xref index --json` 顶层与
  `/api/v1/workspace` 顶层均返回同一 `selection` 对象（无选择器/旧 manifest
  为 `null`，旧 `workspace_repositories` 形态保持不变）。旧 manifest 无该
  字段时 API 仍返回 `selection=null` 且 `repositories` 兼容。
- **快照变化/isolated 复用**：`workspace_repositories` 区块包含 `selection`，
  因此选择集合变化（增删/替换/move，如 `a+b` → `a` → `a+c` → `c`）必然发布
  不同 generation，不会 no-op 保留旧成员；同选集、同所选源内容与身份重跑才
  no-op；未选 mount 的内容变化不进入所选快照且不阻止 no-op。旧固定 generation
  的清单/文件/仓库身份保持不可变，可由 `xref serve --snapshot <old>` 或
  `Searcher::open_generation` 读取；错/未知 pin 仍 typed 409 `snapshot_mismatch`，
  不回落 CURRENT。
- **不支持**：完整 Repo manifest 方言、worktree 复杂布局、通用 repo query
  filter、按 group/name 选择、清单文件 selector、实际 Android 全树或部署。
- **测试与复现**：
  - `crates/xref-index/tests/workspace_mount_subset.rs` **5 passed**：无 selector
    全量正控；`a`/child-only/`a+a/tools`/sibling/a2 最长归属与诊断计数；
    dirty/unknown 所选身份；选择集合变化发布/旧代不可变/同选集 no-op/未选变化
    no-op；空/重复/未知/project-name/非法路径/单仓伪多仓 fail closed 与 CURRENT
    不变。
  - `crates/xref-cli/tests/manifest_subset.rs` **7 passed**（Unix 含真实
    `chmod 000` 权限对照；运行在 root/不可制造权限拒绝时明确 skip 而非假称
    通过）：真实 CLI `xref index`
    + 真实 TCP `xref serve` + `/workspace`/`/tree`/`/file`/`/file/symbols`/
    `/search`：标准 stub include、按 mount 选两仓（含两个同名 project mount 的
    `/workspace` 独立 name/mount/commit/文件/搜索）、同名 project/同相对文件不同
    commit、未选不可读/搜不到；parent-only/child-only 与 `./mount-a//` 规范化；
    Unix 权限对照：未选 sibling/parent 目录 `chmod 000` 时选 a2 新索引/同选集
    no-op/parent+child 成功且不进入未选子树，无 selector 全量仍失败，child-only
    的必经祖先不可读仍 fail closed；
    selection 变化/无操作/旧 pinned server 冻结/错 pin 409；dirty/unknown 身份；
    非法/歧义/空选择失败且不发布、无 selector 全量回归。
  - 复现：`cargo test -p xref-index --test workspace_mount_subset`、
    `cargo test -p xref-cli --test manifest_subset`。

## 已加载 workspace provenance 元数据的 fail-closed 归一化（#192）

`GET /api/v1/workspace` 仍只读取已加载的 immutable generation manifest，不
查询 live Git、不修改旧 manifest；但不再把任意 version1 header 原样透传为
可信身份：

- **`source_revision`**（顶层与每 repository 共用；生产构造结果为 7 字段
  `unknown`、完整 16 字段 capture 或未验证 mount 的 minimal 2 字段 capture）：
  - 原样接受 exact 7 字段 constructed unknown（无 capture，kind/status unknown，
    commit/observed_head/dirty=null，非空 reason）、exact 8 字段 + full 16
    字段 capture（`git` clean/dirty/unknown 或 `directory` unknown）及 exact
    8 字段 + minimal 2 字段 capture（`kind/status=unknown`）。
  - 完整校验：schema_version=1、字段精确集合（不保留 extra/forward 字段）、
    kind/status 组合、40/64 位 hex Git object id、64 位小写 hex Blake3
    fingerprint、clean commit==observed_head/head_before/head_after 且
    dirty=false、dirty commit=null/observed_head 稳定/dirty=true、unknown
    commit/dirty=null 且 observed_head 与 head_before 基本一致、directory 全
    null；capture 的 captured_files 必须等于该仓库的**固定快照实际 mount 文件
    数**（顶层等于实际索引文件数 `Searcher::file_count()`）。实际 mount 数在
    snapshot 加载时由不可变文件 metadata + manifest mount 映射按最长规范化
    mount 前缀一次性预计算（`SnapshotData.workspace_mount_file_counts` /
    `Searcher::workspace_mount_file_counts()`），不在每个 GET 扫描大树，也不
    信任复制 manifest 自报的 `files`/`captured_files` summary；
    modified/untracked sample 为 `min(count,50)` 且
    `truncated == count > 50`，worktree_dirty_sample 取 before 前 20 条而
    `count=max(before.len, after.len)`，因此允许捕获期增长产生空/短 sample +
    `truncated=true`（校验 `len<=20 && count>=len && truncated==(count>len)`；
    `worktree_changed_during_capture=false` 时 before==after，要求
    `len==min(count,20)` 的精确长度），head_changed 与 head_before/head_after
    一致。clean/dirty 的 matched+modified+untracked 计数和 captured_files 对拍；
    git/dirty 必须确有 dirty/内容差异。
  - 任何 version1 partial、extra 字段、坏 OID/fingerprint/count、不一致
    coupling、不支持 kind/status/version 一律按既有 `unknown_source_revision`
    契约降级为 exact 7 字段 unknown；按 repository 独立降级，保留该 entry 的
    name/mount/files/revision_override，并同步派生 `revision="unknown"`、
    `revision_status="unknown"`、observed_head/dirty=null、reason 与
    source_revision 一致；其它正常 repository 不受影响。
- **workspace_repositories block / entries**：block header 需同时满足
  `schema_version=1`、`kind="openxref-workspace-repositories"`、
  `mode="repo_manifest_mounts"` 且 `repositories` 为数组；显式未知/错误
  mode 或缺失 mode 作为不支持的 block fail-closed 到整块 legacy fallback
  （builder 自 #33 起均写该 mode，无合法缺字段旧形态）。entry 缺字段/空或含
  控制字符的 name、非规范化/非法 mount、重复 mount、`files` 非 u64、空
  repositories 列表、**entry.files 与固定快照实际按 mount 归属文件数不一致**
  （含 per-repo `files`、capture `captured_files`/`matched_head_blobs` 与
  selection 计数协同篡改），以及不合法 `revision_override`（非闭集 3 字段、
  非 local_manifest/extend_project、声明为空/空白、UTF-8 字节超过 1024 或含
  控制字符）均使用既有整块 `legacy_workspace_repositories` fallback
  （mount=null、repo_counts 计数、unknown/安全 reason）。同名异 mount 与合法
  override 保持不变（同名异 mount 按各自实际 mount 路径计数不互相混淆）；
  override 只作声明元数据，绝不成为实际 revision。非选区全量 workspace 允许
  存在 unowned 根文件，不要求 `sum(repo.files)==全局文件数`。
- **`selection`**：必须是 exact 5 字段、version=1、kind
  `openxref-manifest-mount-subset`、mode `explicit_mounts`、非空且严格升序
  （去重、排序）的规范化 mount 列表，且与已归一化 repositories 的 mount 顺序
  完全一致、`captured_files` 同时等于 repositories `files` 之和与固定快照
  实际总文件数 `Searcher::file_count()`；否则返回 `null`。无 selection /
  legacy / repositories 整块 fallback 时均为 `null`（正常无选择器路径）。
  不因复制 manifest 自报 summary 而相信其身份。
- **范围/兼容**：不改 loader 原生兼容性判断（不兼容 index format 仍拒绝
  加载，不因 metadata 容错而放宽）；不新增 route/MCP/Web/index format 字段；
  正常 builder clean/dirty/unknown/full/non-Git/minimal、A/B 固定代与 pin/
  rollback、同名异 mount、override、subset selection、捕获期 worktree 状态
  变化保持原值和真实 Git 身份。

测试：`crates/xref-server/tests/workspace_provenance_normalization.rs`（真实
Git/.repo/SQLite index copy + manifest-only 变异 + 真实 TCP GET/HEAD、pin/
rollback typed 409；含同名异 mount 独立计数、合法 unowned root file 正控、
协同 count 篡改、mode bogus/missing、override/selection/partial/extra 反例）；
`tools/test_api_v1_schema.py` `WorkspaceContractHttpSchemaTest` 新增 #192 真实
HTTP 反例与 oracle 同步（旧 intermediate fixture 改为断言 fail-closed 降级）。

## 固定多仓快照单授权 mount 文件历史（#261 后置消费，库级只读）

#261 在 `crates/xref-index/src/history.rs` 复用上述 #33/#190/#192 版本化
`workspace_repositories` provenance 与 #70 单文件历史 core，提供**仅库级**
`recent_mount_file_history_for_snapshot`：调用者传入已打开固定 `Searcher`
（不可变 snapshot identity + store 捕获文件证明）、显式 `snapshot_id` pin、
完整 workspace-relative literal path 和显式授权的 `AuthorizedMountRoot`
（captured mount identity，不是项目 name）。只有选中 mount 具有捕获期干净
Git provenance（完整 40/64 hex commit/observed_head/head 前后一致、dirty=false、
完整 capture 耦合、无 partial/unknown/dirty/legacy/declared-only）且路径按 `/`
段边界唯一归属该 mount、文件确实被固定快照捕获、授权 root canonicalize 等于
快照记录 `root + mount` 时才进入共享 Git core；声明 revision / CURRENT /
live HEAD / cwd / 自由 root / 未授权目录均不采用。响应回传固定 snapshot 完整
身份、mount/项目、实际 recorded commit、原 workspace path + literal
mount-relative path 与未修改的 #70 `FileHistory`。

这是纯库接口，不改索引格式、不新增 HTTP/CLI/Web/MCP 路由，也不将多仓
HTTP/Web 历史声称为已上线；嵌套/重叠 mount、跨项目 move/copy、全树历史、
rename follow、迁移后任意 alternate root（metadata 无法证明）均明确 fail
closed，见 `docs/git-history.md` #261 节与
`crates/xref-index/tests/git_mount_history*.rs`。

后置 #262/#266 增加**显式 opt-in** 的独立 `GET /api/v1/file/mount-history`
HTTP 薄适配与本地 CLI 入口：嵌入方通过 `router_with_workers_and_
mount_file_history` 程序化注册，或 operator 通过 `xref serve --mount-history-root
<MOUNT>=<ABSOLUTE_LOCAL_ROOT>`（repeatable，首 `=` 分隔，显式非空列表才启用，
要求 loopback bind）在启动时固定授权列表；无 mapping 的默认 router/CLI
serve/retained/Web/MCP 均不注册或启用，默认 capabilities 与 #70 单根 route
保持不变（CLI 启用后也不新增 capabilities 字段，且不回显配置的绝对 root）。
它不接受请求选择 root/repo/project/commit/revision 或 mount/project 名，不读
CURRENT/live HEAD/cwd，不由 `--root`/manifest 声明 revision/name 推导 root；
授权 mapping 在构造/启动时固定并仍按固定快照 `root + mount` canonical 验证，
只读不改 index/repo/授权目录；选定 mount 的捕获 `project_name` 若为绝对路径
形态（POSIX/Windows drive/UNC）在任何 Git 查询前 typed
`409 mount_file_provenance_unavailable` 拒绝且不回显；响应/错误不暴露本地
绝对 root 或 workspace provenance 主机路径，完整契约见 `docs/api-v1.md` §4.8。
覆盖普通 standalone Git mount，并经 #268 在 Linux/WSL 真实官方 git-repo
v2.75 最小 fixture 验证默认 Repo split layout（`.repo/projects` gitdir +
`.repo/project-objects` 对象库 + mount `.git` symlink）下的固定捕获/授权 root/
单授权 mount 文件历史；授权 root 仍只接受固定快照 `root + mount` canonical
路径，Git 对象存储读取限于该 operator 显式授权 checkout 自身解析出的
Git 元数据，不搜索任意外部 Git 目录。不宣称 Windows/macOS 官方 Repo 布局、
AOSP 全树/Soong/部署、Repo `--worktree` 模式或 Repo+shallow/promisor/缺对象
组合；另见 `docs/repo-split-layout.md` 与
`crates/xref-index/tests/git_mount_history_split_gitdir.rs`。

## 真实 Git linked worktree 固定捕获与身份（#271）

`git worktree add` 生成的 linked worktree 在 mount 内是普通 `.git` gitfile
（`gitdir: <primary>/.git/worktrees/<name>`），`rev-parse --git-dir` 指向各自
admin gitdir，`rev-parse --git-common-dir` 与对象库共享 primary `.git`，而
`rev-parse --show-toplevel` 等于 linked root、HEAD/branch/dirty 各自独立。
现有 #33 捕获（`source::observe` + `build_source_revision`）与 #261/#262/#266
现有 history opt-in 对该布局**无需生产代码修改**，验证如下：

- 两个相对 mount（路径含空格与非 ASCII，且 manifest 故意声明交叉 sibling
  branch 名）同时通过 full manifest 或 CLI `--mount` 固定捕获；每 mount 的
  `workspace_repositories.repositories[]` 保留独立 `mount`/同名 `name`/实际
  clean commit/`source_fingerprint`，同相对路径文件不同 blob/OID 不串；声明
  branch、sibling commit、host 绝对路径与 `.git/worktrees` 不进入 manifest/HTTP。
- 共享 common-dir 允许仓库共享 identity 设计，但 **mount identity 与所属
  source snapshot 可区分**：manifest 只记录 `mount` + 各 mount 实际 commit/
  capture fingerprint，不新增 common-dir/branch 字段；HTTP workspace 响应与
  固定 `snapshot_id`/generation 明确区分两 mount 及其 A/B 固定快照。
- A 发布后仅移动 mount A 的 branch（修改并删除 tracked 文件）重建 B，再在 A
  制造 modified/deleted tracked + untracked 的 dirty C；旧 A/B manifest 与已
  打开 `Searcher`/固定 HTTP pin 的内容与 metadata 均不漂移，B 中删除文件在
  A pin 仍可读；dirty mount `commit=null, observed_head=实际 HEAD`，clean
  sibling 保持实际 commit，普通无 Git 邻接目录保持 `directory`/`unknown`。
- 从 linked root 自身直接捕获（standalone）得到顶层 clean 实际 commit，
  dirty 降级 `dirty`/`commit=null`；普通无 Git 邻接目录直接捕获为
  `directory`/`unknown`。
- 公开临时副本中故意缺失/无效 worktree gitdir 的 gitfile 或 garbage gitfile：
  捕获继续但明确 `unknown`（commit/observed/dirty=null），不继承外部 primary
  或 sibling HEAD；置于 primary worktree 内的无 `.git` 普通子目录也按非 Git
  目录 unknown 处理（不使用 Git 向上发现 primary）。捕获与 history 查询前后
  源 worktree/gitfile/primary `.git` 对象/refs 与旧 generation/CURRENT 指纹
  不变，无自动 fetch/reset/checkout。
- 旧固定 A pin 的现有 `recent_mount_file_history_for_snapshot` 与
  `xref serve --mount-history-root` 接受 linked mount root，`recorded_commit`
  与独立原生 Git oracle 一致；同 OID alternate clone/checkout 错 root 返回
  `MountRootMismatch`/`409 mount_file_authorization_unavailable` 且在 Git 前
  拒绝（独立 trace 为空）；standalone linked root 也兼容现有 `recent_file_history`。
  未新增 history 接口或放宽 Git >=2.45/单授权/只读约束。
- 限制/未覆盖：不新增自动 linked-worktree discovery 或 nested worktree 拓扑，
  仅支持现有公开入口（根目录、manifest mount、`--mount`）；不记录 branch/
  common-dir 字段；不扩展 Repo 方言/Soong/全树/远程 federation/Web/MCP/Repo
  `--worktree` 模式；本地实测 Windows 原生 + WSL/Linux（Git 2.53.0；WSL 系统
  Git 2.43.0 仅 capture/HTTP），macOS 原生未本地运行（由常规 CI 覆盖）。完整
  布局/SHA/命令/结果见 `docs/linked-worktree-capture.md`、
  `crates/xref-index/tests/linked_worktree_capture.rs` 与
  `crates/xref-cli/tests/linked_worktree_capture.rs`。

## 捕获与 no-op 判定

捕获流程在读取/哈希文件前后各观测一次 Git 状态（`GIT_OPTIONAL_LOCKS=0`）：

1. `git rev-parse --show-toplevel` 校验根目录是单个 worktree 根。
2. `git rev-parse --verify -q HEAD` 观测 HEAD（可为空/无提交）。
3. `git status --porcelain=v1 -z --untracked-files=all` 获取 tracked/untracked
   状态；若索引输出目录位于 source root 内（如 `.xref`），只忽略该输出
   目录自身的 status 条目（它也不进入 index，hidden 文件被 discovery 跳过）。
4. 捕获前额外执行 `git ls-tree -r -z HEAD` 得到 `path -> git blob SHA-1`。
5. 每个实际捕获的索引文件同时计算 BLAKE3（内容存储）和 Git blob SHA-1
   （`sha1("blob <len>\0" + captured_bytes)`），与 HEAD tree 对比。

判定：

| 条件 | status | commit | 说明 |
|---|---|---|---|
| 非 Git 目录 | `unknown` | `null` | `kind=directory`，`observed_head=null`，`dirty=null` |
| Git 命令失败/非单仓根/非 `.git` 根 | `unknown` | `null` | `kind=git`，reason 给出错误/布局 |
| HEAD 缺失、tree 无法验证 | `unknown` | `null` | reason 说明 |
| 捕获前后 HEAD 不同，或 `git status` 条目不同 | `unknown` | `null` | `head_changed_during_capture` / `worktree_changed_during_capture` 为 true |
| 捕获前后 HEAD/status 稳定，但 worktree 有 dirty 条目 | `dirty` | `null` | `observed_head` 保留观测值但不作为 commit |
| 捕获前后稳定且干净，但索引内文件 blob 与 HEAD 不一致或不在 HEAD tree | `dirty` | `null` | `modified_in_index` / `untracked_in_index` 列出路径 |
| 单仓根、HEAD 稳定、前后 status 均干净、所有索引捕获文件与 HEAD blob 逐字节一致且无未跟踪文件进入索引 | `clean` | 完整 HEAD commit id | 精确 commit 的唯一情形 |

`observed_head` 只是观测值，始终与 `commit` 分开；`dirty`/`unknown` 时
`commit` 必为 `null`。`source_fingerprint` 是排序后的
`path\0blake3_hash\n` 的 BLAKE3 摘要，用于标识该 generation 实际捕获的索引
文件集合（不包含 skipped binary/non-UTF-8/超限文件）。

非 Git/旧 manifest 的 workspace 输出仍保持稳定字段集合：
`kind/status/commit/observed_head/dirty/reason`；旧 generation manifest
缺少 `source_revision` 时返回 `kind=unknown, status=unknown` 并说明 legacy，
不重写旧 generation，也不影响加载/查询。

`.repo` 两个真实 Git mount 的 workspace 列表项在兼容字段 `name/files/revision`
之外新增（只增兼容字段）：

- `mount`：workspace 相对 mount 路径，用于区分同名 `name` 项目；
- `revision`：仅 clean 且验证通过时为完整 commit，否则明确 `"unknown"`；
- `revision_status`：`clean`/`dirty`/`unknown`；
- `observed_head`、`dirty`、`reason`；
- `source_revision`：该 mount 的完整捕获期 provenance 区块。

旧 manifest 无 `workspace_repositories` 时退回既有 `repo_counts()`（每项
`revision=unknown`，`revision_status=unknown`，附 legacy reason，`mount=null`）；
不支持的区块版本或畸形条目也降级为 unknown；查询时绝不读取 live Git。

`is_noop` 同时比较内容输入、语义版本和 `source_revision`：

- 内容字节相同但有效 provenance 改变（例如 `git commit --allow-empty` 后
  HEAD A→B、dirty/unknown 状态改变，或 legacy 缺字段→新捕获块）时，原地
  `xref index` **必须发布新 generation**，保留旧 generation 不可变；内容与
  facts 仍复用父代的缓存/内容包（新 generation 的 `facts.hits` 可复用）。
- 完全相同的内容与 provenance 的第三次构建仍走 no-op（不新建 generation、
  `CURRENT` 不变）。
- legacy generation 原地索引会补发带 `source_revision` 的新 generation；
  旧 manifest 不被改写。

## 限制

- 只验证**进入索引的捕获文件**与 HEAD blob 一致；二进制、非 UTF-8、超过
  `max_file_size` 等被索引过滤的文件不在捕获内容中（其 worktree 状态仍会被
  `git status` 观测）。
- 依赖本机 `git` 命令；Git 不可用时降级 `unknown`，索引仍可构建。
- 不自动发现或递归支持嵌套 worktree 拓扑：`.git` 子目录/嵌套多仓仅通过既有
  公开入口（根目录直接索引、`.repo` manifest mount 映射或显式 `--mount`）处理；
  linked worktree 的 `.git` gitfile/common-dir 已支持，但不记录 branch/
  common-dir 字段，也不扩展 AOSP repo manifest 归属。
- clean/exact 证明要求 worktree 原始字节与 Git blob 一致；若 worktree 走了
  clean/smudge 或换行过滤导致字节不同于 blob，会保守降级为 `dirty` 并在
  `modified_in_index` 中列出，而不是声称精确 commit。
- 捕获期变化通过前后两次观测和逐文件 blob 对比检测；极端并发（在捕获前后
  观测之间来回切换且最终观测相同、同时捕获字节仍恰好匹配 HEAD blob）无法
  区分，但结果内容仍与所标 commit 的 blob 一致。

## 测试与复现

- `crates/xref-index/src/source.rs` 单元测试：Git blob SHA-1 已知向量、
  porcelain/ls-tree 解析、clean/dirty/untracked/capture-change/no-git 分类。
- `crates/xref-index/tests/source_provenance.rs` 真实本地 Git fixture：
  - clean Git：精确 commit、捕获摘要；
  - 索引后切换 HEAD：旧已加载快照与旧 generation manifest 不变；旧 generation
    可重新加载读取；
  - dirty 含 tracked 修改 + 进入索引的未跟踪文件：`commit=null`，列出来源；
  - 非 Git 目录：`unknown`，不冒充 commit；
  - `.xref` 索引输出在仓库内不会污染 provenance；
  - 旧 manifest 删除 `source_revision` 后仍可加载和查询；
  - 同字节不同 HEAD `A→空提交 B→B 重复 build`：A 建库、空提交后原地重建发布
    B generation（复用 facts）、旧 A generation 保持不可变、第三次 B build
    no-op；legacy 缺字段原地 build 发布补全 provenance 的新 generation 且
    再构建 no-op。
- `crates/xref-server/tests/api_v1.rs`：pinned workspace 返回干净/脏 provenance、
  pin 校验、HEAD 切换后旧 snapshot 不变、legacy/unsupported manifest 降级为
  unknown 且 `commit=null`；额外覆盖同字节换 HEAD 后新 generation pinned
  workspace 为 B、旧进程/回滚旧 generation 为 A，以及 legacy 原地补全发布。
- `crates/xref-index/tests/workspace_mount_subset.rs` 5 项与
  `crates/xref-cli/tests/manifest_subset.rs` 7 项（真实 CLI/TCP，含 Unix 权限）：覆盖上述
  `--mount` 规范化/最长段边界归属/嵌套与同前缀 sibling/同名 project/集合变化与
  no-op/旧代不可变/未选零泄漏/符号与搜索隔离/dirty+unknown/fail-closed 负控。
- 手工复现命令（在任意本地 Git 仓库或非 Git 目录）：

```bash
xref index /path/to/repo -o /tmp/xref-index
xref serve -i /tmp/xref-index -r /path/to/repo -p 7891
curl -s 'http://127.0.0.1:7891/api/v1/workspace?snapshot_id=<generation>'
```

## 未验证

- 未做 AOSP 全量多仓/嵌套 worktree、repo manifest 完整方言（groups/remote/
  default revision/remove-project 等）、repo filter、历史/分支导航（明确不在
  本切片）；#126 已支持标准 stub 与 include 根解析，#127 已支持按 mount
  子集捕获（仅合成 fixture，不涉及真实 Android 树/部署）。
- 未改 v1 `search`/`file`/`xref/spans` 契约（#42 范围）。
- 未验证 filters/clean-smudge 定制配置下的精确 commit（按上节保守降级）。
