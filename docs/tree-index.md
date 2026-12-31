# Tree 直接子项目录索引、路径前缀 Top-K、精确/前缀 basename Top-K、大目录有界分页、符号名前缀 Top-K、符号名子串 Top-K 与单身份位置定位（#38/#60/#86/#89/#102/#104/#108）

本文件包含已验收的 `PathDirectoryIndex` 直接孩子索引、“大目录的有界直接孩子
分页”切片、库内“规范化路径前缀 Quick Open 有界 Top-K”切片（#60）、库内
“精确 basename Top-K”切片（#86，选型 A：快照构建时预排序的 basename bucket）、
库内“basename 前缀 Top-K”切片（#89，共享有序 basename 键序列 + 预排序
bucket）、库内“固定快照符号名前缀 Top-K 候选身份查询”切片（#102，
复用 `symbols.name` SQLite 索引的有界字节范围查询）、库内“固定快照符号名
字面子串 Top-K 候选身份查询”切片（#108，沿 `idx_symbols_name` 稳定顺序的
单一有界流式 SQLite 游标 + 应用层字面子串匹配，含显式预算部分状态），以及库内
“固定快照单身份位置定位”切片（#104，按显式 `symbol_id` 精确查询并验证其
可读本地位置）。
旧 `/api/v1/tree` 请求（无 `limit`/`cursor`）响应与行为保持兼容；显式 opt-in
分页只支持 `depth=1`，不做递归分页、autocomplete、substring 或 UI 改造。
更深 `depth` 仍支持且与旧实现逐项一致。

#278 新增的固定快照 mount-owned 精确 basename Top-K 库层入口
（`Searcher::file_basename_top_k_in_mount`）见
[`mount-owned-basename-top-k.md`](mount-owned-basename-top-k.md)；该文档记录
selector validation 的真实 binary-search probes（`selector_validation_probes` /
错误携带计数）与 bucket/candidate 分账口径，既有 #86 `file_basename_top_k`
接口/结果/排序/工作量保持不变。

## 实现

- 新增 `crates/xref-index/src/tree_index.rs` 的 `PathDirectoryIndex`：
  - 每个目录 path（`""` 为根）保存排序去重后的直接子目录段和按完整路径排序的
    直接子文件 id 列表；构建输入为快照已有的 `files: HashMap<i64, FileMeta>`。
  - 在 `load_generation` 中每个不可变 snapshot 只构建一次，存放于
    `Arc<SnapshotData>`，由 `SearcherPool` 的所有只读 worker 共享；不按请求重建。
  - `query(prefix, depth)` 对 `depth=1` 只做一次目录 key 查找并扫描该目录直接
    子项，访问量 O(1 + 目标目录子项数)，不随无关文件数 F 增长。
  - `depth>1` 递归展开请求子树，排序保持旧语义：先所有目录（按路径升序），
    再所有文件（按路径升序）；prefix 精确匹配、大小写敏感、Unicode 原样，
    相似前缀（`a` 不匹配 `ab/`）和文件型 prefix 结果与旧扫描一致。
- `Searcher::tree` 保持原签名和返回类型；新增 `Searcher::tree_with_work`
  （返回 `TreeQueryWork` 诊断计数）和 `Searcher::directory_index_stats`
  （构建内存估算/节点计数）。HTTP 路由与响应字段完全不变。
- 目录索引额外内存为每个 snapshot 一次：保存 `FileMeta` id 链接、子目录名和
  目录 key；报告估算堆字节与实测进程 RSS 增量。未改变 SQLite schema 或
  `INDEX_FORMAT`。

## 有界直接孩子分页（opt-in）

- `PathDirectoryIndex::query_page(prefix, limit, after, files)` / `Searcher::tree_page`
  仅基于已排序 `dirs`/`files` 向量二分定位
  cursor 边界，只物化当页 `<= limit` 个直接孩子；目录在前、文件在后，各自按
  完整 path 排序，不复制/排序整个目录。
- HTTP 显式 opt-in：`GET /api/v1/tree?...&limit=1..=500[&cursor=tree1:...]`。
  仅有效 `depth=1`；不带 `limit`/`cursor` 时仍返回旧 `{snapshot_id, entries}`
  （无 `complete`/`next_cursor`）。分页响应为 `{snapshot_id, entries, complete,
  next_cursor}`；cursor 绑定 snapshot + 规范化目录（首尾 `/` 归一）+ 边界
  `(dir|file, path)`，可在跨页改变合法 `limit`；旧/错 snapshot cursor 返回
  `409 snapshot_mismatch`，目录切换/非法 limit/cursor-without-limit/深度>1
  返回 `400 bad_request`。非法/篡改 cursor 包含校验版本、目录/边界长度与
  NUL 等。
- `TreeQueryWork` 分页算法名 `immutable_directory_index_page`；诊断计数
  `child_dirs_scanned`/`child_files_scanned` 是“二分探测 + 当页物化条目”的
  实际访问数，不包含未访问的孩子，因此每页为 `O(limit + log N)`。
- capabilities 增加 `limits.tree_page_size_max=500` 与
  `features.tree_direct_children_pagination=true`。
- 对拍测试（`crates/xref-index/tests/tree_index.rs` 新增 3 项，总 7 项）：
  - 真实小语料 Unicode/空格目录/重名 basename/多 depth 下，`limit=1/2/3/5/500`
    拼页与 `tree(prefix,1)` 逐项一致；覆盖目录→文件接缝、空/根/尾斜杠、文件
    前缀、不存在前缀、跨页改变 limit；
  - cursor 边界之后/最后文件空的终止页；缺失 prefix 空终端页；
  - 20,000 直接孩子（10,000 目录 + 10,000 文件）大目录、`limit=50` 共 400 页：
    拼页与全量完全一致，每页 `child_dirs_scanned <= 64`、
    `child_files_scanned <= 64`（`<= limit + 32`，远小于 20,000），首目录页
    `child_files_scanned=0`；实测可复现命令：
    `cargo test -p xref-index --test tree_index large_directory_pages_do_not_scan_or_sort_all_children -- --nocapture`
    输出 `pages=400 limit=50 max_dir_scanned=64 max_file_scanned=64
    total_children=20000`。
- `crates/xref-server/tests/api_v1.rs` 新增 2 项：
  `tree_pagination_is_opt_in_direct_children_and_cursor_bound` 覆盖旧响应无新字段、
  limit 1/2/3/500 拼页与 legacy 完全一致、Unicode/空格/重名、`/a/` 与 `a`
  归一、目录切换/sibling/root 拒绝、cursor without limit/limit 0/501/depth=2/99/
  非法 cursor 400、legacy depth=2 仍工作、missing prefix 空末页；
  `tree_pagination_rejects_old_snapshot_cursor_and_pin` 覆盖 A→B 新代后旧 cursor
  与旧 snapshot pin 均 409 `snapshot_mismatch`、已加载 A 快照仍可用旧 cursor、
  B 分页读取新内容。

## 路径前缀 Quick Open 有界 Top-K（#60）

- 范围仅限库内查询：在既有不可变 `PathDirectoryIndex` 内增加一份按完整
  规范化路径升序排列的 `path_order: Vec<i64>`（只含非空路径，id 仅作同路径
  的确定性 tie-break），随每个不可变 snapshot 构建一次并放入共享
  `Arc<SnapshotData>`；`PathPrefixWork` 是诊断计数，不修改 SQLite schema /
  `INDEX_FORMAT` / 清单，不新增数据库、HTTP/API/CLI/UI、缓存或后台任务。
- #74 HTTP 续页：`GET /api/v1/files/prefix` 复用本索引，新增
  `PathDirectoryIndex::query_path_prefix_after(prefix, after, limit, files)` /
  `Searcher::file_path_prefix_page(prefix, limit, after)`；首屏 lower bound、
  续页 `upper_bound(last_path)` keyset seek，游标绑定 snapshot/prefix/last_path，
  `work` 报路径访问量与 `metadata_rows_read=0`；旧 `/api/v1/files` 不变
  （详见 `docs/api-v1.md` 8.1）。
- API：`PathDirectoryIndex::query_path_prefix(prefix, limit, files)` 与
  `Searcher::file_path_prefix_top_k(prefix, limit)`；默认
  `DEFAULT_PATH_PREFIX_LIMIT=20`，硬上限 `MAX_PATH_PREFIX_LIMIT=100`，
  非法 limit（0 或 >100）或超过 4096 字节的 prefix 在 `Searcher` 层返回错误。
  返回 `PathPrefixPage { prefix, limit, entries, truncated, work }`；
  `entries` 含 `file_id/path/lang/size/mtime`；不提供分页 cursor/total count，
  当且仅当至少还有一个匹配路径时 `truncated=true`（一次 lookahead）。
- 匹配与排序语义：对规范化工作区完整文件路径做原始、大小写敏感的
  `path.starts_with(prefix)` 前缀匹配（空 prefix 匹配全部路径），按完整路径
  升序（Rust `String` 顺序，即 UTF-8 字节字典序；路径唯一）取前 `limit` 个。
  它是**字节前缀**而非路径段边界：`a` 也会匹配 `ab`，`project/src` 也会匹配
  `project/src2/other.c`；`prefix` 恰好等于某文件路径时也包含共享该字节前缀
  的更长路径。与 `/api/v1/tree` 直接孩子查询（按目录段对齐）不同，这里按
  完整路径字节前缀匹配；大小写精确（`Project` 不匹配 `project/`）、Unicode
  原样按字节比较；不同目录的重复 basename 是不同完整路径，各自按完整路径
  排序出现。
- 明确未覆盖：本切片不提供 basename-only 查询（`dup.c`、`文件.c` 不会匹配
  `a/dup.c`，返回空）、substring/suffix 查询（`src/dup.c`、`deep/z.c` 不
  匹配）、按路径段/目录递归的 tree 查询、symbol 搜索、fuzzy/autocomplete/
  热度排序、HTTP/API/UI 暴露或新磁盘索引。调用方要搜索 basename/substring
  需另开票设计，不能把本接口当 autocomplete 使用。
- 访问量：`PathPrefixWork { algorithm="sorted_path_prefix_binary_search",
  binary_search_probes, sequential_paths_checked, paths_accessed,
  entries_returned }`。先用二分查找第一个 `path >= prefix` 的 lower bound
  （最多 `ceil(log2(F + 1))` 次路径访问，F 为 snapshot 文件数；例如 F=1,024
  时左端查询最多 11 次探测，而非 10），随后顺序检查至多 `limit + 1` 条路径
  （当页条目 + 截断 lookahead/首个非匹配终止）。因此查询访问量为
  `O(log F + limit)`，不扫描或排序无关路径；`paths_accessed` 是路径访问次数，
  不含字符串比较的字节成本或 `HashMap` 内部探测。索引构建期对 `path_order`
  排序为 `O(F log F)` 一次，估算堆字节包含该 vector 容量。
- 不可变代隔离：每次增量重建（含改名/删除）生成新 generation 的新 snapshot
  和新的 `path_order`；已加载的旧 snapshot / retained generation 保留旧
  `path_order` 与旧 `FileMeta`，不受新代改名影响；回滚 `CURRENT` 重新打开即
  恢复旧代路径。测试同样覆盖了真实 `build_index` 增量改名及旧/新代隔离。

### #60 测试与实测

`crates/xref-index/tests/tree_index.rs` 在 #60 交付时共 9 项，其中新增 2 项覆盖本切片：

