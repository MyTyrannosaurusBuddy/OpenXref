# 固定快照单文件行范围只读 Git blame 库接口（#77）

多仓固定快照的单授权 mount 行范围 blame 库入口（#281，复用本文件 #77
`pinned_file_blame` 与 #261 预检）见 [`mount-file-blame.md`](mount-file-blame.md)；
其独立显式 opt-in HTTP 薄接口 `GET /api/v1/file/mount-blame`
（#283 embedding 构造器，或 #285 本地 loopback-only CLI
`xref serve --mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT` repeatable 映射，
独立于 `--mount-history-root`、默认不启用，保持单仓
`GET /api/v1/file/blame` 不变）见 `docs/api-v1.md` §4.9。

本契约覆盖 `xref-index::history` 的 library 层固定快照 blame 接口；最小 HTTP
adapter `GET /api/v1/file/blame`（#78）见 `docs/api-v1.md` §4.3，它只做薄桥接，
不重写本库。同仓单文件只读文本 diff 库接口（#80）是同一模块内的独立契约，见
`docs/git-diff.md`。本 blame 契约不做 Web、MCP、diff、发布或 history 分页；
不提供源码全文、commit message 或 UI。

## API

```rust
use xref_index::history::{
    pinned_file_blame, pinned_file_blame_for_snapshot, FileBlameOptions,
};

// 推荐：只使用干净单仓快照 manifest 的 source_revision.commit。
let blame = pinned_file_blame_for_snapshot(
    repo_root,
    &manifest_json,
    "src/中文 空格 file.c",
    2, // 1-based inclusive start line
    4, // 1-based inclusive end line
    FileBlameOptions::default(),
)?;

// 低层入口：仅当调用方已持有可信的 recorded commit 时直接查询。
let blame = pinned_file_blame(
    repo_root,
    recorded_commit, // 完整 40/64 hex commit id
    "src/a.c",
    2,
    4,
    FileBlameOptions::default(),
)?;
```

- `repo_root` 必须是单个 Git worktree 的 top-level；路径沿用
  `validate_path` 的规范化 repo-relative 规则（非空、`/` 分隔、无绝对路径/
  `..`/`.`/空段/反斜杠/控制字符、长度 <=4096）。
- 固定快照入口只接受 `manifest["source_revision"]` 中 `kind=="git"`、
  `status=="clean"` 且带完整 `commit` 的记录；脏/legacy/非 Git/缺少 provenance
  返回 typed `SnapshotRevisionUnavailable`，不使用 live HEAD、工作树文件或请求
  传入的任意 revision/root。低层入口也只接受完整 commit id。
- 返回 `FileBlame`，`lines[]` 按快照内行号升序：

```rust
pub struct FileBlameOptions {
    pub max_lines: usize,         // 默认 200，范围 1..=5000
    pub max_output_bytes: usize,  // 默认 256 KiB，范围 1..=1 MiB
    pub timeout_ms: u64,          // 默认 5000，范围 1..=30000
}
pub struct FileBlameLine {
    pub line_number: usize,    // 1-based snapshot line
    pub commit: String,        // porcelain 来源 commit OID（完整 40/64 hex，小写）
    pub source_path: String,   // porcelain filename 原样（解 C-quoted），不归一化成请求路径
    pub original_line: usize,  // 1-based 来源文件和来源提交中的原始行号
}
pub struct FileBlame {
    pub recorded_commit: String,
    pub path: String,
    pub start_line: usize,        // 请求的 1-based 闭区间
    pub end_line: usize,
    pub max_lines: usize,
    pub max_output_bytes: usize,
    pub timeout_ms: u64,
    pub lines: Vec<FileBlameLine>,
    pub output_bytes: usize,      // 实际从 git blame stdout 读取并保留的字节数（受上限约束）
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub moves_copies_followed: bool, // 固定 false：不启用 -M/-C
    pub attribution_note: &'static str,
    pub incomplete_reasons: Vec<BlameIncompleteReason>,
}
```

`BlameIncompleteReason`（`as_str()`）：

- `OutputByteLimitReached` = `output_byte_limit_reached`：`git blame` stdout 超过
  `max_output_bytes`（子进程被终止/读取截断），只保留上限内完整 porcelain 记录；
- `TimeoutReached` = `timeout_reached`：`git blame` 子进程超过 `timeout_ms`
  （被终止），保留超时前已完整解析的记录；
- `ShallowRepository` = `shallow_repository`：仓库是 shallow，归属可能不完整。

## 区间、预算与错误语义

- 行号是 **1-based 闭区间**。`start_line == 0`、`end_line == 0` 或
  `start_line > end_line` 返回 typed `BlameError::InvalidLineRange`。
