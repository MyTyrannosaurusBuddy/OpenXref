# 固定快照同仓单文件只读文本 diff 库接口（#80）

本契约覆盖 `xref-index::history` 的 library 层固定快照单文件文本 diff 接口；
#80 交付为 library-only，最小 HTTP adapter `GET /api/v1/file/diff`（#81，运维
启动时固定一对快照）见 `docs/api-v1.md` §4.4；它只是薄桥接，不重写本库 Git
diff。#170 仅新增只读 MCP 薄适配 `openxref_file_diff`（显式双 pin、本地硬边界
零请求、原样透传 #81 全 20 字段/typed 错误，见 `docs/api-v1.md` §12），不新增
diff 语义、pair 发现/选代或额外 Git 路径。本库不做 Web、历史分页、全仓差异、
rename/move/copy 检测、UI 或发布。

## API

```rust
use xref_index::history::{
    pinned_file_diff_for_snapshots, pinned_file_diff, FileDiffOptions,
};

// 推荐：只使用两个已加载的 clean 单仓快照 manifest 的固定提交与同仓身份证明。
let diff = pinned_file_diff_for_snapshots(
    repo_root,       // 授权本地 Git 仓单个 worktree 的 top-level
    &old_manifest,   // clean/kind=git/commit 完整，root 与 repo_root 同一仓
    &new_manifest,   // clean/kind=git/commit 完整，root 与 repo_root 同一仓
    "src/中文 空格 file.c", // 规范化 literal repo-relative 路径
    FileDiffOptions::default(),
)?;

// 低层入口：仅当调用方已持有可信的完整 old/new commit id 时使用。
let diff = pinned_file_diff(
    repo_root,
    old_full_commit, // 完整 40/64 hex commit id，不接受 HEAD/HEAD~1/短 id/任意 rev 表达式
    new_full_commit,
    "src/a.c",
    FileDiffOptions::default(),
)?;
```

- `repo_root` 必须是单个 Git worktree 的 top-level；路径沿用共享 `validate_path`
  的规范化 repo-relative 规则（非空、`/` 分隔、无绝对路径/`..`/`.`/空段/
  反斜杠/控制字符、长度 <=4096）。命令同时设置 `GIT_LITERAL_PATHSPECS=1`
  和 `--literal-pathspecs`，路径位于 `--` 之后，括号/方括号等不会解释为
  pathspec glob。
- **同仓身份证明**（snapshot 入口）：两个 manifest 都走
  `recorded_commit_from_snapshot`，只接受
  `source_revision.kind == "git"`、`source_revision.status == "clean"` 且带
  完整 `commit` 的记录；dirty/unknown/legacy/非 Git/缺 commit 都返回 typed
  `DiffError::History(HistoryError::SnapshotRevisionUnavailable)`（commit 语法
  不完整则为 `History(InvalidCommitId)`）。两个 manifest 的 `root` 必须都是
  可访问目录且 canonicalize 后等于授权 `repo_root`；任一端缺失/空/不存在/
  指向其它仓，或 manifest 带非 null 的 `workspace_repositories`（多仓
  workspace manifest）都返回 typed `DiffError::RepositoryIdentityMismatch`，
  不执行 diff。两个固定 commit 随后都在同一 `repo_root` 下用
  `cat-file -t` 验证为 commit 对象；缺 commit/非 commit 为
  `History(CommitUnavailable)`，缺 tree/blob 为 `History(MissingObject)`。
  身份/来源校验失败绝不退回 live HEAD、工作树或请求任意 revision。

## 结果结构