- `path_prefix_top_k_100k_matches_oracle_with_duplicates_unicode_and_bounded_work`：
  确定性合成 10,000 / 100,000 路径（含重复 basename `dup.c` / `文件.c`、
  Unicode `中文/文件.c` / `😀`、大小写 `Project` 与 `project/`、相似前缀
  `project/src` 与 `project/src2`、目标嵌套路径及约 10 万条无关目录路径），
  对所有 17 个 prefix × `limit=1/7/20/100` 用**独立排序 oracle**（直接遍历
  全量 `HashMap`，过滤 `starts_with` 后按完整路径排序取前 K，不调用索引）逐
  字段核对 `entries`、`truncated` 与访问量上界。断言 10k vs 100k 同 prefix/
  limit 的 `sequential_paths_checked` 完全相等，且 100k 的二分探测与总路径
  访问量不超过 10k 的对应值 + 4（10 倍无关路径只多 O(log N)）；同时验证
  `binary_search_probes <= ceil(log2(F+1))`、
  `sequential_paths_checked <= limit+1`、
  `paths_accessed == probes + sequential`。本地 debug 运行诊断：
  `10k build_ms=87.539, 100k build_ms=1054.382, max_probes=17,
  max_paths_accessed=118`（max_paths_accessed 来自 `limit=100` 的查询；build_ms
  仅为本机 debug 单次观测，不是 release benchmark）。显式 spot check：
  `a` 命中 `ab/file.c`、`project/src` 命中 `project/src2/other.c`，
  `Project` 只命中 `Project/case.c`，Unicode 前缀完整；basename-only
  `dup.c`/`文件.c` 与
  substring/suffix `src/dup.c`/`deep/z.c` 均返回空且 `truncated=false`。
- `path_prefix_top_k_incremental_rename_isolates_old_pinned_snapshot`：真实索引
  `a/old.c → a/new.c`、`中文/旧名.c → 中文/新名.c` 增量重建发布新 generation；
  新 Searcher 返回新路径，已加载旧 Searcher 与回滚 `CURRENT` 后重新打开仍返回
  旧路径且看不到新路径；每个前缀/limit 都用 `store().all_files()` 上的独立
  排序 oracle 对拍；覆盖默认 limit=20、limit=1 截断、0/101 与 4097 字节
  prefix 的错误、basename-only 查询为空。

可复现命令：
`cargo test -p xref-index --test tree_index path_prefix_top_k -- --nocapture`。
限制：100k 是合成内存路径索引测试，未做 1M/AOSP 或 release 延迟对比；只覆盖
库内原始路径前缀，不覆盖 basename-only/substring/symbol/目录递归/HTTP/UI。

## 精确 basename Top-K（#86）

- 范围仅限 `xref-index` 库内：外部公开入口为
  `Searcher::file_basename_top_k(basename, Option<usize>) -> Result<BasenameTopKPage>`
  （#89 review hardening 后，同代元数据低层 helper
  `PathDirectoryIndex::query_basename_top_k(basename, limit, files) -> Result<(Vec<BasenameEntry>, bool, BasenameTopKWork)>`
  收窄为 `pub(crate)`，仅 crate 内 Searcher 与模块单测使用；仓外无法混传
  快照元数据，公开行为仍由 Searcher 入口提供）；
  返回 `BasenameTopKPage { basename, limit, entries, truncated, work }`、
  `BasenameEntry { file_id, path, lang, size, mtime }`、`BasenameTopKWork`；默认
  `DEFAULT_BASENAME_LIMIT=20`、硬上限 `MAX_BASENAME_LIMIT=100`，非法 limit
  （0 或 >100）在低层索引与 `Searcher` 均返回错误，不 clamp。**不提供 total、
  不提供 cursor/续页**，不做 substring/full-path prefix 扩展、fuzzy、symbol、
  HTTP/CLI/Web/MCP，也不修改现有 `file_path_prefix_top_k` /
  `file_path_prefix_page` 行为。
- **选型 A：新增按完整路径字节序排序的 basename 索引**。不把现有
  `IncludePathIndex::basename`（`store.rs`，按 file id 升序、供 include 解析使用）
  当作 Top-K 顺序；它保持原行为不变。`PathDirectoryIndex` 在 snapshot 加载时
  额外构建 `basename_order: HashMap<String, Vec<i64>>`：键为规范化路径最后
  一个 `/` 后的精确 basename，每个 bucket 的 id 按完整规范化路径升序排序
  （Rust `String` 顺序 = UTF-8 字节字典序；路径唯一时 id 仅作 tie-break）。
  查询 1 次 hash bucket 定位 + 最多 `K+1` 个候选读取（前 K 条 + 1 条只用于
  `truncated` 判断的 lookahead），查询期 `path_comparisons=0`，不扫描/排序
  整个 bucket 或快照文件表，不与同名文件数量（超过 K+1 后）或无关文件数
  线性相关。
- **构建与驻留开销**：每个不可变 snapshot 构建一次并放入共享 `Arc<SnapshotData>`；
  构建为所有非空路径插入一次 bucket（O(F) 次 id 链接）并对每个同名 bucket
  按完整路径排序（总比较 `O(Σ n_b log n_b) ≤ O(F log F)`，F 为文件数）；驻留
  额外保存每文件一个 `i64` 链接（共 F 个）、每个不同 basename 一个 key
  `String`、bucket `Vec` 与 HashMap 表开销。`DirectoryIndexStats` 新增
  `basename_keys`（不同 basename 数）、`basename_file_links`（总链接数 = F）、
  `basename_estimated_heap_bytes`（HashMap 表估算 + key 容量 + id vector 容量），
  且 `estimated_heap_bytes` 现在包含该 basename 索引开销（原 #38/#60 表为加入
  basename 索引前的历史观测；#86 新诊断见下）。不修改 SQLite schema、
  `INDEX_FORMAT`、持久化文件或后台任务。