- 请求区间长度超过 `max_lines` 返回 typed `BlameError::LineRangeTooLarge`；
  这是明确的请求边界拒绝，不静默截断伪装成成功。`max_lines` 是行数上限，
  不等于计算有界；真正限制上游 blame 计算的是子进程墙钟 `timeout_ms` 与
  stdout 字节上限 `max_output_bytes`（有界读取，超限杀子进程）。
- 区间越过 EOF：`git blame` 对起点已越过 EOF 会报
  `fatal: file <path> has only N lines`，映射为 typed
  `BlameError::LineOutOfRange { total_lines: Some(N), .. }`；起点在文件内但终点
  越过 EOF 时 Git 会静默截短输出，adapter 发现完整解析行数少于请求长度且未触发
  预算限制，同样返回 `LineOutOfRange`（`total_lines` 由起点与已返回行数推导），
  绝不当作部分成功或完整结果。
- `max_output_bytes` / `timeout_ms` 触发时返回 `Ok(FileBlame)`，但
  `truncated=true`、`complete=false`、`incomplete_reasons` 含对应原因；只包含
  截断前**以 LF 终止**的完整解析记录并保持行号连续；未终止的尾行（包括 tab
  前缀的内容行）一律不接纳。`complete = incomplete_reasons.is_empty()`，
  `truncated = output_truncated || timed_out`。
- shallow 仓库返回 `Ok(FileBlame)` 且 `shallow=true`、`complete=false`、
  `truncated=false`、`incomplete_reasons=["shallow_repository"]`（与 history
  adapter 的 shallow 语义一致，不声称完整）。
- `BlameError` 变体：
  - `History(HistoryError)` 复用共享保护/错误：`InvalidCommitId`、`InvalidPath`、
    `NotGitRepository`、`CommitUnavailable`、`PathUnavailable`、`MissingObject`、
    `UnsupportedGitVersion`、`UnsupportedRepository`、`GitCommand`、
    `SnapshotRevisionUnavailable` 等（`#[error(transparent)]`）；
  - `InvalidMaxLines`、`InvalidOutputByteCap`、`InvalidTimeoutMs`：options 非法；
  - `InvalidLineRange`、`LineRangeTooLarge`、`LineOutOfRange`；
  - `UnsupportedConfiguration { key, reason }`：存在有效 `blame.*` 配置时在
    spawn blame 前 fail-closed 拒绝（见下节）；
  - `MalformedOutput`：porcelain 输出缺失/损坏/非预期字段。
- 缺对象、缺 commit、路径不可用、非 Git、脏/legacy/non-Git 快照均为 typed
  error，绝不返回空且 `complete=true` 的伪造结果。

## 只读、offline 与 Git 保护

blame 复用文件历史同一套保护，不重造：

- 先执行 `git --version`，要求 Git >= **2.45**（`GIT_NO_LAZY_FETCH` 门槛）；
  低于/不识别版本返回 `History(UnsupportedGitVersion)`，不执行仓库命令；
- 只读检查 `extensions.partialClone` 与 `remote.<name>.promisor`
  （`config --type=bool --get-regexp` Git 布尔语义：false/no/off/0/空串不拒绝，
  true/yes/on/1/隐式 true 拒绝）；partial/promisor clone 返回
  `History(UnsupportedRepository)`，不 fetch；
- **有效 `blame.*` 配置隔离**：调用 blame 前用固定只读形状
  `git config --get-regexp ^blame\.`（白名单只接受这一固定内部 pattern，不接受
  调用方参数；同样走 bounded 子进程，应用 `timeout_ms` 与
  `MAX_REV_PARSE_OUTPUT_BYTES`，超时/截断返回 typed `GitCommand`）读取
  effective config（含 repo local/worktree、global、system、include 及继承的
  `GIT_CONFIG_*` 环境）。只要存在任一有效 `blame.*` 键
  （包括但不限于 `blame.ignoreRevsFile`、`blame.showRoot`、
  `blame.blankBoundary`、`blame.markUnblamableLines`、`blame.markIgnoredLines`、
  `blame.showEmail`、`blame.date`、`blame.coloring` 及未来同前缀键），立即返回
  typed `BlameError::UnsupportedConfiguration { key, reason }`，不启动 blame。
  因此 `blame.ignoreRevsFile` 指向工作树文件（空文件 / 内容变化 / 文件缺失三种
  状态）都不会读取工作树、不会改变同一 pin 的归属，也不会退化成缺失文件的
  `GitCommand` 失败；调用方需移除相应 `blame.*` 配置后再查询固定快照 blame；
- 校验 `rev-parse --show-toplevel`、`rev-parse --is-shallow-repository`、
  `cat-file -t`（recorded commit）与 `ls-tree -z <commit> -- <path>`（路径
  必须是该 commit 的 blob）后再调用 blame；