```rust
pub struct FileDiffOptions {
    pub max_output_bytes: usize, // 默认 256 KiB，范围 1..=1 MiB
    pub max_lines: usize,        // 默认 2000，范围 1..=10000
    pub timeout_ms: u64,         // 默认 5000，范围 1..=30000
}

pub enum FileDiffLineKind { Context, Deletion, Addition, NoNewline }

pub struct FileDiffLine {
    pub kind: FileDiffLineKind,
    pub old_line: Option<usize>, // Context/Deletion 为旧侧 1-based 行号
    pub new_line: Option<usize>, // Context/Addition 为新侧 1-based 行号
    pub text: String,            // 不含统一 diff 前缀/行尾 LF；NoNewline 为 "No newline at end of file"
}

pub struct FileDiffHunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub header: String,          // 原始 `@@ -old_start,old_lines +new_start,new_lines @@ ...`
    pub lines: Vec<FileDiffLine>, // 按 diff 输出顺序：上下文/删除/新增/无换行标记
}

pub struct FileDiff {
    pub old_commit: String,
    pub new_commit: String,
    pub path: String,
    pub old_blob: String,
    pub new_blob: String,
    pub same_blob: bool,
    pub context_lines: usize,    // 固定为 3
    pub max_output_bytes: usize,
    pub max_lines: usize,
    pub timeout_ms: u64,
    pub hunks: Vec<FileDiffHunk>,
    pub output_bytes: usize,     // 从 git diff stdout 读取并保留的字节数（受 max_output_bytes 约束）
    pub line_count: usize,       // 返回的 hunks 内 diff 行总数（含 NoNewline 标记）
    pub complete: bool,          // incomplete_reasons.is_empty()
    pub truncated: bool,         // 输出字节/行数/超时任一截断
    pub shallow: bool,
    pub diff_note: &'static str, // DIFF_SEMANTICS_NOTE
    pub incomplete_reasons: Vec<DiffIncompleteReason>,
}
```

`DiffIncompleteReason`（`as_str()`）：

- `OutputByteLimitReached` = `output_byte_limit_reached`：`git diff` stdout 超过
  `max_output_bytes`，子进程被终止/读取截断；只返回截断前已完整解析的 hunk，
  末尾不完整行/不完整 hunk 一律丢弃，绝不把不完整尾部当完整。
- `LineLimitReached` = `line_limit_reached`：返回的完整 hunk 总行数将超过
  `max_lines`；按 hunk 粒度截断，只保留能放下的完整 hunk（若首个 hunk 已超过
  上限则 `hunks=[]`），不会返回半截 hunk。`max_lines` 是含边界的：总行数恰好
  等于上限时仍 `complete=true`。
- `TimeoutReached` = `timeout_reached`：`git diff` 子进程超过 `timeout_ms`，
  被终止；保留超时前已完整输出的 hunk。
- **hunk 完整性判据**：一个 hunk 只有在全部预期内容行（old/new 计数与 hunk
  头一致）**以及**该 hunk 末尾需要的 `\ No newline at end of file`（EOF 标记）
  行都已完整出现、且输出以完整 LF 终止时才算完整；解析器根据两端 blob 的真实
  行数与是否缺末尾 LF 计算每条内容行之后是否必须有 EOF 标记（同一无 LF EOF
  上下文行只要求/接受一个标记，覆盖两侧）。因此字节上限落在“最后内容行之后”
  （新侧 EOF 标记尚未出现）、标记行中间或缺少标记行末尾 LF 时，即使内容行数
  已经相等，该末 hunk 也一律丢弃（`hunks=[]` 或只保留此前可证完整的 hunk），
  绝不返回缺 EOF 标记的半个 hunk；只有上限覆盖到完整标记终止行时该 hunk 才
  保留。完整输出若缺应有标记或出现多余标记则为 `MalformedOutput`。
- `ShallowRepository` = `shallow_repository`：仓库
  `rev-parse --is-shallow-repository` 为 true；即使 diff 可算出也显式
  `complete=false`、`truncated=false`、`shallow=true`。

`truncated = OutputByteLimitReached || LineLimitReached || TimeoutReached`；
`complete = incomplete_reasons.is_empty()`。同 blob 且 shallow 时返回
`same_blob=true`、`hunks=[]`、`output_bytes=0`、`truncated=false`、
`complete=false`、`incomplete_reasons=["shallow_repository"]`。任何 cap/超时/
shallow 状态都不会返回 `complete=true`。

## 语义边界与不支持约定

只比较同一路径且两端都是普通 blob（tree mode `100644`/`100755` 且相同 mode）
的合法 UTF-8 且不含 NUL 字节的文本；通过 `cat-file blob` 直接读取固定 commit
的 blob 内容判定，不读工作树：