- **精确字面匹配与校验**：查询是完整 final path segment 的精确字面 bucket
  查找：大小写敏感；不做 Unicode 归一化（组合 `café.c` 与分解
  `cafe\u{0301}.c` 是两个不同 basename）；不解释 `%`/`_`/`*` 通配符（均为
  普通字符）。拒绝空串、NUL、含路径分隔符（规范化路径使用 `/`；`\` 同样按
  路径分隔符拒绝，与既有路径输入把 `\` 归一为 `/` 的分隔符口径一致）、超过
  `MAX_BASENAME_BYTES=4096` 字节的查询；错误为 library `anyhow` 错误（没有
  HTTP 映射）。匹配结果按完整规范化路径升序（UTF-8 字节字典序），跨目录
  同名文件全部保留、不重排、不去重；旧代/新代只读各自不可变路径表，rename
  后旧已加载 snapshot 与回滚 generation 仍返回旧路径。
- **诊断计数** `BasenameTopKWork { algorithm="sorted_basename_bucket_lookup",
  bucket_lookups, candidate_entries_accessed, path_comparisons,
  entries_returned }`：`bucket_lookups` 每次查询恒为 1（无命中 bucket 也做
  一次精确定位）；`candidate_entries_accessed` 恰为 `min(同名总数, limit+1)`
  （无命中 0），证明候选读取有界且与同名数量（超过 K+1 后）无关；
  `path_comparisons` 查询期恒为 0（排序在 snapshot 构建期完成）；
  `entries_returned = entries.len()`；`truncated` 当且仅当同名总数 > K
  （由第 K+1 条 lookahead 决定，不返回总数）。
- **测试**（#86 原新增 3 项；#89 review hardening 后低层 10k/100k 合成计数测试位于 `crates/xref-index/src/tree_index.rs` 的 `tree_index::tests` 模块单测，Searcher/隔离测试保留在 `crates/xref-index/tests/tree_index.rs`）：
  - `tree_index::tests::basename_top_k_100k_matches_oracle_with_special_names_and_bounded_work`（模块单测）：
    确定性构造 10,000 / 100,000 路径语料（无 RNG，等价固定种子；HashMap
    遍历顺序不影响排序结果；故意按完整路径反序分配 file id，
    使旧 id 序与路径序不同；含 2048 同名 `heavy.c`、13 同名 `rare.c`、7/8
    边界 `seven.c`/`eight.c`、100/101 边界 `hundred.c`/`over100.c`、单条
    `single.c`、大小写 `Dir/Case.c` vs `dir/case.c`、组合/分解 Unicode
    `café.c`/`cafe\u{0301}.c`、空格、字面 `%`/`_`/`*`、根目录与嵌套同名
    `root.c`、无命中与通配形查询），coarse oracle 直接遍历全量 `HashMap`
    过滤 exact basename 后按完整路径/ id 排序取前 K，对所有 basename ×
    limit=1/7/20/100 逐项核对 `entries`/`truncated`/counters；断言
    10k/100k 的同查询 work 完全相等（无关路径 10 倍不改变访问），
    `heavy.c` 与 `rare.c` 在 K=7 时均只访问 8 条、K=20 时分别访问 21/13 条，
    `heavy.c` 前两条路径升序但 id 降序（证明不是旧 id 序），`Case`/Unicode
    组合分解/空格/`%`/`_`/`*` 精确结果与 oracle 一致；同时验证低层
    `PathDirectoryIndex::query_basename_top_k` 对 limit 0/101、空串/`/`/`\`/NUL/
    超长查询同样返回错误；`docs` 另含 compile_fail doctest 锁定低层 helper 在
    仓外不可调用（`cargo test -p xref-index --doc` 2 passed）；统计
    `basename_file_links=F`、`basename_keys`/heap 随 10k→100k 增长；本地
    debug 诊断（`build_ms` 随运行波动，仅单次观测）：10k `keys=7728 links=10000
    basename_heap=1037782 total_heap=2247843`，100k `keys=97728 links=100000
    basename_heap=9645030 total_heap=18213577`，`max_candidate_accessed=101`
    （build_ms 约 10k ~0.1s / 100k ~1.2s 的本机 debug 观测，不是 release
    benchmark 或 AOSP 生产结论）。
  - `basename_top_k_searcher_validates_query_and_matches_snapshot_oracle`：
    真实临时索引（同名异目录 `a/dup.c`/`b/dup.c`、大小写 `a/file.c`/`b/File.c`、
    组合/分解 Unicode `u1/café.c`/`u2/cafe\u{0301}.c`、空格 `a/space name.c`、
    字面 `%`/`_` `a/100%_literal.c`/`a/a_b.c`/`a/axb.c`、根文件）用
    `store().all_files()` oracle 对拍 default/1/2/20/100 limit；验证默认 20、
    `truncated`/`K+1`、大小写与组合/分解 Unicode 各自只命中字面相同 basename
    （`cafe.c` 无命中）、逐项 work；拒绝 limit 0/101、空串、`/`、`\`、NUL、
    4097 字节，4096 字节合法返回空；basename-only 查询不把 `dup%`/`d_p.c`
    当作通配符。
  - `basename_top_k_incremental_rename_isolates_old_pinned_snapshot`：真实
    `a/dup.c→z/dup.c`、`a/rename.c→a/renamed.c`、`中文/旧名.c→中文/新名.c`
    增量重建 gen B；新代返回新路径/新 basename，旧已加载 Searcher 仍返回旧
    路径（`a/dup.c`/`旧名.c`/`rename.c`）且看不到新 basename，回滚 CURRENT
    到 A 并重开后恢复旧结果；每处均与各自 snapshot metadata oracle 对拍。
  复现：`cargo test -p xref-index --lib tree_index::tests::basename_top_k_100k -- --nocapture`（低层模块单测）与
  `cargo test -p xref-index --test tree_index basename -- --nocapture`（Searcher/隔离集成测试）。
- #86 review hardening：低层 `query_basename_top_k` 收窄为 `pub(crate)`；访问循环设
  独立 `max_candidates = limit + 1` 上限（不依赖 `entries.push` 成功才停止），
  元数据缺失立即返回错误，不跳过继续扫 bucket；低层元数据缺失/部分元数据单测
  验证候选访问不越界（`tree_index::tests::basename_low_level_helpers_reject_missing_metadata_and_cap_access`）。
- 明确未覆盖：不提供 total/续页/HTTP/CLI/Web/MCP、粗模糊/大小写不敏感/
  Unicode 归一化匹配、符号/目录递归/自动补全、新磁盘索引或 1M/AOSP release
  性能或 SLO 声明。
- #89 后 `DirectoryIndexStats.estimated_heap_bytes` 额外包含有序 basename 键
  序列的估算，`basename_estimated_heap_bytes` 仍只统计 HashMap bucket；新增
  `basename_sorted_keys_estimated_heap_bytes` 单列有序键开销。上面的 #86
  `total_heap` 诊断数值记录的是 #89 加入有序键前的观测（当前值见 #89 节）。

## basename 前缀 Top-K（#89）

- **范围**：仅 `xref-index` 只读固定快照库接口，不改 #86 精确 basename、
  #60/#74 完整路径前缀或 substring 语义；不做 HTTP/Web/CLI/MCP、自动补全、
  模糊/substring、符号、跨项目或 AOSP 性能承诺，不新增持久化格式/SQLite
  schema/INDEX_FORMAT/磁盘文件。
- **API**：外部公开入口为
  `Searcher::file_basename_prefix_top_k(snapshot_id, prefix, Option<usize>) -> Result<BasenamePrefixTopKPage, BasenamePrefixQueryError>`；
  同代元数据低层 helper
  `PathDirectoryIndex::query_basename_prefix_top_k(prefix, limit, files) -> Result<(Vec<BasenameEntry>, bool, BasenamePrefixTopKWork), BasenamePrefixQueryError>`
  为 `pub(crate)`（仅 crate 内 Searcher 与模块单测可用；`PathDirectoryIndex`
  公共文档含两条 `compile_fail` doctest，仓外无法调用低层 helper 混传快照
  元数据）。
  返回 `BasenamePrefixTopKPage { snapshot_id, prefix, limit, entries, truncated, work }`，
  `entries` 复用现有 `BasenameEntry { file_id, path, lang, size, mtime }`；默认
  `DEFAULT_BASENAME_LIMIT=20`、硬上限 `MAX_BASENAME_LIMIT=100`、查询上限
  `MAX_BASENAME_BYTES=4096`。`Searcher` 方法要求显式 `snapshot_id` pin：与已加载
  searcher 的快照不一致返回类型化
  `BasenamePrefixQueryError::SnapshotMismatch { requested, loaded }`，不打开或
  回落 CURRENT/其他代；`limit` 非法返回 `InvalidLimit { limit, max }`，前缀非法
  返回 `InvalidPrefix { message }`，均不 clamp；crate 内低层防御性元数据缺失
  返回 `MissingMetadata { file_id }`（Searcher 正常路径不产生）。page 返回实际
  loaded snapshot `snapshot_id`；**不提供 total/cursor/续页**。
- **有序键索引**：在 `PathDirectoryIndex::from_files`（每个不可变 snapshot
  构建一次并共享给精确/前缀查询）中，除 #86 的 `basename_order: HashMap<String, Vec<i64>>`
  预排序 bucket 外，额外构建 `basename_sorted_keys: Vec<String>`（distinct
  basename 键按 Rust `String`/UTF-8 字节序升序）。前缀查询先在
  `basename_sorted_keys` 上二分 lower bound 到第一个 `key >= prefix`，再顺序
  迭代从该位置开始且 `key.starts_with(prefix)` 的键；每个键的 bucket 直接复用
  #86 已按完整路径字节序排好的 `Vec<i64>`，**不复制路径**、不重新排序、不为
  常见前缀收集全部命中后再筛选。
- **匹配与排序语义**：前缀按字节字面匹配规范化路径的最后一层 basename：
  大小写敏感、不 trim、不做 Unicode 归一化（NFC/NFD 保持不同字节），`%`、
  `_`、`*` 是普通字符（不解释为通配符）；前缀只匹配末级文件名，不匹配父目录
  名（例如存在 `srcdir/child.c` 时查询 `srcdir` 不会返回它，只返回 basename
  以 `srcdir` 开头的文件）。结果先按 basename UTF-8 字节升序，再按完整规范化
  路径字节序升序；同名不同完整路径各占一行。校验与 #86 共用同一判据：空串、
  含 `/` 或 `\`、含 NUL、超过 4096 字节的前缀，以及 limit `0`/`>100` 均拒绝
  （不 trim、不 clamp；`limit=1..=100` 合法）。仅取前 K 行 + 1 行 lookahead
  决定 `truncated`（恰好 K 行不截断，`truncated` 当且仅当还有第 K+1 个匹配
  行）。
- **独立工作计数** `BasenamePrefixTopKWork { algorithm="sorted_basename_prefix_binary_search",
  key_lower_bound_probes, matching_keys_visited, candidate_entries_accessed,
  path_comparisons, entries_returned }`：`key_lower_bound_probes` 是定位下界
  时对有序键序列的二分探测次数（至多 `ceil(log2(keys + 1))`，无命中也有定位
  探测）；`matching_keys_visited` 是定位后顺序迭代的真正匹配键数（每个匹配键
  至少一行，因此 `<= candidate_entries_accessed <= limit+1`）；
  `candidate_entries_accessed` 是顺序读取的候选行数（正常同代快照恰为
  `min(匹配行总数, limit+1)`，包含唯一一次 K+1 lookahead）；`path_comparisons`
  查询期恒为 0（路径排序在 snapshot 构建期完成）；`entries_returned =
  entries.len()`。查询有独立防线：`candidate_entries_accessed` 到 `K+1` 时
  **无条件停止**（不依赖 `entries.push` 成功），元数据缺失立即报错而不跳过
  继续扫描（因此异常/缺失输入也不会线性遍历 bucket）。查询只做 O(log keys + K)
  定位/候选工作，不扫描全仓、不随无关文件或剩余命中线性增长。
- **构建/驻留开销**：每个 snapshot 构建一次；新增有序键序列保存 distinct
  basename 的克隆 `String`（仅键，不复制任何完整路径），构造和排序成本
  `O(K log K)`（K 为 distinct basename 数）；`DirectoryIndexStats` 新增
  `basename_sorted_keys_estimated_heap_bytes`（`Vec<String>` 容量估算 +
  克隆键 `String` 容量），并计入 `estimated_heap_bytes`；原有 `basename_keys`、
  `basename_file_links`、`basename_estimated_heap_bytes`（HashMap bucket）
  保留。所有这些是**内存估算**，不是 RSS、查询延迟或 SLO 实测。不修改
  SQLite schema/INDEX_FORMAT/持久化文件或后台任务。
- **快照隔离与错 pin**：只读各自不可变 snapshot 的 `files`/路径表，不读工作树
  或 CURRENT；已加载 A/B searcher 各自保留旧/新路径表，回滚 CURRENT 重开恢复
  旧结果；错 pin 返回类型化 `SnapshotMismatch`（含 requested/loaded），不回退
  到 CURRENT 或另一代。
- **测试**（`crates/xref-index/src/tree_index.rs` 模块单测 3 项 + compile_fail doctest 2 项；`crates/xref-index/tests/tree_index.rs` 集成测试 14 项；低层 10k/100k 合成测试已移至模块单测，集成测试仅走公开 Searcher）：
  - `tree_index::tests::basename_prefix_top_k_100k_matches_oracle_with_common_prefix_and_bounded_work`（模块单测）：
    确定性构造 10,000 / 100,000 路径语料（无 RNG；filler 为唯一无关 basename
    `fNNNNNN.c`；目标含单一大同名桶 `sched_heavy.c` 512 行、极常见前缀
    `sched_common_` 下 512 个 key × 2 路径 = 1024 行、边界 `b7.c` 7 行 /
    `b8.c` 8 行、大小写 `Case.c`/`case.c`/`caseExtra.c`、NFC/NFD
    `café.c`/`cafe\u{0301}.c`、中文 `中文.c` 与首空格 `" 中文 文件.c"`、首尾
    空格 `trailing.c`/`"trailing.c "`、字面 `100%_literal.c`/`a_b.c`/`axb.c`/
    `star*.c`/`starX.c`、父目录负例 `srcdir/child.c` + `other/srcdir_file.c`），
    对 18 个 prefix × limit 1/7/20/100 与全量 `starts_with` + 排序 oracle
    逐项核对 `entries`（顺序/元数据）/`truncated`/counters；断言 10k/100k 的
    `candidate_entries_accessed` 与 `matching_keys_visited` 完全相等且
    `<= limit+1`、`key_lower_bound_probes` 仅 <= 10k+4 且不超过
    `ceil(log2(keys+1))`；spot check `sched_common_` K=7/20/100 分别访问
    8/21/101 行、4/11/51 个匹配键（远小于 1024 行/512 键），`sched_heavy`
    仅 1 个 key、K+1 行、路径升序且 id 反序证明按完整路径而非 id 排序；
    `b7` 恰 K 不截断、`b8` K+1 截断；NFC/NFD、字面 `*`、父目录负例精确；
    低层无效 limit/前缀返回 typed 错误；统计 heap 随 10k→100k 增长且包含在
    total 中。本机 debug 单次观测（仅记录，非 RSS/延迟 SLO）：`10k
    build_ms=95.066 keys=8964 sorted_keys_heap=300923 total_heap=2605518 |
    100k build_ms=1214.129 keys=98964 sorted_keys_heap=3270923
    total_heap=21344644 | max_candidate_accessed=101 max_matching_keys=51
    max_key_probes_10k=14 max_key_probes_100k=17`（build_ms 随机器/运行波动）。
  - `tree_index::tests::basename_low_level_helpers_reject_missing_metadata_and_cap_access`（模块单测）：
    用 64 行同名 bucket 验证空/部分元数据下低层 exact/prefix helper 缺失即错误、
    不跳过扫描；部分有效元数据 K=1 时 prefix/exact 均只访问 2 个候选（`K+1`），
    证明访问上界不依赖 push 成功。
  - `basename_prefix_top_k_searcher_validates_query_and_typed_snapshot_pin`：
    真实临时索引（同名异目录 `a/dup.c`/`b/dup.c`/`a/dup_extra.c`、大小写
    `Dup_extra.c`/`File.c`/`file.c`、NFC/NFD、空格、字面 `%`/`_`、父目录
    `srcdir/child.c` + `other/srcdir_file.c` 等）用 `store().all_files()`
    oracle 对拍 default/1/2/3/100；扫描 `entries` 元数据/顺序与 work；拒绝
    limit 0/101、空串、`/`、`\`、NUL、4097 字节（4096 字节合法返回空）；
    错/空 pin 返回 typed `SnapshotMismatch { requested, loaded }`，不回落。
  - `basename_prefix_top_k_real_git_incremental_rename_isolates_snapshots_and_pins`：
    真实 Git 临时仓提交 A、rename `a/rename_me.c→a/renamed.c`、`a/dup.c→z/dup.c`、
    `中文/旧名.c→中文/新名.c` 并新增 `a/rename_extra.c` 提交 B 后真实
    `build_index` 增量发布；旧/新 `Searcher::open_generation` 与 CURRENT B
    各自对拍 snapshot oracle，A 只见旧路径、B 只见新路径；工作树脏文件/重建
    旧路径不可见；A/B/CURRENT 交叉错 pin 返回 typed `SnapshotMismatch`；
    回滚 CURRENT 到 A 重开恢复旧结果并拒绝 pin B。
  复现：
  - `cargo test -p xref-index --test tree_index`（集成测试 **14 passed**）
  - `cargo test -p xref-index --lib tree_index::tests -- --nocapture`（模块单测 **3 passed**，含 #86/#89 低层 10k/100k 计数与元数据防线）
  - `cargo test -p xref-index --doc`（**2 compile_fail passed**：仓外无法调用低层 exact/prefix helper）
  - `cargo test -p xref-index --test tree_index basename_prefix -- --nocapture`（Searcher/真实 Git 集成 2 项）
- #89 review hardening：低层 exact/prefix helper 均收窄 `pub(crate)`，仓外公开面
  只保留带显式 pin 的 `Searcher` 方法；两条低层循环均加无条件 `K+1` 候选上限并
  对缺失元数据报错（不跳过/不线性补扫）；`compile_fail` doctest 与模块单测覆盖
  仓外不可混用与部分/缺失元数据边界；正常排序/存储/检索语义与 #86/#60/#74 行为
  不变。
- 明确未覆盖：不提供 total/续页/HTTP/Web/CLI/MCP、自动补全/交互、fuzzy/
  substring/符号/跨项目查询、AOSP 性能或 release 延迟/SLO 承诺；新增只读
  内存有序键序列不写任何持久化格式。

## 固定快照符号名前缀 Top-K（#102）

- **范围**：仅 `xref-index` 库内候选身份查询；不改旧 Symbol 搜索、不做
  HTTP/Web/CLI/MCP、qualified name、跳转位置选择/可导航过滤、跨项目、fuzzy/
  substring、总数或分页；不新增持久索引结构、不改 SQLite schema/INDEX_FORMAT
  或磁盘文件，不读取工作树/CURRENT。
- **公开 API**：新增 `crates/xref-index/src/symbol_prefix.rs`，公共入口只有带
  显式 snapshot pin 的
  `Searcher::symbol_name_prefix_top_k(snapshot_id, prefix, Option<usize>) -> Result<SymbolPrefixTopKPage, SymbolPrefixQueryError>`。
  返回
  `SymbolPrefixTopKPage { snapshot_id, prefix, limit, entries, truncated, work }`；
  每项 `SymbolPrefixEntry { symbol_id, name, scheme, kind, lang, container }`
  只来自该快照 `symbols` 表的可核对身份字段（`container` 为 NULL 时 `None`），
  不 join `symbol_locations`、不返回位置、不按是否有可跳转位置过滤；不同
  `symbol_id`/同名的不同身份（scheme/kind/lang/container 可不同）不合并。
  默认 K=`DEFAULT_SYMBOL_PREFIX_LIMIT=20`、硬上限
  `MAX_SYMBOL_PREFIX_LIMIT=100`；前缀最大 `MAX_SYMBOL_PREFIX_BYTES=4096` UTF-8
  字节。
  `SymbolPrefixQueryError` 区分 `SnapshotMismatch { requested, loaded }`、
  `InvalidLimit { limit, max }`、`InvalidPrefix { message }` 与 `Storage`；
  Searcher 先检查显式 pin，错/空 pin 一律 typed `SnapshotMismatch`（即使
  limit/prefix 也非法，且绝不切换 CURRENT 或读工作树），不隐藏 pin。低层
  `query_symbol_name_prefix_top_k(conn, prefix, limit)` 与
  `symbol_prefix_upper_bound` 为 `pub(crate)`；模块文档的 `compile_fail`
  doctest 锁定仓外无法调用低层 helper 绕过 pin 或混传元数据。
- **匹配、校验与总序**：对 `symbols.name` 做非空字面 UTF-8 字节前缀、
  大小写敏感 `starts_with`：不 trim、不做 Unicode 归一化（NFC/NFD 保持不同
  字节），`%`/`_`/`*`/`+` 等标点均为普通字符；空串、含 NUL、超过 4096 字节
  返回 typed `InvalidPrefix`；K 必须 `1..=100`，`0`/`101` 返回 typed
  `InvalidLimit`，绝不 clamp；4096 字节边界合法（无命中时正常空结果）。总序为
  `name` UTF-8 字节升序（BINARY collation）再同名 `symbols.id` 升序；仅取 K 行
  + 1 行 lookahead 判定 `truncated`（恰好 K 行不截断）。无 total/cursor。
- **索引范围查询（不迁移 schema）**：复用已有 `idx_symbols_name`（schema 已有
  `CREATE INDEX idx_symbols_name ON symbols(name)`），使用
  `WHERE name >= ?1 AND name < ?2 ORDER BY name ASC, id ASC LIMIT ?3`（K+1），
  不使用 `LIKE`（避免默认大小写不敏感与 `%`/`_` 通配语义）。上界由前缀最后一个
  Unicode scalar 递增（跳过 UTF-8 合法标量之间的代理区空洞）并截断后缀得到；
  末尾为 U+10FFFF 时向前进位/截断，纯 U+10FFFF 前缀无有限合法 UTF-8 上界时
  使用 `WHERE name >= ?1 ORDER BY name ASC, id ASC LIMIT ?2`（此时所有
  `>= prefix` 的合法字符串必以 `prefix` 开头）。行读取循环另有独立无条件
  `candidate_rows_accessed == limit + 1` 停止检查，不依赖行解析/push 成功，
  因此缺失/异常行也不会抬高扫描量；一次查询最多访问 K+1 个匹配身份。
  `SymbolPrefixTopKWork { algorithm="sqlite_symbols_name_range_index",
  candidate_rows_accessed, entries_returned, sqlite_vm_steps }` 报告低层访问计数
  与 SQLite 语句 `StatementStatus::VmStep`。
- **测试与实测观测**：
  - 模块单测 `crates/xref-index/src/symbol_prefix.rs` 4 项：
    `upper_bound_handles_ascii_unicode_surrogates_and_max_scalar_carry`、
    `validation_rejects_empty_nul_overlong_and_out_of_range_limits`、
    `query_plan_uses_symbols_name_index_without_scan_or_temp_sort`、
    `ten_k_to_hundred_k_unrelated_and_same_name_bucket_stay_bounded_with_index_plan`。
    查询计划实测：`EXPLAIN QUERY PLAN` 为
    `SEARCH symbols USING INDEX idx_symbols_name (name>? AND name<?)`，无
    `SCAN symbols`、无 `TEMP B-TREE`。10k→100k 两组合成语料（大量无关名字
    `noise_*` + 25 个 `zz_target_*`；以及 10k/100k 个同名 `dup` 身份桶）
    K=20 实测均 `candidate_rows_accessed=21`、`entries_returned=20`、
    `truncated=true`；SQLite VM steps 均 **243**（10k 与 100k 相同；对应
    unrelated 243/243、same-name 243/243），同名桶按 id 升序稳定，证明无
    全表扫描/全量排序、访问量不随无关名字或同名桶规模增长。该步数/内存为
    本机 debug 单测观测，不是 release 延迟 SLO。
  - 集成测试 `crates/xref-index/tests/symbol_name_prefix.rs` 2 项：
    `symbol_prefix_top_k_matches_full_literal_oracle_for_duplicates_unicode_punctuation_and_boundaries`
    （真实临时索引生成快照后以任意符号身份/缺失 location 的 orphan 扩充
    `symbols`：25 个同名异 scheme/kind/lang/container 身份、reload 同 scheme/key
    幂等更新、大小写 `alpha/Alpha/ALPHA`、NFC/NFD `café/cafe\u{0301}`、中文/
    首尾空格、字面 `%_*+`、重复/无命中/空结果、K/K+1/default20/limit24/25、
    4096 边界/4097/空/NUL/limit0/101、错/空 pin 优先与字段 oracle 全量对拍，
    orphan 无 location 仍作为身份候选返回且不伪造位置）；
    `symbol_prefix_top_k_real_git_generations_isolate_new_renamed_removed_and_pins`
    （真实 Git A/B：rename `alpha_old→alpha_new`、移除 `alpha_remove`、新增
    `alpha_added`、保留/大小写；旧 A/new B searcher 各自对拍同代 `symbols`
    oracle，旧结果不串、错 pin typed `SnapshotMismatch`、CURRENT B 拒绝 pinA、
    回滚 CURRENT 到 A 重开恢复旧结果并拒绝 pinB、脏工作树 `alpha_dirty` 两边
    均不出现，且旧 `search_symbols` 子串搜索行为不变）。
  - 回归命令与结果：
    - `cargo test -p xref-index --lib symbol_prefix::tests -- --nocapture` → **4 passed**（含上述 query plan 与 10k/100k VM steps 观测）
    - `cargo test -p xref-index --test symbol_name_prefix -- --nocapture` → **2 passed**
    - `cargo test -p xref-index --lib` → **166 passed**（全部现有 store/resolver/tree_index 单测）
    - `cargo test -p xref-index --test tree_index` → **14 passed**（#38/#60/#74/#86/#89 集成回归）
    - `cargo test -p xref-index --doc` → **3 passed**（含新增 1 条 `compile_fail`）
    - `cargo test -p xref-index --test e2e symbol_batch_boundaries_keep_ids_aligned` 与 `prototype_scope_tag_does_not_merge_into_a_file_scope_definition` → 各 **1 passed**（旧 Symbol/identity 回归）
    - `cargo test -p xref-server --test api_v1 symbols_and_refs_paginate` 与 `symbols_rejects_origin_instead_of_ignoring_it` → 各 **1 passed**（旧 `/api/v1/symbols` 回归）
- 明确未覆盖：无 HTTP/Web/MCP/remote API、qualified name、跳转位置选择、
  可导航过滤、跨项目、fuzzy/substring/大小写折叠、total/分页/游标、持久化索引
  迁移或 release 性能/SLO 承诺。

## 固定快照符号名字面子串 Top-K（#108）

- **范围**：仅 `xref-index` 库内固定快照字面子串候选身份查询；不改旧
  `/api/v1/symbols` 搜索、#102/#103 符号名前缀、排序或 #104 定位，不做
  HTTP/Web/MCP/CLI、qualified name、模糊/大小写折叠、分页/续页或跨仓；
  不改持久 schema / `INDEX_FORMAT`/磁盘文件，不读取工作树/CURRENT；**不宣称
  大库无扫描**，也不把该查询接入逐键输入建议。
- **公开 API**：新增 `crates/xref-index/src/symbol_substring.rs`，公共入口只有
  带显式 pin 的
  `Searcher::symbol_name_substring_top_k(snapshot_id, substring, Option<usize>) -> Result<SymbolSubstringTopKPage, SymbolSubstringQueryError>`。
  返回 `SymbolSubstringTopKPage { snapshot_id, substring, limit, entries, outcome, work }`；
  每项 `SymbolSubstringEntry { symbol_id, name, scheme, kind, lang, container }`
  只来自该快照 `symbols` 表身份字段（`container` SQL NULL 时 `None`），不 join
  `symbol_locations`、不返回/计算位置、不按可导航性过滤；同名不同身份不合并。
  默认 K=`DEFAULT_SYMBOL_SUBSTRING_LIMIT=20`、硬上限
  `MAX_SYMBOL_SUBSTRING_LIMIT=100`；子串最大
  `MAX_SYMBOL_SUBSTRING_BYTES=4096` UTF-8 字节；独立硬扫描预算
  `MAX_SYMBOL_SUBSTRING_SCAN_ROWS=4096` 行（与 K 和无关符号总数无关；单一
  流式 SQLite 游标 `LIMIT 4096`）。`SymbolSubstringQueryError` 区分
  `SnapshotMismatch { requested, loaded }`、`InvalidLimit { limit, max }`、
  `InvalidSubstring { message }` 与 `Storage`；Searcher 先校验显式 pin，错/空
  pin 立即 typed `SnapshotMismatch`（即使 limit/substring 同时非法，也绝不切
  CURRENT 或读工作树），再做 limit（1..=100，0/101 typed 拒绝不 clamp）与子串
  校验（空、含 NUL、>4096 字节 typed `InvalidSubstring`；4096 边界合法）。
  低层 `query_symbol_name_substring_top_k(conn, substring, limit)` 与 SQL
  常量保持 `pub(crate)`，模块 `compile_fail` doctest 锁定仓外不能绕过 pin。
- **匹配与总序**：对 `symbols.name` 用 Rust `str::contains` 做区分大小写的
  字面子串匹配；按 UTF-8 原字符串，不 trim、不折叠大小写、不做 Unicode 归一化
  （NFC/NFD 不同字节保持不同），`%`/`_`/`+`/`*` 等均为普通字符，不使用
  `LIKE`。总序为 `name` UTF-8 字节升序（BINARY）再 `symbols.id` 升序；只返回
  前 K 项与身份字段，无 total/cursor/位置。
- **三种终态明确分离（`SymbolSubstringOutcome`）**：
  - `Complete`：单一有序游标读尽（`rows.next()` 返回 None，且未读满预算）；
    `entries` 含全部匹配（≤K），可证没有更多匹配；
  - `Truncated`：流式读到第 K+1 个匹配立即停止（不继续读后续行）；`entries`
    含前 K 个（≤K），可证还有更多匹配；
  - `BudgetExhausted`：已从游标读出 4096 行仍未看到 K+1 匹配或游标耗尽；
    `entries` 为已扫描到的匹配（≤K），**是否有更多匹配未知**，是显式部分
    状态，绝不当成“查无此符号”或完整结果。读满恰好 4096 行（含总行数恰为
    4096）并在下一次 `rows.next()` 前触发预算上限时保守返回
    `BudgetExhausted`；≤4095 行时游标读尽则 `Complete`；若第 K+1 匹配恰是
    第 4096 行但仍可读出，则 `Truncated` 优先。
- **单一有界流式游标（不迁移 schema）**：现有索引只有
  `idx_symbols_name(name)`（rowid 表同名按 rowid/id 排序），因此
  `SYMBOL_SUBSTRING_SCAN_SQL`：
  `SELECT ... FROM symbols ORDER BY name ASC, id ASC LIMIT ?1`（`?1=MAX_SYMBOL_SUBSTRING_SCAN_ROWS=4096`）
  由索引自然序满足排序，计划为 `SCAN symbols USING INDEX idx_symbols_name`
  （有界顺序扫描，不宣称大库无扫描），无 `TEMP B-TREE`、无 `LIKE`/`OFFSET`/
  `COUNT(*)`/无界排序。Rust 侧 `rows.next()` **逐行流式读取**：看到第 K+1
  个匹配立即停，不读满预算再判断；因此同名组已读行不会在后续批被重复遍历。
  读取循环在调用 `rows.next()` 前另有独立无条件
  `scanned_rows < MAX_SYMBOL_SUBSTRING_SCAN_ROWS` 检查，不依赖行解析/push
  成功；`substring` 在应用层匹配，不 join 位置。
- **work 计量**：`SymbolSubstringTopKWork { algorithm =
  "sqlite_symbols_name_index_substring_cursor", scan_budget,
  scanned_rows, matches_seen, entries_returned, cursor_probes,
  sqlite_vm_steps }`。`scanned_rows` 是实际从唯一游标读出的行数（含非匹配，
  `<=4096`，与 DB 实际遍历一致）；`matches_seen` 单独报告命中行数
  （`Truncated` 时含第 K+1 lookahead 匹配，`Complete`/`BudgetExhausted` 时等于
  返回数）；`entries_returned = entries.len()`；`cursor_probes` 是执行的 SQL
  语句数（单游标固定为 1）；`sqlite_vm_steps` 是该单条语句的
  `StatementStatus::VmStep`。
- **测试与实测观测**：
  - 模块单测 `crates/xref-index/src/symbol_substring.rs` 6 项：
    `validation_rejects_empty_nul_overlong_and_out_of_range_limits`（空/NUL/
    4097 字节/limit0/101/校验顺序/4096 边界）、
    `query_plan_uses_single_symbols_name_index_cursor_without_temp_sort`
    （单游标 `SCAN symbols USING INDEX idx_symbols_name`，无 `TEMP B-TREE`）、
    `single_cursor_preserves_same_name_duplicates_across_budget_and_complete_scan`
    （255 noise + 300 个同名 `b_dup`：limit20 得 id 1000..1019/`Truncated`/
    matches21/scanned276/probes1；limit100 得 1000..1099/matches101/scanned356；
    无命中 `zzz` 扫描 555 行/`Complete`）、
    `budget_boundary_is_explicit_partial_not_complete_or_empty`（恰好 4096 行
    无命中→`BudgetExhausted` scanned4096/probes1/非 Complete/非空答案；
    4095 行→`Complete` scanned4095；预算内 1 个稀疏匹配→保留该条目但仍
    `BudgetExhausted` matches1/scanned4096）、
    `large_same_name_group_and_distinct_distribution_share_single_cursor_budget_work`
    （5,000 互异名 vs 5,000 全同名 `same_name` 无命中：两者均
    `BudgetExhausted` scanned_rows=4096 probes=1 matches=0 entries=0，且
    `sqlite_vm_steps` **完全相等 40966**（无同名隐藏重复遍历）；4091 个同名
    `same_prefix` 后接 6 个 `z_needle_*`：limit4 第 5 个匹配在第 4096 行→
    `Truncated` entries id5000..5003 matches5 scanned4096 steps40966；limit5
    五个匹配刚好在预算内但第 6 个 lookahead 在 4097 行预算外→
    `BudgetExhausted` 保留 id5000..5004/matches5/scanned4096/steps40966）、
    `ten_k_to_hundred_k_sparse_and_no_hit_scans_stay_fixed_and_bounded`。
    本机 debug 实测 10k/100k 合成语料：无命中 `"target"`（目标 25 行都在
    字典序末尾预算外）→两者均 `BudgetExhausted` scanned=4096 probes=1
    matches_seen=0 entries=0 sqlite_vm_steps=**40966**（完全相同）；稀疏
    `"sparse"`（字典序首个匹配）→两者均 `BudgetExhausted` scanned=4096
    steps=**40966** matches=1；稠密 `"noise_000"` →两者均 `Truncated`
    scanned=22 matches_seen=21 entries=20 probes=1 steps=**226**。步骤为
    本机 debug 单测观测，不是 release 延迟 SLO。
  - 集成测试 `crates/xref-index/tests/symbol_name_substring.rs` 3 项：
    `symbol_substring_top_k_matches_naive_oracle_for_literal_unicode_special_and_boundaries`
    （真实临时索引 + 注入 25 个同名异 scheme/kind/lang/container 的 `dup`、
    reload 幂等、`alpha`/`Alpha`/`ALPHA` 大小写、`middle_needle_here`/
    `tail_needle`/`needle_start`/`NoNeedle` 中间/尾部/大小写、`café`/
    `cafe\u{0301}`/`cafeteria`/中文/emoji 多字节与组合字符、`%_`/`a+b*`/`*`/
    `+`/`operator+`/首尾空格等字面特殊字符、orphan 无 location 身份仍返回、
    44 个子串 × limits None/1/2/7/20/100 全量对拍独立朴素 SQLite+filter+sort
    oracle，含 exact K/K+1/default/24/25、4096 边界、非法 limit/子串与错/空
    pin 优先）；`public_searcher_10k_100k_sparse_and_no_hit_scans_stay_fixed_and_bounded`
    （公开 `Searcher` 入口 10k/100k 同样 noisy corpus：no_hit/scanned4096/
    probes1/matches0/steps40966 两边相同，sparse steps40966，dense
    Truncated scanned22/steps226）；`symbol_substring_top_k_real_git_generations_isolate_new_renamed_removed_and_pins`
    （真实 Git A/B：`alpha_old_middle`→`alpha_new_middle`、移除
    `alpha_remove_tail`、新增 `alpha_added`、保留/大小写 `Alpha_case`；A/B
    各自对拍同代 oracle，旧 A 不串新 B、错 pin 与 CURRENT B 拒绝 pinA、
    B 发布后旧 A 仍读 A、脏工作树 `alpha_dirty_middle` 两边不出现、CURRENT
    回滚 A 重开恢复 A 结果并拒绝 pinB，且旧 `search_symbols` 行为不变）。
  - 回归命令与结果：
    - `cargo test -p xref-index --lib symbol_substring::tests -- --nocapture` → **6 passed**
    - `cargo test -p xref-index --test symbol_name_substring -- --nocapture` → **3 passed**
    - `cargo test -p xref-index --doc` → **5 passed**（含新增 `compile_fail`）
- 明确未覆盖/不宣称：不改持久 schema 或 `INDEX_FORMAT`、不使用预计算
  n-gram/子串索引、不宣称大库无扫描或 release 性能/SLO；本库切片不做
  HTTP/Web/MCP/CLI、qualified/fuzzy/大小写折叠/分页/跨仓/位置选择，也不接入
  输入建议（后续 #109 仅新增独立显式 opt-in、loopback-only、默认关闭的只读
  HTTP `GET /api/v1/symbols/name-substring` 薄转发该库查询，不改本库实现或
  语义；并顺手把 `Searcher::symbol_name_substring_top_k` rustdoc 里遗留的
  “bounded keyset cursor” 措辞修正为单条有界流式游标描述）。固定 XNU
  399,018 符号索引上的 4,096 行预算离线覆盖率基线（#111，36 个固定查询、
  独立全量 oracle 对拍与合成负对照）见
  `docs/symbol-substring-recall-baseline.md`，不改本库实现/预算。

## 固定快照单身份位置定位（#104）

相关库层切片：固定快照选定符号的持久化 details 与按 `symbol_locations.id`
有界多地点证据见 `docs/symbol-details.md`（#284）。它复用本文 #104 的冻结
内容/文件归属/坐标验证与 line-index cache 检查，不改变本文优先单 location
API、HTTP 入口或错误契约。

- **范围**：仅 `xref-index` 库内入口，解决“选中某个 `symbol_id` 后按同一快照
  定位这个精确身份”的一个位置；不做新 HTTP/Web/MCP、自动补全、候选列表或
  批量位置查询，不改旧 Symbol/refs/关系 API、SQLite schema/INDEX_FORMAT 或
  工作树/CURRENT。
- **公开 API（只带 pin）**：新增 `crates/xref-index/src/symbol_location.rs`，
  唯一公共入口为
  `Searcher::symbol_location_by_id(snapshot_id, symbol_id) -> Result<SymbolLocationResolution, SymbolLocationQueryError>`。
  `snapshot_id` 必须显式给出并先与已加载快照比较：不匹配/空 pin 返回 typed
  `SnapshotMismatch { requested, loaded }`（即使 id 未知也先报错），绝不切换
  CURRENT、不读工作树、不按同名/别名/另一个快照兜底。低层
  `query_symbol_location_by_id` 为 `pub(crate)`，模块文档的 `compile_fail`
  doctest 锁定仓外无法绕过 pin 调用低层 helper。类型/常量经
  `xref_index::symbol_location`、`xref_index::search` 与 crate root 导出。
- **Searcher 层 store/snapshot 文件身份绑定（#104 P1 统一修复）**：
  `Searcher::from_snapshot(snapshot, store)` 返回
  `Result<Searcher, SearcherBindingError>`，构造前先对
  `snapshot.sqlite_path` 与 `store.database_path()` 做 `fs::canonicalize` 并
  比对**数据库文件身份**（Windows 路径比较忽略大小写；代名只在单个索引目录内
  唯一，不能单独作为绑定依据），再校验 store 自己的 `meta.generation` 与
  snapshot generation 一致（不使用目标文件元数据/内容哈希替代快照身份）。
  **打开时锁定真实文件**：`Store::create`/`open`/`open_rw` 在打开同一时刻
  canonicalize 入参路径并保存绝对数据库路径（`database_path()`），
  `load_generation` 也在装载时 canonicalize 并保存 `snapshot.sqlite_path`；
  因此相对路径打开的 store 在调用方切换 CWD 后仍指向打开时的真实文件，不会
  在构造 `Searcher` 时被重新解析成另一索引目录的同名文件（`from_snapshot`
  校验的是打开时锁定的绝对路径，而不是重新解析后的路径）。
  typed 错误：`StorePathMismatch { snapshot_path, store_path }`（不同 SQLite
  文件，即使代名相同/`anchor.c` 内容相同）、`SnapshotMismatch { snapshot_id,
  store_generation }`（同一文件但代元数据不一致）、`MissingStoreGeneration
  { snapshot_id }`（同一文件缺少 `meta.generation`）与 `Storage { message }`
  （路径 canonicalize/meta 读取失败）。`Searcher::open`/`open_generation` 与
  `SearcherPool` 的所有读连接都经过同一校验，错配实例无法构造；保护覆盖
  #102 symbol 前缀、#86/#89 basename Top-K、#87/#90/#103 HTTP 适配、
  关系/refs 等所有复用 `Searcher` 的入口。正对照：同一数据库文件从独立读连接
  打开（含 `.../gen/./index.sqlite` 非规范化拼写）允许；不同索引目录同代名
  的 A snapshot + B store 必须 typed 拒绝。`SearcherBindingError` 经
  `xref_index::search` 与 crate root 导出。
- **结果与错误区分**：`SymbolLocationResolution` 是带穷尽分支的 typed 结果：
  - `Located { identity: SymbolIdentity { snapshot_id, symbol_id, name, scheme,
    kind, lang, container }, location: SymbolLocation, work: SymbolLocationWork }`
  - `NoReadableLocation { identity, work }`（已知身份但无本地可读位置：
    orphan/external、无 `symbol_locations` 行或全部候选行未通过归属校验）
  - 未知 `symbol_id` 是独立 typed 错误
    `SymbolLocationQueryError::UnknownSymbol { snapshot_id, symbol_id }`，与
    “已知但无位置”严格区分；另有
    `LocationLimitExceeded { snapshot_id, symbol_id, limit }`（超过 4096 行
    候选上限且尚未选出有效定义，fail-closed）与 `Storage { message }`。
- **位置选择与角色**：只按目标 `symbol_id` 的 `symbol_locations` 行（`WHERE
  l.symbol_id=?1 ORDER BY l.id ASC`）确定性选择：有效 `definition` 优先（按
  location id 升序，遇到首个有效定义即返回）；否则最低 location id 的有效
  `declaration`；否则最低 location id 的其它非空可读 `role`。返回的 `role`
  是存储原值，绝不把声明/其它 role 改写成 `definition`；`location_id` 为稳定
  存储 id。不返回完整候选列表/多定义展开。
- **坐标口径与字节权威校验（#104 P2）**：`SymbolLocation` 的 `start_byte`/
  `end_byte` 是存储真值：**0-based UTF-8 字节偏移半开区间
  `[start_byte, end_byte)`**。`line`/`col`/`end_line`/`end_col` 原样返回
  `symbol_locations` 的存储展示缓存（与 tree-sitter/SCIP `Pos` 一致：
  **1-based 行号、1-based 字节列**），不伪装成 0-based，也不换算成 UTF-16。
  以固定代 content pack 字节为权威，用只按 `\n` 换行的行首索引从
  `start_byte`/`end_byte` 推导期望的 1-based line/byte-col（CRLF 的 `\r` 留在
  上一行末，多字节字符列按 byte 计数而非 UTF-16），必须与存储行列完全一致；
  矛盾记录（例如字节在第 2 行却缓存 line=100 或把多字节后的 byte col 写成
  UTF-16 列）计入 `invalid_location_rows_skipped` 并按原优先级选下一条正常
  行，绝不能作为成功结果返回。每个文件的 line-start 索引在一次查询内只构建
  一次并复用到该文件所有候选行，不逐行重扫整文件；`work` 以
  `line_indexes_built` 与 `line_index_bytes_scanned` 报告该开销（上界为本次
  已读取候选所涉不同文件各一次全文件字节扫描，不宣称 O(1)）。Rustdoc 与文档
  逐字段标注单位。
- **已装载索引归属校验（坏行跳过、不跳假位置）**：候选行只在
  `symbol_locations` 中按 `idx_symloc_symbol` 访问目标 id，`LEFT JOIN files`
  按主键查文件。对每行验证：role 非空/无控制字符；字节偏移/line/col 为有效
  非负 u32 且 `start_byte < end_byte`、起止位于已装载字节边界；文件行存在且
  与**已装载快照** `FileMeta` 的 `path/hash/size/content_pack` 完全一致；
  `path` 是严格的规范化 repo-relative 路径（拒绝绝对路径、盘符/冒号、
  反斜杠、空段、`.`/`..`、NUL/控制字符）；manifest 有 root 时另行词法验证
  `root.join(path)` 归一到同一相对路径（不访问工作树/文件系统）；从已装载
  content pack 取字节验证 `end_byte` 不越界、char boundary、line/col 与字节
  一致。未通过的行计入 `invalid_location_rows_skipped` 并继续找下一候选；因此
  根外、坏字节/矛盾坐标记录不会被返回；跨代 snapshot/store 混配则在
  `Searcher::from_snapshot` 构造阶段已被 typed `SearcherBindingError` 拒绝。
- **SQL 查询计划与工作量**：身份探针
  `SELECT ... FROM symbols WHERE id=?1` 计划为
  `SEARCH symbols USING INTEGER PRIMARY KEY (rowid=?)`；位置候选
  `SELECT ... FROM symbol_locations l LEFT JOIN files f ON f.id=l.file_id
  WHERE l.symbol_id=?1 ORDER BY l.id ASC LIMIT ?2` 计划为
  `SEARCH l USING INDEX idx_symloc_symbol (symbol_id=?)` +
  `SEARCH f USING INTEGER PRIMARY KEY (rowid=?) LEFT-JOIN`，无 `SCAN`、无
  `TEMP B-TREE`。无确定性定义时最多读取 4096 行目标身份候选（4097 行则
  `LocationLimitExceeded`）；定义在首行即提前返回不多读。`work` 报告
  `algorithm="sqlite_symbol_locations_identity_index"`、
  `symbol_rows_accessed`（1）、`location_rows_accessed`（实际读取候选行数，
  含坏行）、`invalid_location_rows_skipped`、`line_indexes_built`、
  `line_index_bytes_scanned` 与两条语句 `StatementStatus::VmStep` 之和。
  10k→100k 大量无关 symbols+locations 实测均只访问目标 1 行身份 + 1 行位置、
  仅建 1 个文件行首索引，SQLite VM steps 均 **44**（本机 debug 观测，不是
  release SLO）。
- **测试与回归**：
  - 模块单测 `crates/xref-index/src/symbol_location.rs` **7 passed**：
    `validation_helpers_reject_absolute_traversal_control_and_mid_utf8_offsets`
    （含 CRLF+é 的 1-based 行/byte-col 推导断言）、
    `query_plan_uses_identity_primary_key_and_symbol_location_index_without_scans`、
    `ten_k_to_hundred_k_unrelated_symbols_and_locations_stay_bounded_with_index_plan`、
    `declaration_only_target_is_measured_and_selects_lowest_location_id`（30 行
    同文件复用 1 个 line index）、
    `location_scan_fails_closed_above_hard_cap`、
    `searcher_from_snapshot_requires_store_generation_binding`（P1：A/B
    snapshot+store typed `StorePathMismatch`、同数据库文件经带 `.` 的非规范化
    路径独立读连接正对照、同一文件删除 `meta.generation` 后 typed
    `MissingStoreGeneration`）、
    `crlf_multibyte_line_col_mismatch_is_skipped_and_line_index_reused`（P2：
    同文件错误 line100、多字节 UTF-16 误列、CRLF line3 正例；坏行跳过选正常
    declaration，`line_indexes_built=1` 且 `line_index_bytes_scanned` 仅为该
    文件长度一次）。10k/100k 实测 `accessed=1/1`、`vm_steps=44/44`，query plan
    见上。复现：
    `cargo test -p xref-index --lib symbol_location::tests -- --nocapture`。
  - 集成测试 `crates/xref-index/tests/symbol_location.rs` **2 passed**：
    `symbol_location_two_real_git_generations_oracle_priority_bad_rows_and_pins`
    — 真实 Git 两代 A/B：A 有 `shared_name`（`src/dual_a.c` 与 `src/dual_b.c`
    两个同名异身份）、`api_fn` 头文件声明/实现、`old_name`（`src/rename.c`）、
    `removed_name`（`src/removed.c`）、`keep_name`；B 改名 `renamed_name`/
    `src/renamed.c`、删除 `removed_name`、新增 `added_name`/`src/added.c`；
    `CURRENT` 指向 B，随后写脏工作树/未追踪 `dirty_name`。在真实已构建代
    SQLite 注入受控身份/位置：`ctrl_prio`（低 id declaration vs 高 id
    definition→definition）、`ctrl_tie`（两 definition 取低 location id）、
    `ctrl_decl`（低 id reference vs 高 id declaration→declaration 原 role）、
    `ctrl_other`（仅 reference→原 role 非 definition）、`ctrl_bad_fallback`
    （坏 definition 越界→跳过后回落 declaration）、`ctrl_all_bad`（根外
    `../outside.c` copied file、越界、缺失 file_id、line=0、é 中间字节、
    空 role 共 6 行→NoReadableLocation 且 skipped=6）、`ctrl_orphan`/
    `ctrl_empty`（NoReadableLocation）、未知 id（UnknownSymbol）；P2 增加
    `ctrl_p2_definition`（CRLF+é 文件 line2 byte-col10 正例）、
    `ctrl_p2_coords`（同文件 line100 错定义被跳过→line2 col10 declaration，
    1 个 line index 复用）、`ctrl_p2_utf16_bad`（把 é 后字节列 10 误写为
    UTF-16 列 9 的 definition 被跳过→CRLF line3 col1 declaration）；P1 在测试
    中验证同代独立读连接正对照，以及 A snapshot+B store、B snapshot+A store
    均在 `Searcher::from_snapshot` typed `StorePathMismatch` 拒绝。独立 SQLite
    oracle（直接读 manifest/content pack + `symbol_locations LEFT JOIN files`
    按 `CASE role WHEN definition 0 WHEN declaration 1 ELSE 2, id` 独立校验，
    并按 content bytes 独立验证 1-based line/byte-col 一致性）对 A/B 两代全部
    symbols 逐项对拍 identity/location 字段。另验证：旧 A searcher 在 B 发布/
    CURRENT 移动/工作树变脏后仍定位 A 旧路径；B 新代路径正确；B 上旧 A
    symbol id 不返回 A 旧身份/路径；A/B 交叉错 pin typed `SnapshotMismatch`。
    另一项 `same_generation_name_in_different_index_dirs_is_rejected_by_store_file_binding`：
    两个独立真实索引目录（各自 `anchor.c` 字节相同、B 强制为与 A 相同 generation
    名并注入 B-only `b_only_symbol` definition）——A 直接打开对 B-only id 返回
    typed `UnknownSymbol`，B 直接打开返回 `anchor.c` definition，A snapshot+B
    store 在 `Searcher::from_snapshot` 返回 typed `StorePathMismatch`（canonical
    文件路径不同，绝不返回 B 身份/坐标），B snapshot+B store 同文件为正向对照。
    复现：`cargo test -p xref-index --test symbol_location -- --nocapture`。
  - 新增 CWD 绑定集成测试 `crates/xref-index/tests/searcher_binding.rs` **1 passed**：
    `store_open_locks_canonical_database_path_before_cwd_changes` — 两个独立真实
    索引目录 `a/idx`、`b/idx` 使用同名 generation 与相同 `anchor.c`，B 注入
    B-only `b_only_symbol`；在 `b` 目录用相对路径 `idx/generations/<gen>/index.sqlite`
    打开 `Store::open`（并验证 `Store::open_rw` 与 `Store::create` 的相对路径
    同样保存 canonical 绝对 `database_path()`），随后切换 CWD 到 `a` 目录
    （同名相对路径此时指向 A DB）；用既有 B store 与 A snapshot 调用
    `Searcher::from_snapshot` → typed `StorePathMismatch`（snapshot_path 为 A
    canonical 文件、store_path 仍为 B 打开时 canonical 文件，绝不重新解析成 A、
    不返回 B 身份）；在 A 目录用相对路径独立打开 A DB + A snapshot → 正向成功
    且对 B-only id 返回 typed `UnknownSymbol`。复现：
    `cargo test -p xref-index --test searcher_binding -- --nocapture`。
  - 回归实跑：`cargo test -p xref-index --lib` **173 passed**；
    `cargo test -p xref-index --test retention` **5 passed**（修复 retention
    fixture：orphan 复制代同步更新 SQLite `meta.generation` 为
    `gen-orphan-fixture`，与 manifest 一致，保留 lease 不可登记时的原断言与
    真实错配校验）；`cargo test -p xref-index --test tree_index` **14 passed**；
    `cargo test -p xref-index --test symbol_name_prefix` **2 passed**；
    `cargo test -p xref-index --doc` **4 passed**（含新增 compile_fail 与 #89/#102）；
    `cargo test -p xref-server --test api_v1` **85 passed**（旧 Symbol/refs/
    relationships API 回归）；`cargo check --workspace`、`cargo fmt --all -- --check`
    通过。
- **明确未覆盖**：无 HTTP/Web/MCP/CLI 消费者、无自动补全、无完整候选列表/
  多定义展开、无批量位置查询、无位置来源 origin 合并/选择参数、无持久化 schema/
  INDEX_FORMAT 变更、无 release 延迟/SLO 承诺。

## 固定快照 qualified symbol 全限定精确 Top-K（#118）

- **仅 library**：新增 `crates/xref-index/src/symbol_qualified.rs`，公开入口
  `Searcher::symbol_name_qualified_top_k(snapshot_id, container, name, limit)`；
  低层 `pub(crate) query_symbol_name_qualified_top_k` 仅 crate 内可见（模块 doc
  含 compile_fail doctest），不新增/改生产 HTTP/Web/CLI、前缀、位置、跨项目
  或 schema/`INDEX_FORMAT`。
- **两个独立入参**：`container` 必填且与符号名分离；不做 `::`/`.` 文本拆分、
  不猜分类、不 trim/大小写折叠/Unicode 归一化；空/含 NUL/>4096 bytes container
  返回 typed `InvalidContainer`，绝不回退全仓/仅按 name 查询；name 空/NUL/>4096
  返回 typed `InvalidSymbolName`；limit 默认 20、上限 100、不 clamp；错 pin 在
  limit/container/name 校验前 typed `SnapshotMismatch`，不回退 CURRENT。
- **精确匹配与缺失元数据**：仅匹配 `symbols.name` 与 `symbols.container` 都
  原样相等的行（保留同名/同容器不同 symbol_id，排序为 `symbol_id ASC`，K+1
  lookahead 判 `Truncated`；恰好 K 为 `Complete`）。`container IS NULL` 或空串的
  行从不匹配/猜成 unqualified 回退；若无精确匹配但同名组出现这类行，显式返回
  `SymbolQualifiedOutcome::MissingQualificationMetadata`（entries 空、work
  `unqualified_container_rows > 0`），不当成静默无匹配；若同时有精确匹配，仍
  返回匹配并在 work 报告跳过的 `unqualified_container_rows`。未支持/不填充
  container 的语种/来源行因此有明确行为而不是 silent no-match。
- **有界读取（现有索引，无 schema/format 变更）**：当前仅有
  `idx_symbols_name(name)`，没有 `(name, container)` 复合索引；查询使用
  `SEARCH symbols USING INDEX idx_symbols_name (name=?)` 等值查找 + 单个有序
  流式 cursor（`ORDER BY name ASC, id ASC`，无临时 B-tree），在应用层按精确
  container 过滤，最多读取 `MAX_SYMBOL_QUALIFIED_SCAN_ROWS = 4096` 个同名行，
  无关 name 完全不访问。work 记录 `scan_budget/scanned_rows/matches_seen/
  unqualified_container_rows/entries_returned/cursor_probes/sqlite_vm_steps`。
  同名高重复组超过 4096 行时返回显式 `BudgetExhausted`（partial，不得当
  complete/no-match）；若未来要求任意大同名组下严格 K+1 有界，需要正式 schema/
  format 增加复合索引（如 `(name, container)`/`(container, name)`），本票未改。
- **真实 Git 语料与独立 oracle**：`crates/xref-index/tests/symbol_qualified.rs`
  通过现有 pipeline 索引两代真实 Git Python 仓库（tree-sitter 实际填充
  `Outer.run`/`Other.run`、`Café.método`/`Cafe.método`、21 个 `Over.tick` 不同
  symbol_id、顶层 `free_symbol` container NULL 等元数据，未手工注入 container）；
  oracle 直接枚举快照 SQLite `SELECT id,name,scheme,kind,lang,container FROM
  symbols` 按已存元数据独立过滤/排序，对 A/B 两代逐项对拍 entries/顺序/outcome/
  work，覆盖相同 basename 不同容器、同容器多身份、K/K+1、大小写/Café Unicode
  原样、缺限定显式 outcome、空容器/非法输入、错 pin、CURRENT 推进 B 后旧 A
  searcher 仍隔离返回 A、B 正确返回 B、retained A 可显式打开。
- **规模/实际访问计数**：`cargo test --locked -p xref-index --lib symbol_qualified
  -- --nocapture` 6 passed（另有 compile_fail doctest 1 passed）：
  - 10,000 与 100,000 个无关符号下（各加 2,048 个同名异容器 `hot` 行 + 1 个
    `TargetContainer` 精确目标），实际 `scanned_rows=2049`、
    `matches_seen=1`、`sqlite_vm_steps=22551`，两者完全相同，证明只访问同名
    索引区间、不访问无关符号；同测试记录高重复组实际扫描行数而非仅结果数。
  - 4,200 个同名异容器行 + 末端目标触发显式 `BudgetExhausted`：
    `scanned_rows=4096`、`matches_seen=0`、空 entries（不伪造 complete）。
  - `EXPLAIN QUERY PLAN` 断言 `SEARCH symbols USING INDEX idx_symbols_name
    (name=?)`，无 `SCAN symbols`/`TEMP B-TREE`。
- **明确未覆盖**：无前缀/autocomplete、位置跳转/多定义、HTTP/Web/CLI、跨项目；
  不改正式 schema/format；不把本结果外推到 AOSP/全量服务 SLO。

## 固定快照递归后代目录 Top-K（#120）

- **仅 library**：新增 `Searcher::directory_descendant_top_k(snapshot_id, directory, limit)`；
  低层 `PathDirectoryIndex::query_descendant_directories_top_k` 保持
  `pub(crate)` 且有 compile_fail doctest；不改旧 `depth=1`/旧递归 HTTP、
  HTTP/UI/CLI、分页/光标/复杂谓词或正式 schema/`INDEX_FORMAT`。
- **输入与别名**：`directory` 使用共享规范相对路径规则
  `xref_core::path::clean_rel_path` 规范化：空串/`/`/`.`/`./` 均为根；
  首尾斜杠、重复分隔符（`a//b`）、`.`/`..`（如 `a/x/../b`）及反斜杠写法
  解析到同一规范目录并返回同一结果集；逃出根的 `..`（如 `..`、`a/../../b`）、
  NUL、超过 4096 UTF-8 字节返回 typed `InvalidDirectory`；limit 默认 20、
  上限 100、不 clamp（`InvalidLimit`）；错 pin 最先 typed `SnapshotMismatch`，
  不回退 CURRENT。
