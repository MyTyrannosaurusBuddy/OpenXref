# Tree 直接子项目录索引、路径前缀 Top-K 与大目录有界分页（#38/#60）

本文件包含已验收的 `PathDirectoryIndex` 直接孩子索引、“大目录的有界直接孩子
分页”切片，以及库内“规范化路径前缀 Quick Open 有界 Top-K”切片（#60）。
旧 `/api/v1/tree` 请求（无 `limit`/`cursor`）响应与行为保持兼容；显式 opt-in
分页只支持 `depth=1`，不做递归分页、autocomplete、substring 或 UI 改造。
更深 `depth` 仍支持且与旧实现逐项一致。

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

`crates/xref-index/tests/tree_index.rs` 共 9 项，其中新增 2 项覆盖本切片：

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

## 对拍与隔离测试

`crates/xref-index/tests/tree_index.rs`（9 项，含 #60 新增 2 项、分页 3 项）：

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

## 100k 路径实测（合成，WSL2 release，单次）

机器可读归档：`docs/data/tree-index-bench.json`；由
`crates/xref-index/examples/tree_index_bench.rs` 产出：

```bash
cargo run --release -p xref-index --example tree_index_bench -- \
  --files 10000 --repeats 200 --naive-repeats 20 --out /tmp/tree-bench-10k.json
cargo run --release -p xref-index --example tree_index_bench -- \
  --files 100000 --repeats 200 --naive-repeats 20 --out /tmp/tree-bench-100k.json
```

环境：WSL2 release 构建，固定单次运行，未清 OS page cache；语料是确定性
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
观测；`estimated_heap_bytes` 是代码内对目录索引自身字符串/vector 容量的估算，
不含 `HashMap` 分配的额外 bucket 对齐开销。两者都随路径数线性增长，而小目录
query work 不随无关路径数变化；查询延迟也保持数量级稳定。未测试 1M 及完整
HTTP 大语料服务；更深深度的访问量按请求子树增长（测试仅验证结果兼容，不做
100k 深度查询性能声明）。

## 限制

- 只针对已有 tree 直接子项（含 opt-in depth=1 分页）与库内完整路径原始前缀
  Top-K（#60）；其他 API（files/search/symbols/autocomplete）未改变，也未新增。
  #60 不做 basename-only、substring、symbol、递归目录、fuzzy/autocomplete、
  HTTP/UI 或新磁盘索引。
- 不做递归分页、autocomplete、substring、UI 改造或 cursor 签名鉴权（cursor
  只绑定 snapshot/目录/边界并做结构校验，不是安全 token）；未引入 SQLite
  目录表，不改 on-disk format。
- 100k 是合成内存 path-index benchmark，不代表真实 AOSP 或服务 SLO；没有
  1M 或并发压测结论。
