# 单仓/非 Git 目录源码 provenance（#33 切片）

目标：索引时记录可验证的源码 revision/状态，写入该 generation 的不可变
`manifest.json`，通过已有带 `snapshot_id` pin 的 `GET /api/v1/workspace`
只读展示。Git HEAD 只是观测值，不是捕获内容的证明；不能证明精确 commit 时
必须降级为 `dirty` 或 `unknown` 并说明原因。

## 覆盖范围

- 普通单仓：索引根目录本身是 Git worktree 根目录（根下有 `.git` 目录或
  worktree 的 `.git` 文件，且 `git rev-parse --show-toplevel` 规范化后等于
  根目录）。
- 非 Git 目录：根目录没有 `.git`，直接从工作目录捕获。
- 暂不覆盖：AOSP `.repo` 多仓归属、嵌套/mount、repo filter、历史导航、
  多仓库 workspace manifest。`.repo` 目录仍按既有第一切片列出项目名/文件数，
  `repositories[].revision` 保持 `"unknown"`；普通单仓 provenance 在顶层
  `source_revision` 展示。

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
- 不处理 `.git` 子目录/嵌套多仓、mount 或 AOSP repo manifest 归属。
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
- 手工复现命令（在任意本地 Git 仓库或非 Git 目录）：

```bash
xref index /path/to/repo -o /tmp/xref-index
xref serve -i /tmp/xref-index -r /path/to/repo -p 7891
curl -s 'http://127.0.0.1:7891/api/v1/workspace?snapshot_id=<generation>'
```

## 未验证

- 未做 AOSP 多仓/repo manifest revision、嵌套 worktree/mount、repo filter、
  历史/分支导航（明确不在本切片）。
- 未改 v1 `search`/`file`/`xref/spans` 契约（#42 范围）。
- 未验证 filters/clean-smudge 定制配置下的精确 commit（按上节保守降级）。