- **精确后代语义与排序**：只返回规范后代目录，不含查询目录自身与任何文件；
  以路径段边界匹配（`a/b` 只匹配 `a/b/...`，绝不混入 `a/bc`、`a/b2`、
  `a/b!x`）；按规范路径 UTF-8 字节升序稳定排序；K+1 lookahead 只证明
  `truncated`，不推断总数；缺路径、叶目录、文件路径返回 complete empty。
- **有界性（预处理与查询分开）**：`PathDirectoryIndex::from_files` 在快照加载时
  从已有 `children` 目录键一次性构建排序的 `dir_paths_sorted: Vec<String>`
  （预处理 O(D log D)，新统计字段
  `DirectoryIndexStats::directory_paths_sorted_estimated_heap_bytes` 计入
  `estimated_heap_bytes`）；查询只做一次针对 `dir/<segment-boundary>` 前缀的
  下界二分 + 最多 K+1 个顺序路径检查，不遍历/不 collect 请求子树、不查询时
  排序；二分探测可能触及无关路径，顺扫最多 K+1 次路径检查（可能多检查一次
  不匹配边界）；work 字段 `binary_search_probes`、
  `sequential_paths_checked`、`paths_accessed = probes + sequential`、
  `entries_returned` 只计查询期实际路径访问，不含预处理构建成本。旧
  `tree_with_work`/`tree_page` 的 depth=1/递归行为未改。