- 允许的 blame 形状严格限定为：
  `git --no-optional-locks --literal-pathspecs -C <repo> blame --line-porcelain -L <start>,<end> <full-commit> -- <normalized-path>`。
  `-M`/`-C`/`--contents`/缺失 `--`/绝对路径/`..`/非完整 commit 等在 spawn 前
  被 allowlist 拒绝；每条命令继续设置 `GIT_OPTIONAL_LOCKS=0`、
  `GIT_TERMINAL_PROMPT=0`、`GIT_NO_REPLACE_OBJECTS=1`、
  `GIT_LITERAL_PATHSPECS=1`、`GIT_NO_LAZY_FETCH=1`、`GIT_PAGER=cat`、`LC_ALL=C`，
  并在共享 wrapper `new_git_command()` 中 `env_remove("GIT_CONFIG")`：旧式
  `GIT_CONFIG` 只重定向 `git config` 而不影响其它 Git 命令，移除后只读配置检测
  （partial/promisor 与 `blame.*`）与 blame/history 执行始终看到同一
  repo/global/system 配置视图，不会因调用方环境变量被拆分；`--line-porcelain`
  的源码内容行被丢弃、不进入返回值；
- 不调用 `fetch`/`checkout`/任何写命令；blame 始终以 `<recorded_commit> -- <path>`
  从对象库读取，不读工作树、不切换 checkout。stderr 读取同样有界（64 KiB 上限
  并持续 drain 防止阻塞）；超时/超输出预算会终止子进程并回收，pipe reader 等待
  也有上限（500ms grace），避免后代继承 pipe 时 join 无限阻塞。取舍说明：若被
  终止的 git 进程有后代进程继承了 stdout/stderr pipe 且长期静默不关闭 pipe，
  bounded 调用仍会在 grace 后 fail-closed 返回，但对应 reader 线程会 detach
  直到该后代关闭 pipe/退出（线程与读端 fd 在此期间保留）；正常直接调用的
  `git blame` 不派生持久后代，不会命中该路径。若调用方通过会派生长驻后代且继承
  pipe 的包装 git 运行长驻 server，应在包装层关闭/不继承多余 pipe 或自行限制。

## Porcelain 映射与语义边界

- 默认 Git blame 语义：不使用 `-M`/`-C` 等移动/复制探测；
  `moves_copies_followed=false`，`attribution_note` 明确说明。
- 解析 `--line-porcelain` 的记录头（来源 commit、原始行号、最终快照行号）和
  `filename` 字段；Git 默认对非 ASCII/特殊字符 `filename` 做 C-quoted，adapter
  解 octet/C 转义后原样放入 `source_path`。**若来源路径与请求路径不同，按 porcelain
  原样返回，不归一化成请求路径**。
- 不返回源代码文本、commit message、作者/时间或 diff；调用方如需源码可另行
  按快照路径读取。
- 未承诺：移动/复制检测（需 `-M`/`-C`，本接口明确不开启）、跨项目/跨仓库
  blame、大仓延迟/SLO、HTTP/Web/MCP/UI 入口、history 分页或 diff。blame 的
  上游历史计算可能遍历整段文件历史，因此由子进程时间与输出字节上限约束，而非
  依靠“只请求少量行”。

## 测试与复现

```bash
cargo test -p xref-index --test git_blame -- --nocapture
cargo test -p xref-index --test git_blame_config_env -- --nocapture
cargo test -p xref-index --test git_blame_config_env_git_config -- --nocapture
cargo test -p xref-index --test git_blame_timeout -- --nocapture
cargo test -p xref-index --test git_history_version -- --nocapture
cargo test -p xref-index --lib history
```