- **同路径文本修改**：支持。固定 `-U3` 三行上下文、固定 myers 算法；hunk
  旧/新起止行范围、上下文/删除/新增行文本与有序行号一一返回。空文件 ↔ 非空
  文件（`@@ -0,0 +1,N @@` / `@@ -1,N +0,0 @@`）与文件末尾无换行
  （`\ No newline at end of file`）也支持并保留标记行。
- **同 blob / 同提交**：`same_blob=true`、`hunks=[]`、`output_bytes=0`、
  `line_count=0`，显式“无文本差异”，不调用 `git diff`。两端同内容但 mode
  不同不属此类（见下）。
- **添加/删除/重命名**：不支持，返回 typed
  `DiffError::UnsupportedChange { path, reason }`；不返回任一端内容或伪造
  hunk。rename 在旧 path 上表现为 deleted、新 path 上表现为 added；两端都不
  存在也返回 `UnsupportedChange`（missing in both snapshots）。
- **纯权限/文件模式变化**：`old mode != new mode`（如 `100644 -> 100755`）
  即使 blob 相同也返回 `UnsupportedChange`，不声称无差异。
- **非普通文件**：symlink（`120000`）、submodule（`160000`）、目录/tree 等
  返回 `UnsupportedChange`（不是合法普通文件 blob），绝不跟随 symlink。
- **二进制/非 UTF-8**：任一端的 blob 含 NUL 字节或不是合法 UTF-8，返回 typed
  `DiffError::NonTextBlob { commit, path, side: "old"|"new", reason }`。若 blob
  本身是合法 UTF-8 但被仓库 `.gitattributes` 标为二进制（如 `-diff`），
  `git diff` 输出 `Binary files ... differ`，解析器返回
  `UnsupportedChange`（reason 含 binary）。
- 单端 blob 读取上限为 **4 MiB**（`MAX_DIFF_BLOB_INPUT_BYTES`）；超过返回 typed
  `DiffError::InputBlobTooLarge { commit, path, side, max_bytes }`，不做无界读取。

## 配置隔离、只读与参数安全

pinned diff 复用 #45/#77 的只读保护，不重造共享 wrapper：

- 启动先查询 `git --version`，要求 Git >= **2.45**（`GIT_NO_LAZY_FETCH` 门槛）；
  partial/promisor clone 检查（`extensions.partialClone` 非空或
  `remote.<name>.promisor` Git 布尔 true）返回
  `History(UnsupportedRepository)`，不 fetch。
- 共享 `new_git_command()` 除原有 `GIT_OPTIONAL_LOCKS=0`、
  `GIT_TERMINAL_PROMPT=0`、`GIT_PAGER=cat`、`PAGER=cat`、
  `GIT_NO_REPLACE_OBJECTS=1`、`GIT_LITERAL_PATHSPECS=1`、
  `GIT_NO_LAZY_FETCH=1`、`LC_ALL=C` 与 `env_remove("GIT_CONFIG")` 外，新增
  `env_remove("GIT_EXTERNAL_DIFF")`、`env_remove("GIT_DIFF_OPTS")`、
  `env_remove("GIT_ATTR_SOURCE")` 与 `GIT_ATTR_NOSYSTEM=1`；fake-git
  子进程日志断言继承的 `GIT_EXTERNAL_DIFF`/`GIT_DIFF_OPTS`/`GIT_CONFIG` 在
  所有子进程都未出现，单测断言 wrapper 明确移除 `GIT_ATTR_SOURCE` 并设置
  `GIT_ATTR_NOSYSTEM=1`。diff 子进程额外由
  `run_git_bounded_with_attr_source` 设置 `GIT_ATTR_SOURCE=<new-commit>`。
- 额外只读 plumbing 形状 `git var GIT_ATTR_GLOBAL` 仅用于获取 Git 自己解析的
  全局用户 attributes 路径（见下）；allowlist 精确匹配该两个参数，其他 `var`
  形状拒绝。