- **真实 Git 两代与独立 oracle**：
  `crates/xref-index/tests/directory_descendant.rs` 索引真实 Git 仓库两代，
  oracle 直接由 `git ls-tree -r --name-only -z <commit>` 枚举每个 tracked 文件
  的所有祖先目录、独立过滤/排序/K+1，与库结果逐项对拍：A/B 移动/删除/新增
  （`a/b/d` -> `a/b/e`、删 `a/bc`、加 `a/b/f/g`、新目录/Unicode/空格）、兄弟
  同前缀不混入、根/叶/缺失/文件路径、K=1/20/21 边界、别名同页、错 pin typed
  拒绝、CURRENT 推进 B 后旧 A 隔离返回 A、dirty 工作树不可见、retained A 可
  显式打开且请求不改 CURRENT/generation；旧 `tree("a/b", 1)` 直接子项不变。
- **10k/100k 深宽实测**（`cargo test --locked -p xref-index --lib
  tree_index::tests::descendant_directory -- --nocapture`，单次 WSL debug 观察，
  非 SLO；50k 文件在单个 `wide/` 目录下，其余约 5 万独立目录 + 固定 target
  子树）：
  - 10,000 files：directory nodes 5,020，sorted-dir heap 262,150 B，预处理
    `from_files` 110.408 ms；查询 `target` limit 20：entries 20、truncated、
    binary_search_probes 12、sequential_paths_checked 21、paths_accessed 33；
  - 100,000 files：directory nodes 50,020，sorted-dir heap 2,223,406 B，预处理
    `from_files` 1429.880 ms；查询 `target` limit 20：entries 20、truncated、
    binary_search_probes 16、sequential_paths_checked 21、paths_accessed 37；
  - 查询顺序访问数不随无关文件/目录数线性增长（100k 仅 +4 次二分探测），
    最坏 `sequential_paths_checked <= K+1`；`wide/` 大量文件不产生目录访问；
    deep 查询 `target/deep` 返回 16 个完整后代并 `sequential<=21`。实际
    debug 构建/查询耗时仅作预处理与查询成本分离记录，不是生产性能承诺。
