# 固定多仓快照同授权 mount 单文件文本 diff 库接口（#290）

本接口是 `xref-index::history` 的 library-only 切片，复用 #80 bounded same-path
text diff evaluator/parser、安全只读 Git 配置和 #281/#261 多仓 mount provenance，
不新增 HTTP/CLI/Web/MCP 路由、不做跨 mount 或全仓 diff、不导入/激活/修改索引。
独立 HTTP opt-in 薄适配见 `docs/mount-file-diff-http.md`（#292）；
MCP stdio 薄适配 `openxref_mount_file_diff` 见该文档 MCP sibling（#298）与
`docs/api-v1.md`。

```rust
use xref_index::history::{
    pinned_mount_file_diff_for_snapshots, AuthorizedMountRoot, FileDiffOptions,
};

let result = pinned_mount_file_diff_for_snapshots(
    &old_snapshot,        // 已加载不可变 Searcher（旧 snapshot）
    old_snapshot_id,      // 精确旧 pin（byte-literal）
    &new_snapshot,        // 已加载不可变 Searcher（新 snapshot）
    new_snapshot_id,      // 精确新 pin（byte-literal）
    "mount-one/src/a.c",  // literal normalized workspace-relative path
    &authorized_mount_roots, // 服务侧显式 mount -> canonical local Git root 列表
    FileDiffOptions::default(),
)?;
```

## 身份与 provenance 校验（全部发生在任何 Git 子进程之前）

1. 两端 `Searcher` 的已加载 `snapshot_id` 必须分别等于显式 `old_snapshot_id` /
   `new_snapshot_id`（`SnapshotMismatch { side: "old" | "new", .. }`）。
2. 两端的固定 `workspace_repositories` provenance 必须完整、严格合法、无重叠/
   nested mount；`workspace_path` 必须按 segment-boundary 最长精确归属到唯一
   捕获 mount（不支持布局/旧 legacy/unknown/dirty/malformed provenance 均
   typed fail-closed）。两端必须解析到同一个 mount、同一个 captured project
   name（同名项目仅按 workspace path 归属，绝不按项目名/OID 猜测）、同一个
   captured mount-relative path，以及同一个 canonical caller-authorized Git
   checkout root。
3. 两端 `workspace_path` 必须确实在各自不可变 snapshot store 中捕获；读取
   captured bytes 并核验其长度与 BLAKE3 hash 与记录 metadata 一致。任一端
   未捕获、missing content、authorization 缺失/重复/相对路径、root mismatch
   （包括同 OID alternate checkout）均拒绝；上述 identity/provenance/
   authorization/hash preflight 拒绝 **零 Git 命令**。
4. 通过后委托 `pinned_file_diff` 在两端 recorded clean commit OID 与 literal
   mount-relative path 上执行 #80 有界 diff；保留其固定 flags、只读配置检查、
   只读 Git allowlist、unsupported add/delete/rename/move typed
   `DiffError::UnsupportedChange`、missing object/shallow/partial/budget 语义，
   不重新实现第二套 Git diff 引擎。diff 成功后，两端 captured bytes 再与
   对应 pinned Git blob 逐字节比对；不一致返回 `CapturedBlobMismatch`。

## 结果

```rust
pub struct MountFileDiff {
    pub old_snapshot: WorkspaceHistorySnapshotIdentity,
    pub new_snapshot: WorkspaceHistorySnapshotIdentity,
    pub mount: String,
    pub project_name: String,
    pub old_recorded_commit: String,
    pub new_recorded_commit: String,
    pub workspace_path: String,
    pub repo_relative_path: String,
    pub diff: FileDiff, // untouched #80 FileDiff
}
```

- 保留固定 old/new commit、old/new blob、`same_blob`、`path`、hunks/行号、
  `output_bytes`、`complete/truncated/shallow/incomplete_reasons` 等 #80 字段；
  same-path 未修改是合法零 diff（`same_blob=true`, `hunks=[]`），预算截断保持
  `complete=false`/`truncated=true` 与 typed reasons，绝不冒充完整差异。
- 从不读取 live HEAD/CURRENT/worktree，不 fetch/checkout，不修改 source/index/
  objects/CURRENT；位于 mount 中的 C 提交或 dirty working tree 不影响已加载
  A/B snapshot 的 diff。
- 错误 `MountFileDiffError`：`History(HistoryError)`、`Diff(DiffError)`、
  `SnapshotMismatch`、`WorkspaceRepositoriesUnavailable`、
  `InvalidWorkspaceRepositories`、`InvalidMountAuthorization`、`MountNotFound`、
  `AmbiguousMount`、`UncapturedFile`、`MountProvenanceUnavailable`、
  `MountNotAuthorized`、`MountRootMismatch`、`SnapshotStore`、`MountMismatch`、
  `ProjectMismatch`、`RepositoryRootMismatch`、`CapturedBlobMismatch`。

## 测试

`crates/xref-index/tests/git_mount_diff.rs` 使用真实临时 Git A/B/C（两个同名
`shared/project` mount、相同相对路径、Unicode 空格 `+` `%2B` 路径、CRLF、无末尾
LF、unchanged、deleted/added/rename、binary、dirty live C）验证：

- 同 mount 修改/unchanged/CRLF/no-newline 与 `pinned_file_diff` 及 raw `git diff`
  oracle 对拍 hunk/line/bytes、blob OID、every-pin 方向；
- 两同名 mount 结果互不混用；旧 A/B pin 不受 C commit 或 dirty live 文件影响；
- 错/交换 pin、不同 mount/project/root、未授权、同 OID alternate checkout、
  未捕获、dirty/unknown/legacy/malformed、nested/overlap 布局均 typed fail-closed
  且 identity/provenance 拒绝零 Git；
- 预算截断保持 partial、正例 `GIT_TRACE` 只读白名单无禁止命令且 workspace/
  mount `.git`/index 文件树字节不变、captured hash 篡改在 Git 前 fail closed。