- 固定 `git diff` 参数形状（allowlist 精确匹配，任何额外/缺失/替换都失败）：
  `git --no-optional-locks --literal-pathspecs -C <repo> diff --no-ext-diff
  --no-textconv --no-color --no-renames --src-prefix=a/ --dst-prefix=b/ -U3
  --diff-algorithm=myers <full-old-commit> <full-new-commit> -- <normalized-path>`。
  `-M`/`-C`/`--find-renames`/`--no-index`/`--output`/改上下文/改算法/改前缀/
  缺 `--`/多个 path/绝对路径/`..`/短或表达式 revision 在 spawn 前被
  `validate_read_only_git_args` 拒绝（单测覆盖每条负控）。
  - 说明：实际 Git（已用 2.53.0.windows.2 验证）的 `git diff` **没有**
    `--no-mnemonic-prefix` 选项（只有 `diff.mnemonicPrefix` 配置）；本实现
    以固定 `--src-prefix=a/ --dst-prefix=b/` 覆盖前缀，并把
    `diff.mnemonicPrefix`/`diff.noprefix` 等配置作为有效 `diff.*` 拒绝，等效
    达成不漂移；fake-git 测试断言不会传入不存在的 `--no-mnemonic-prefix`。
- **有效 `diff.*` 配置检测**：diff 前用固定只读、bounded 的
  `git config --get-regexp ^diff\.`（`run_git_bounded`，同一 `timeout_ms` 与
  `MAX_REV_PARSE_OUTPUT_BYTES`；超时/超输出为 typed `GitCommand`）读取
  effective config（repo local/worktree、global、system、include 及继承的
  `GIT_CONFIG_*` 环境）。除 `diff.<driver>.textconv` 外，任一有效 `diff.*` 键
  （`diff.external`、`diff.context`、`diff.algorithm`、`diff.mnemonicPrefix`、
  `diff.noprefix`、`diff.renames`、`diff.orderFile`、`diff.interHunkContext`、
  `diff.indentHeuristic`、`diff.<driver>.command`、`diff.<driver>.xfuncname`、
  `diff.<driver>.cachetextconv` 及未来新增键）立即返回 typed
  `DiffError::UnsupportedConfiguration { key, reason }`，不启动 diff。
  - 唯一例外 `diff.<driver>.textconv`：固定 `--no-textconv` 已完全禁用所有
    textconv，且本实现用 `cat-file blob` 直接读取原始 blob；该键被显式
    “固定覆盖 + 测试证明不漂移”，不执行外部命令也不改变输出。此例外同时
    兼容 Git for Windows 系统默认的 `diff.astextplain.textconv`（否则标准
    Windows 安装下每次 pinned diff 都会误拒绝）；真实测试设置缺失的
    `diff.custom.textconv` 证明不带 `--no-textconv` 的直接 `git diff` 会失败、
    而本接口成功且输出正确。