- **明确未覆盖**：无 HTTP/UI/CLI、无续页/cursor/total、无跨项目/谓词过滤、
  不改旧递归 HTTP/depth=1 行为、不改正式 schema/format。

## 对拍与隔离测试

`crates/xref-index/tests/tree_index.rs`（14 项集成测试，含 #38 基础/分页 7 项、#60 2 项、#74 1 项、#86 2 项、#89 2 项；低层 #86/#89 合成 10k/100k 计数测试在 `src/tree_index.rs` 模块单测）：

- `tree_matches_naive_scan_for_unicode_case_prefix_and_duplicates`：真实小样本
  index（Unicode 目录、大小写 `Case`、相似前缀 `a`/`ab`、重复 basename
  `a/sub/dup.c`/`ab/dup.c`/`b/dup.c`、嵌套、空格目录）对朴素旧扫描在
  18 个 prefix × `depth=1/2/3/99` 上逐字段对拍；覆盖空/根、尾斜杠、文件型
  prefix 和不存在 prefix；并检查旧排序（目录在前、路径升序）。
- `directory_index_case_unicode_and_similar_prefix_match_naive_oracle`：显式
  含 `Case/File.c` 与 `case/file.c` 的跨平台合成路径对拍（避免大小写不敏感
  文件系统吞掉一侧），验证大小写精确、Unicode 和重复 basename。
