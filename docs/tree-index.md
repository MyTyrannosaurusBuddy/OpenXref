# Tree 直接子项目录索引与大目录有界分页（#38）

本文件包含已验收的 `PathDirectoryIndex` 直接孩子索引，以及后续“大目录的有界
直接孩子分页”切片。旧 `/api/v1/tree` 请求（无 `limit`/`cursor`）响应与行为
保持兼容；显式 opt-in 分页只支持 `depth=1`，不做递归分页、autocomplete、
substring 或 UI 改造。更深 `depth` 仍支持且与旧实现逐项一致。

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

## 对拍与隔离测试

`crates/xref-index/tests/tree_index.rs`（7 项，含分页 3 项）：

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

- 只针对已有 tree 直接子项（含 opt-in depth=1 分页）；其他 API
  （files/search/symbols/autocomplete）未改变，也未新增。
- 不做递归分页、autocomplete、substring、UI 改造或 cursor 签名鉴权（cursor
  只绑定 snapshot/目录/边界并做结构校验，不是安全 token）；未引入 SQLite
  目录表，不改 on-disk format。
- 100k 是合成内存 path-index benchmark，不代表真实 AOSP 或服务 SLO；没有
  1M 或并发压测结论。