- **`core.autocrlf`/`core.eol`/`core.attributesFile`/`core.bigFileThreshold`**：
  同样用固定只读 bounded 查询检测 effective 值。`core.autocrlf` 用
  `git config --type=bool --get core.autocrlf` 按 Git 布尔语义解析
  （`false`/`off`/`no`/`0`/显式空值 = false 安全；`true`/`yes`/`on`/`1`/**无值
  key 的隐式 true** = 拒绝；`input` 等非法布尔值也映射为 typed
  `UnsupportedConfiguration`，绝不把无值 key 当成空安全值）；`core.eol` 用
  `git config --get core.eol`，只要 key 存在（包括空/隐式空）一律 typed
  `UnsupportedConfiguration`，只有未配置才安全；`core.attributesFile` 与
  `core.bigFileThreshold` 只要有效配置存在就 typed `UnsupportedConfiguration`
  （后者会直接改变 Git 内置 binary 判定；未配置默认阈值远高于 4 MiB 输入上限）。
  调用方需移除这些会影响比较视图的配置；`core.autocrlf=false`、无
  `core.eol`/无 `core.attributesFile`/无 `core.bigFileThreshold` 的普通仓基线成功。
- **attributes 与工作树隔离**：`git diff` 的 binary/text 判定和 diff 属性会读
  gitattributes；默认会读工作树/索引/HEAD 的 `.gitattributes`，导致脏工作树或
  未 pin 提交 C 翻转为 binary、令 A/B 结果漂移。因此 pinned diff 的 diff 子
  进程显式设置 `GIT_ATTR_SOURCE=<new-commit>`，从固定的新提交 tree 读取
  gitattributes（不是 HEAD/工作树/索引/C），共享 wrapper 同时
  `env_remove("GIT_ATTR_SOURCE")` 并设置 `GIT_ATTR_NOSYSTEM=1`（不读系统
  attributes 文件）。但 Git 中优先级更高、仍可覆盖 tree attributes 的本地来源
  有三类，本接口全部在 diff 前 fail-closed 检测并 typed
  `UnsupportedConfiguration` 拒绝：
  - `core.attributesFile` 有效配置只要存在就拒绝；
  - 非空 `$GIT_DIR/info/attributes`：通过只读 bounded
    `git rev-parse --git-path info/attributes` + metadata 检查（空文件不拒绝）；
  - **默认用户（global）attributes**：不自行复刻 XDG/HOME 解析规则，而是调用
    Git 自己的固定只读形状 `git var GIT_ATTR_GLOBAL`（`var` 加入只读 plumbing
    allowlist，参数形状精确限定为 `var GIT_ATTR_GLOBAL`，其他 `var` 参数在
    spawn 前拒绝；同样走 `run_git_bounded`，受 `timeout_ms` 与输出字节上限约束）。
    输出路径**不做任何 trim/规范化**：只去掉恰好一个行尾终止符（`\r\n` 去两字节、
    否则 `\n` 去一字节）；**缺少终止符**、空输出、非 UTF-8 或去终止符后仍含
    `\n`/`\r`（多行）均 fail-closed 返回 typed `History(GitCommand)`，绝不静默
    跳过或猜测路径。保留前导/尾随空格等合法路径字节：返回路径若为相对路径，
    按 `repo_root` 解析（与所有子进程 `-C repo_root` 的 CWD 一致），再判存在与
    非空；存在且非空即 typed `UnsupportedConfiguration { key: "GIT_ATTR_GLOBAL",
    .. }`（reason 含解析后路径）；空文件/不存在允许。`git var` 失败、超时/截断
    也为 typed `History(GitCommand)`。`rev-parse --git-path info/attributes`
    的输出使用同一单行解析规则（不做 trim、必须有单行终止符），避免同类路径
    改写。因此 `XDG_CONFIG_HOME`/`HOME` 为**绝对路径**、**相对路径**（如
    `../app-config-rel`、`../home-rel`，相对 `repo_root` 而非调用进程 CWD）、
    以空格开头的相对路径（` cfg`、`./ cfg`）或未设置时，检查与 Git diff 子进程
    看到的是同一文件。
  测试覆盖无 override / 有非空默认用户文件（绝对与相对 XDG、绝对与相对 HOME、
  前导空格相对 XDG ` cfg` 与 `./ cfg`）/ 恢复三态，且先断言直接 `git diff`
  （带 `GIT_ATTR_SOURCE=<new>`）确实翻成 binary，证明检测的不是死文件；另验证
  `core.bigFileThreshold=1` 直接 `git diff` 翻成 binary 且本接口 typed 拒绝。
  测试中未 pin C 提交加入 `*.c -diff`、工作树 `.gitattributes` 写 `* -diff` 并
  弄脏目标文件后，A/B 结果仍逐字段不变且与固定 `GIT_ATTR_SOURCE=<new>` 的独立
  oracle 一致。
- 路径通过 `ls-tree -z <commit> -- <path>` 定位并校验 mode/type/blob oid；
  `cat-file blob` 读取两端校验文本性；这些探测、配置查询以及 `git diff`
  主命令都使用 `run_git_bounded`（墙钟 `timeout_ms` + stdout 字节上限 + 超限/
  超时杀子进程 + stderr 64 KiB bound/drain + 500ms reader grace）。仓库
  `rev-parse`/`cat-file -t`/partial/promisor 配置等短元数据探测沿用 #45/#77
  共享保护（有 stdout 上限；不做无界读取）。`timeout_ms` 约束每个 bounded
  Git 子进程；一次调用有固定数量的子进程步骤，因此总耗时是常数倍有界而非
  严格单次总 deadline，也不承诺单机延迟或 SLO。
- 不调用 `fetch`/`checkout`/`status`/`log` 或任何写命令；只读 plumbing 从
  对象库读取固定 commit/path，不读工作树文件、不改变 HEAD/index/refs/对象库。

## 错误语义

`DiffError` 变体：

- `History(HistoryError)`（`#[error(transparent)]`）：复用共享错误
  `InvalidCommitId`、`InvalidPath`、`NotGitRepository`、`CommitUnavailable`、
  `MissingObject`、`UnsupportedRepository`、`UnsupportedGitVersion`、
  `GitCommand`、`SnapshotRevisionUnavailable` 等。
- `InvalidMaxOutputBytes`、`InvalidMaxLines`、`InvalidTimeoutMs`：options 非法
  （0 或超上限，spawn 任何 Git 前拒绝）。
- `RepositoryIdentityMismatch { reason }`：manifest root 缺失/不可访问/与
  `repo_root` 不同、跨仓 manifest 或多仓 workspace manifest。
- `UnsupportedChange { path, reason }`：添加/删除/重命名/missing-both/纯权限
  变化/symlink/非普通 blob/Git 二进制属性。
- `UnsupportedConfiguration { key, reason }`：有效 `diff.*`（textconv 例外外）、
  `core.autocrlf`/`core.eol`/`core.attributesFile`/`core.bigFileThreshold`
  不安全配置，或非空 `$GIT_DIR/info/attributes`/默认用户 attributes 文件。
- `NonTextBlob { commit, path, side, reason }`：NUL 或非 UTF-8 blob。
- `InputBlobTooLarge { commit, path, side, max_bytes }`：单端 blob > 4 MiB。
- `MalformedOutput { reason }`：`git diff` 输出非预期/损坏/行数不匹配/
  非 LF 终止等 fail-closed 错误。

缺 commit/tree/blob、脏/legacy/非 Git 快照、身份不一致、参数失败均为 typed
error，绝不返回空且 `complete=true` 的伪造结果；截断/超时/shallow 为显式
incomplete 结果，绝不冒充完整。

## 测试与复现

```bash
cargo test -p xref-index --test git_diff -- --nocapture
cargo test -p xref-index --test git_diff_config_env -- --nocapture
cargo test -p xref-index --test git_diff_timeout -- --nocapture
cargo test -p xref-index --test git_diff_trace -- --nocapture
cargo test -p xref-index --lib history
```

- `crates/xref-index/tests/git_diff.rs`（真实临时 Git 仓 + 真实 `build_index`
  clean 单仓 manifest）：
  - `pinned_diff_matches_independent_oracle_a_to_b_ignores_c_dirty_and_git_untouched`：
    固定路径 `src/中文 空格 file.c`，A→B 多段修改生成 ≥3 个分离 hunk；独立
    `git diff`（固定参数 + `--literal-pathspecs` + 固定
    `GIT_ATTR_SOURCE=<new-commit>`）逐 hunk/行范围/上下文/有序
    文本/字节数对拍；低层入口与 snapshot 入口一致；同提交与不同提交同 blob
    均 `same_blob=true`/空 hunk/`complete=true`；新增未 pin C 提交（同时提交
    `*.c -diff` 的 `.gitattributes`）并弄脏目标文件/`.gitattributes`/
    untracked 后 A/B 结果逐字段不变、C 与脏属性不泄漏、`.git` 与工作树逐字节
    不变、无 `index.lock`。
  - `empty_files_no_literal_newline_literal_paths_and_unsupported_changes_are_explicit`：
    空↔非空、文件尾无换行（`\ No newline at end of file`）与 oracle 对拍；
    `glob[1].txt` 与 `glob1.txt` 同时修改时 literal 路径只返回 `glob[1].txt`；
    添加/删除/rename/missing-both 为 typed `UnsupportedChange`；NUL（old/new
    两侧）与非 UTF-8 为 `NonTextBlob`；`.gitattributes -diff` 为
    `UnsupportedChange`（binary）；`update-index --chmod=+x` 纯权限变化为
    `UnsupportedChange`；cacheinfo 120000 symlink 为 non-regular
    `UnsupportedChange`。
  - `identity_provenance_invalid_inputs_missing_objects_and_partial_signals_are_typed`：
    旧/新 manifest root 错误、跨仓 manifest、缺/空/不存在 root、多仓
    `workspace_repositories` object 形状均为 typed
    `RepositoryIdentityMismatch`；dirty/legacy/non-Git/缺 commit/HEAD/短
    commit 为 `SnapshotRevisionUnavailable`/`InvalidCommitId`；options 边界；
    非法 commit/path/非 Git；删除 tree/blob/commit 对象分别得到 typed
    `MissingObject`/`MissingObject`/`CommitUnavailable` 且仓库字节不变；
    `remote.origin.promisor` 布尔语义（false 允许，true 拒绝）与
    `extensions.partialClone` 返回 `UnsupportedRepository` 且仓库不变。
  - `output_line_and_blob_input_caps_are_explicit_and_never_complete`：
    `max_lines` 恰好等于总行数时完整；只容纳第一 hunk 时只返回第一完整 hunk
    且 `truncated=true`/`complete=false`/`LineLimitReached`；首 hunk 超限时
    返回空 hunk；输出字节上限截断只保留完整 hunk 前缀且 `output_bytes==cap`；
    1 字节上限返回空 hunk + incomplete；字节+行双上限同时报告两个 reason；
    单端 4 MiB+1 blob 返回 `InputBlobTooLarge`。
  - `no_newline_markers_are_required_for_hunk_completeness_at_byte_caps`：
    真实 A/B `one\nold` → `one\nnew`（两端无末尾 LF，需要两个 EOF 标记）；
    `max_output_bytes` 分别落在最后内容行之后、最终标记行中间、最终标记 LF
    之前时均 `truncated=true`/`complete=false` 且 `hunks=[]`/`line_count=0`
    （缺新侧标记不返回半个 hunk）；覆盖到完整标记终止处（含恰好等于完整输出
    字节数）时返回 1 个完整 hunk 且含 2 个 `NoNewline` 标记、`complete=true`。
- `crates/xref-index/tests/git_diff_config_env.rs`（单进程环境回归）：
  `effective_diff_config_is_rejected_while_textconv_and_external_env_are_overridden`
  在进程级设置恶意 `GIT_EXTERNAL_DIFF`/`GIT_DIFF_OPTS` 后基线与固定 3 行上下文
  不变（fake-git 日志另证环境变量被移除）；repo local `diff.external`/
  `diff.context`/`diff.mnemonicPrefix`/`diff.orderFile`、`core.attributesFile`
  与 `core.autocrlf=true/input/yes/1`
  以及追加到 `.git/config` 的无值隐式 true `core.autocrlf`、`core.eol=空/lf/crlf/native`
  全部 typed `UnsupportedConfiguration`，恢复后基线
  完全一致；非空 `$GIT_DIR/info/attributes`（`*.c -diff`）以及默认用户
  attributes 分支（绝对 XDG、绝对 HOME、相对 `XDG_CONFIG_HOME=../app-config-rel`、
  相对 `HOME=../home-rel`、仓库内前导空格相对目录 `XDG_CONFIG_HOME=" cfg"` 与
  `"./ cfg"`）均先由直接 `git diff` + `GIT_ATTR_SOURCE`
  证明会翻成 binary（前导空格目录不会被 trim 后漏检），再由本接口返回 typed
  `UnsupportedConfiguration`（key `GIT_ATTR_GLOBAL`），移除/恢复后基线一致；
  `core.bigFileThreshold=1` 同样先由直接 `git diff` 证明 binary 再被本接口
  typed 拒绝，恢复后基线一致；
  `diff.custom.textconv` 指向缺失命令时直接 `git diff`（无
  `--no-textconv`）失败，而本接口成功并输出正确 raw 文本；通过
  `GIT_CONFIG_GLOBAL` 注入 `diff.context`/`core.eol` 同样被检测拒绝；旧式
  `GIT_CONFIG` 指向空文件时本地 `diff.context` 仍被检测拒绝（共享 wrapper
  移除 `GIT_CONFIG`，检测与执行同一配置视图）。
- `crates/xref-index/tests/git_diff_timeout.rs`（真实进程边界 fake git）：
  `pinned_diff_timeout_kills_child_keeps_only_complete_hunks_and_fixes_args_env`
  fake git 对 `git diff` 输出完整第一 hunk + 不完整第二 hunk 后 sleep 15s；
  `timeout_ms=500` 在远小于 15s 内杀子进程并返回 `complete=false`/
  `truncated=true`/`TimeoutReached`、仅保留完整第一 hunk、精确断言传入的
  fixed diff 参数（无 `-M`/`-C`/`--find-renames`/`--no-index`/`--output`/
  `--no-mnemonic-prefix`）、**每个**子进程环境均无 `GIT_EXTERNAL_DIFF`/
  `GIT_DIFF_OPTS`/`GIT_CONFIG`、无 fetch/remote helper、仓库与 `.git` 不变；
  另让 `config --get-regexp ^diff\.` 挂起 15s，验证有效配置检测同样在时限内
  以 typed `GitCommand` 超时失败。
- `crates/xref-index/tests/git_diff_trace.rs`（单进程 `GIT_TRACE` 离线/只读）：
  `normal_shallow_and_partial_diff_paths_are_offline_and_leave_repository_unchanged`
  普通 A/B diff trace 无 `fetch`/`git-remote-`/`checkout` 且 `.git`/工作树
  逐字节不变；写入 `.git/shallow` 后结果 `shallow=true`/`complete=false`/
  `truncated=false`/`ShallowRepository` 且 hunk 与普通结果一致、仓库不变；
  真实 `file://` `--no-checkout --filter=tree:0` partial clone（promisor）上
  调用返回 `UnsupportedRepository`、trace 无 fetch/remote helper、partial
  clone 的 `.git` 与工作树逐字节不变。
- `history.rs` 单测：
  `diff_options_parser_and_textconv_config_classification_are_strict` 覆盖
  options 边界、`diff.<driver>.textconv` 白名单分类、多 hunk 解析/行号、
  空↔非空零行范围、无换行标记（含内容行数已满但缺末尾 EOF 标记/标记行未终止
  的 partial 丢弃与 full 拒绝、无 LF 上下文 EOF 只需一个标记、无预期标记时的
  多余标记拒绝）、line cap 只留完整 hunk、部分输出/未终止行/不完整 hunk 与
  非 LF 终止拒绝、binary/mode/rename 行、坏 header/count/空行/意外行
  fail-closed；`read_only_config_shapes_and_git_version_are_enforced`
  覆盖 diff 参数精确 allowlist（拒绝 `-M`/`-C`/`--find-renames`/`--no-index`/
  `--output`/`--no-mnemonic-prefix`/改上下文/算法/前缀/任意 revision/仓库外
  路径/多 path）、只读 config 固定 pattern、`var` 精确形状白名单（只接受
  `var GIT_ATTR_GLOBAL`，拒绝其他变量/`-l`/额外参数）与 `new_git_command`
  明确 env_remove `GIT_CONFIG`/`GIT_EXTERNAL_DIFF`/`GIT_DIFF_OPTS`/
  `GIT_ATTR_SOURCE` 并设置 `GIT_ATTR_NOSYSTEM=1`；
  `single_line_git_output_preserves_spaces_and_rejects_malformed` 覆盖单行
  Git 输出解析：前导/尾随空格原样保留、只去一条 LF/CRLF 终止符，缺终止符/空/
  多行/内部 CR/非 UTF-8 全部 typed 拒绝。

## 未承诺

- 本库不做 HTTP/Web/UI、历史分页、全仓 diff、多文件 diff、
  rename/move/copy 检测、二进制 diff、非 UTF-8 编码转换、symlink/submodule
  内容、写操作或自动 fetch/checkout；#81 的最小 HTTP 入口固定 pair 契约见
  `docs/api-v1.md` §4.4，#170 的只读 MCP 薄适配（仅映射该固定 pair HTTP，
  显式双 pin，不 trim/不 auto-swap/fill，保留 partial）见 §12；#81 HTTP
  将请求双 pin 与运维配置的 old/new 逐端精确比较，配置两端不同时交换/未知/
  同端重复/padded pin 均为 `409 snapshot_mismatch`，配置本身为同一 pin
  （如 `--snapshot B --file-diff-old-snapshot B`）时 B/B 请求按本库同提交/
  同 blob 语义返回 `200`、`same_blob=true` 并原样透传，不新增特殊能力；
  两者均不改变本库 diff 语义或预算。
- 静态 3 行上下文和 myers 仅是固定契约，不是性能或延迟 SLO；`timeout_ms`
  是有界子进程预算而非大仓延迟保证。
- 不证明 Git 对象签名或可信历史，也不读取 live HEAD/工作树替代固定提交。