- `incremental_rename_publishes_new_tree_and_keeps_old_generation_isolated`：
  `a/old.c → a/new.c` 增量重建发布新 generation，旧已加载 snapshot 的 tree
  索引仍返回 `old.c`；回滚 `CURRENT` 到旧 generation 仍返回旧目录列表。
- `small_directory_query_work_is_invariant_at_10k_and_100k_paths`：固定 5 文件的
  `project/target` 目录在 10,005 / 100,005 路径下均得到
  `directories_visited=1, child_dirs_scanned=0, child_files_scanned=5,
  entries_returned=5`，与无关路径数无关。

`crates/xref-server/tests/api_v1.rs` 保留 `tree_is_lazy_and_bounded` 并新增
`tree_keeps_contract_for_root_file_prefix_and_unicode_children` 验证 HTTP
响应：根/shallow children、文件和目录字段、深度 clamp、文件型 prefix 返回空
200、Unicode/相似前缀与 snapshot pin。

## 固定快照整文件单行字面查找（#154）

- **仅 library**：新增 `crates/xref-index/src/file_literal.rs`，公开入口
  `Searcher::file_literal_find(snapshot_id, path, needle, limit)`；低层
  `pub(crate) find_file_literal` 仅 crate 内可见（模块 doc 含 compile_fail
  doctest）。不新增 cursor/分页/total、HTTP/Web/UI/MCP、索引格式/schema/依赖，
  不改变默认 capture 行为、旧搜索或其它路由。