- `crates/xref-index/tests/git_blame.rs`：
  - `pinned_blame_matches_independent_oracle_for_a_and_b_ignores_c_dirty_and_git_untouched`：
    真实最小 Git 仓库，固定路径 `src/中文 空格 file.c`，A→B 修改部分行并追加，
    A/B 快照 manifest 分别对同一路径执行一行/多行查询，与独立运行的
    `git blame -c core.quotePath=false --line-porcelain` 逐条（line_number/commit/
    source_path/original_line）对拍；随后新增未 pin 的 C 提交、脏工作树和
    untracked 文件，断言 A/B 结果不变、C 不出现、工作树与 `.git` 逐字节不变、
    无 `index.lock`；低层入口与快照入口一致。
  - `bad_ranges_eof_options_errors_and_budgets_are_typed_and_not_complete`：
    坏区间（0/start>end）、越 EOF（起点越界与终点越界）、`max_lines` 超限、
    非法 options/commit/path、非 Git/脏快照/缺 commit、输出字节上限触发
    （返回 `complete=false`/`truncated=true`/`OutputByteLimitReached`，只保留
    完整解析行，绝不标 complete）。
  - `shallow_is_explicit_incomplete_and_partial_or_non_git_are_rejected_without_writes`：
    shallow 返回 `complete=false`/`ShallowRepository`；promisor 布尔 true 与
    `extensions.partialClone` 返回 `UnsupportedRepository` 且仓库不变，显式
    false 仍允许；缺 tree 对象返回 `MissingObject`；非 Git 返回
    `NotGitRepository`。
  - `effective_blame_config_is_rejected_and_worktree_ignore_file_states_do_not_drift`：
    设置 repo local `blame.ignoreRevsFile` 指向工作树文件，覆盖空文件、写入 B
    SHA（若直接运行 git blame 会改变同 pin 归属）、删除文件（若直接运行 git
    blame 会报缺失文件错误）三种状态：library 均在 spawn blame 前返回 typed
    `UnsupportedConfiguration`（key 对应 `blame.ignoreRevsFile`），不读工作树、
    不漂移、不退化成 `GitCommand`；另逐一验证 `blame.showRoot`/
    `blankBoundary`/`markUnblamableLines`/`markIgnoredLines`/`date`/`coloring`/
    `showEmail` 同样拒绝；移除配置后恢复正常归属。
  - `output_byte_cap_boundaries_only_return_records_ended_by_lf`：用真实 git
    blame 原始输出计算四个 cap 边界——tab 前、只含 tab、内容行少最后一个 LF、
    精确到记录终止 LF：前三者返回 0 条完整记录，精确 LF 返回 1 条且
    `complete=false`/`truncated=true`/`OutputByteLimitReached`（未终止尾行，
    包括 tab 内容行，绝不当完整记录）。
- `crates/xref-index/tests/git_blame_config_env.rs`：
  `effective_global_and_system_blame_config_are_rejected_without_worktree_reads`
  用有效 `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM` 分别注入
  `blame.ignoreRevsFile`（缺失工作树文件）与 `blame.showRoot`，验证 effective
  config 检测同样 typed 拒绝；清空后基线正常。
- `crates/xref-index/tests/git_blame_config_env_git_config.rs`（独立进程）：
  `git_config_selector_cannot_split_config_check_from_blame_or_partial_protection`
  在进程级设置旧式 `GIT_CONFIG` 指向空配置：①普通仓仍成功；②仓内真实配置
  `blame.ignoreRevsFile` 时工作树空/填入 B SHA/缺失三态仍全部 typed
  `UnsupportedConfiguration`；③真实 `--filter=tree:0` partial/promisor clone 与
  `extensions.partialClone` 标记仓在 blame 与 history 两条路径仍返回
  `UnsupportedRepository`，`GIT_TRACE` 无 fetch/git-remote、`.git` 逐字节不变。
- `crates/xref-index/tests/git_blame_timeout.rs`：
  `pinned_blame_timeout_kills_child_and_returns_typed_incomplete_result` 用真实
  进程边界 fake git（先输出一条完整 porcelain 记录再 sleep）验证 500ms 子进程
  时间上限返回 `complete=false`/`truncated=true`/`TimeoutReached`、保留已解析
  行、及时杀子进程、精确调用参数无 `-M`/`-C`，仓库与 `.git` 不变；同一测试
  还让 `config --get-regexp ^blame\.` 挂起，验证有效配置检测同样在时限内终止并
  返回 typed `GitCommand` 超时错误。
- `crates/xref-index/tests/git_history_version.rs` 扩展验证 blame 同样继承
  Git >=2.45 版本门槛（2.44 在仓库命令前拒绝、2.45 通过并调用 read-only blame）。
- `history.rs` 单测 `blame_options_ranges_parser_and_read_only_args_are_strict`
  覆盖 options/range 边界、blame 参数白名单、固定只读
  `config --get-regexp ^blame\.` 白名单（拒绝调用方任意 pattern/赋值）、
  C-quoted 非 ASCII `filename` 解码、`source_path` 不归一化、截断 porcelain
  解析与 EOF 行数解析。

## MCP 只读适配（#165）

`openxref_file_blame` 是既有 `GET /api/v1/file/blame` 的薄只读 MCP adapter
（不修改本文件所述的库/HTTP 语义）：固定显式 pin、literal normalized
repo-relative path、1-based 闭区间 `start_line/end_line`（严格正整数且区间
≤200 行）；所有结构与边界错误本地 typed 400 零后端请求，仅合法范围内请求发
一次 GET，保留后端 pin-priority 409/404/409/500 typed 错误与完整 16 字段
响应（`recorded_commit`、`lines[]` 的 `line_number/commit/source_path/
original_line`、`output_bytes`、`complete/truncated/shallow`、
`moves_copies_followed`、`attribution_note`、`incomplete_reasons` 等）。
真实验证见 `crates/xref-cli/tests/file_blame_serve.rs` 与
`tools/verify_mcp_sdk_interop.py`。