- **输入字面保留到底**：`snapshot_id` 必填且最先校验（错 pin typed
  `SnapshotMismatch`，不回退 `CURRENT`/工作树/`HEAD`/其它代或文件）；`path` 为
  精确 literal normalized index-relative 路径（复用共享
  `is_safe_repo_relative_path`：非空、`<=4096` UTF-8 字节、`/` 分隔、无
  NUL/control/`\`/`:`、非绝对、无 `.`/`..`/空组件；Unicode、空格、字面 `%`/`+`、
  NFC/NFD 是普通字符，不 trim/大小写折叠/Unicode 归一化/percent decode/glob/
  regex）。`needle` 为非空、大小写敏感、单行 UTF-8 literal `<=4096` 字节、无
  NUL/CR/LF（空/含 NUL/CR/LF/超 4096 → typed `InvalidNeedle`）；`limit` 默认 20、
  范围 `1..=200`、不 clamp（`InvalidLimit`）。`path` 非法 → typed `InvalidPath`。
- **目标范围与错误语义**：只按唯一 `files.path_key` 精确查找目标文件，只读取
  该文件在已加载 immutable content pack 中的 range（`content_bytes`）；不打开
  其它文件、不做全仓 scan、不执行搜索表达式。不存在或捕获时被跳过（
  `max_file_size`/前 8 KiB NUL/非 UTF-8）的文件 → typed `FileNotFound`；
  元数据存在但内容 range 不可用 → 防御性 typed `ContentMissing`。内容不是合法
  UTF-8（或预算前缀里出现非法 UTF-8）→ typed `UnsupportedEncoding`；内容前
  8 KiB 含 NUL（与捕获 binary sniff 相同）→ typed `BinaryContent`；绝不产出
  lossy 坐标。（`load_generation` 已校验 pack range，正常加载快照上 `ContentMissing`
  不可达，仅防御异常/未来状态。）
- **匹配与坐标契约**：返回每个 `content[i..i+needle.len()] == needle` 的 0-based
  raw byte start/end（half-open），按 `byte_start` 升序，允许并保留重叠匹配
  （`aa` 在 `aaa` 命中 0/1/2；`aba` 在 `ababa` 命中两个）。坐标使用既有 EOL/
  UTF-16 契约：仅 `\n` 开新行、CRLF 的 `\r` 留在前一行、裸 `\r` 是普通字符不
  换行；`line`/`character`/`end_line`/`end_character` 为 0-based half-open
  UTF-16（emoji 2 units、CJK 1 unit、NFC/NFD 原样计数）；单行 needle 保证
  `end_line == line`。不回传整行大文本，不做语义解释。
- **有界单遍扫描与三态**：使用 KMP 字节匹配器在已验证的 UTF-8 文本上单遍扫描，
  同时维护行号与 UTF-16 列，无全文件副本、无全量 line-start 表、无正则编译；
  叠加预算 `MAX_FILE_LITERAL_SCAN_BYTES = 8 MiB`（与默认 capture
  `max_file_size` 共享常量 `DEFAULT_MAX_FILE_SIZE`；binary sniff 与捕获共享
  `BINARY_SNIFF_BYTES = 8192`）。观察到第 K+1 个匹配即停并返回
  `Truncated`（entries 为前 K 个，证明更多存在但不返回总数）；扫描到 EOF 且
  至多 K 个匹配返回 `Complete`（空 entries 是已证无匹配）；命中预算上限但未到
  EOF/未证 K+1 返回 `BudgetExhausted`（空 entries 明确不是无匹配）。work 报告
  `algorithm`、`scan_budget_bytes`、`bytes_read`（目标文件实际验证的 UTF-8 前缀
  字节，预算截断多字节字符时回退到最后一个完整字符）、`bytes_scanned`（匹配器
  实际走过字节；Truncated 时止于第 K+1 个匹配末尾）、`files_read`（恒 1）、
  `files_scanned`（恒 1）、`matches_seen`（含 K+1 lookahead）、
  `entries_returned`。只访问目标文件，因此与无关文件数量无关。
- **真实 Git A/B + 独立 oracle**：`crates/xref-index/tests/file_literal.rs`
  （4 tests）通过现有 pipeline 索引真实 Git A/B 两代，期望位置完全由独立
  `git show <commit>:<path>` blob bytes 加测试内手写 byte/UTF-16 推导（不调用
  实现坐标 helper）：>5000 行且首/中/尾匹配、同一行多次/重叠、LF/CRLF/裸 CR、
  emoji/CJK/NFC/NFD 正反、空格/字面 `%+`/大小写/不 trim、4096-byte needle 边界、
  同名不同路径（`dir_a/same.txt`/`dir_b/same.txt` 及 NFC/NFD 目录实际存储路径与
  归一化别名）、无命中/空文件、K/K+1（default 20 / 1 / 200）、错误 path/needle/
  limit、错 pin 优先、A/B 内容隔离、`CURRENT` 推进 B 后旧 A 仍读 A 且新 A/B 均
  看不到未提交脏工作树与未跟踪文件、capture-skipped 二进制/非 UTF-8 文件
  `FileNotFound`。
- **8 MiB 边界/超限与损坏内容注入**：8 MiB 整文件被默认 capture，末尾 marker
  命中且 `bytes_scanned=8388608`、`Complete`；8 MiB+1 默认 capture 跳过 →
  `FileNotFound`；显式提高 `max_file_size` 捕获 8 MiB+1 后，固定 8 MiB 预算下
  prefix 命中/末尾不命中分别为 `BudgetExhausted`（entries 1 / 0，后者空不为
  无匹配），预算内 K+1 命中仍 `Truncated`。手工改写 generation pack 目标 range
  的字节（保持长度）后重开 generation：首字节 `0xFF` → `UnsupportedEncoding`；
  首字节 `0x00` → `BinaryContent`；恢复原字节后正常命中。
- **1k/10k 无关文件 work 不增长（实测观察）**：真实 repo 目标文件
  （96 bytes，3 命中）在 1 / 1,001 / 10,001 个文件三个真实 index 下查询
  `anchor_needle`：三者 entries/outcome 与 `FileLiteralWork` 完全相等
  （`files_read=1, files_scanned=1, bytes_read=96, bytes_scanned=96,
  matches_seen=3, entries_returned=3, scan_budget_bytes=8388608`），bulk 文件
  计数核实 1000/10000；同机 debug test 单次观察（非 SLO）：
  `base_build_ms=2502 base_query_us=108; 1k_build_ms=9626 1k_query_us=87;
  10k_build_ms=69968 10k_query_us=127`，4 项集成测试整体约 91 s。
- **复现**：
  ```powershell
  cargo test --locked -p xref-index --lib file_literal::tests
  cargo test --locked -p xref-index --test file_literal -- --nocapture
  cargo test --locked -p xref-index --doc
  ```
  本地结果：模块单测 10 passed（含 8 MiB 病态自重叠 needle 的 KMP 线性、
  4096-byte needle、预算切在 UTF-8 字符中间、binary sniff 8 KiB 边界）、
  integration 4 passed、doc 8 passed（含新 compile_fail）。
- **明确未覆盖**：无 cursor/分页/总数字段、无 HTTP/Web/UI/CLI/MCP；不新增索引/
  schema/依赖；不改旧搜索/捕获/文件窗口契约；不把单机 debug 观察外推为 AOSP 或
  生产 SLO。

## 100k 路径实测（合成，Linux release，单次）

机器可读归档：`docs/data/tree-index-bench.json`；由
`crates/xref-index/examples/tree_index_bench.rs` 产出：

```bash
cargo run --release -p xref-index --example tree_index_bench -- \
  --files 10000 --repeats 200 --naive-repeats 20 --out /tmp/tree-bench-10k.json
cargo run --release -p xref-index --example tree_index_bench -- \
  --files 100000 --repeats 200 --naive-repeats 20 --out /tmp/tree-bench-100k.json
```

环境：Linux release 构建，固定单次运行，未清 OS page cache；语料是确定性
合成路径（含 `dup.c` 重名 basename、`Case` 大小写段、`*_中文.c` Unicode 名），
不是 AOSP/完整索引 benchmark。`project/target` 始终只有 5 个文件。

| 指标 | 10k 路径 | 100k 路径 |
|---|---:|---:|
| `PathDirectoryIndex::from_files` 构建 | 4.752 ms | 76.948 ms |
| directory nodes / child dir links / file links | 24 / 23 / 10,000 | 204 / 203 / 100,000 |
| 估算堆字节（不含 HashMap allocator 开销的近似上界） | 876,454 B (~0.84 MiB) | 7,184,807 B (~6.85 MiB) |
| 进程 RSS before → after（`memory_stats`） | 6,217,728 → 7,766,016 B（Δ 1,548,288 B） | 38,248,448 → 51,560,448 B（Δ 13,312,000 B） |
| 小目录 query work（depth=1） | visited 1 dir / 0 dirs / 5 files / 5 entries | **完全相同**（1 / 0 / 5 / 5） |
| 朴素扫描文件数 | 10,000 | 100,000 |
| indexed p50 / p95（200 样本） | 0.000242 / 0.000264 ms | 0.000258 / 0.000276 ms |
| naive scan p50 / p95（20 样本） | 0.398 / 0.462 ms | 15.912 / 17.699 ms |

RSS Δ 是进程物理内存前后快照，受 allocator/其他运行时影响，仅作为建索引成本
观测；表中 `estimated_heap_bytes` 是 #38/#60 时期（加入 #86 basename 索引前）
代码内对目录索引自身字符串/vector 容量的估算，不含 `HashMap` 分配的额外
bucket 对齐开销；`docs/data/tree-index-bench.json` 也是该历史归档。加入 #86
后 `estimated_heap_bytes` 为包含 sorted basename 索引的总估算（basename 部分
由 `basename_estimated_heap_bytes` 单列，见上文 #86 节）。两者都随路径数线性
增长，而小目录 query work 不随无关路径数变化；查询延迟也保持数量级稳定。
未测试 1M 及完整 HTTP 大语料服务；更深深度的访问量按请求子树增长（测试仅
验证结果兼容，不做 100k 深度查询性能声明）。

## 限制

- 只针对已有 tree 直接子项（含 opt-in depth=1 分页）、库内完整路径原始前缀
  Top-K（#60）与库内精确 basename Top-K（#86）；其他 API
  （files/search/symbols/autocomplete）未改变，也未新增。
  #60 不做 basename-only、substring、symbol、递归目录、fuzzy/autocomplete、
  HTTP/UI 或新磁盘索引；#86 不改变 #60 语义，不提供 total/续页/HTTP/CLI/Web/
  MCP、fuzzy/大小写不敏感/Unicode 归一化、symbol/目录递归或新磁盘索引。
- 不做递归分页、autocomplete、substring、UI 改造或 cursor 签名鉴权（cursor
  只绑定 snapshot/目录/边界并做结构校验，不是安全 token）；未引入 SQLite
  目录表，不改 on-disk format。
- 100k 是合成内存 path-index benchmark，不代表真实 AOSP 或服务 SLO；没有
  1M 或并发压测结论。
