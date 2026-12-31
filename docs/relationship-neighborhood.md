# 固定快照单 origin 有界原始 SCIP 关系邻域（#282）

独立默认只读 HTTP 适配见 `docs/relationship-neighborhood-http.md`（#293）。

本切片只新增库层只读查询：从一个已加载的固定快照 `Searcher` 出发，按一个
显式非空 `origin` 和固定方向（`Incoming` / `Outgoing`），对已保存的原始
`symbol_relationships` 证据做确定性、最多两跳的有界 BFS。它**不是推断调用
图**：不根据名字、类型或实现关系推导新边，不把 `is_implementation` /
`is_type_definition` / `is_reference` / `is_definition` 当作可传递关系，不做
跨 origin 混链、不读取工作树、不访问网络、不修改任何快照。它复用 #63
的有界单跳索引读取和原始行投影，不改变现有单跳接口、HTTP、Web、MCP、
context、schema、索引格式或默认入口；不新增授权、图数据库、inference、
cursor、session 或自动续页。

## API

```rust
use xref_index::search::Searcher;
use xref_index::store::RelationshipDirection;
use xref_index::relationship_neighborhood::RelationshipNeighborhoodOptions;

let result = searcher.relationship_neighborhood(
    &snapshot_id,         // 显式 pin，必须精确等于该 Searcher 已加载的代
    symbol_id,            // 该快照中已存在的 symbol handle
    "scip-java@0.14.2",   // 显式非空 origin，全程不混链
    RelationshipDirection::Outgoing, // 或 Incoming
    RelationshipNeighborhoodOptions {
        depth: 2,         // 默认 1；允许 1..=2
        max_nodes: 64,    // 1..=64（含 root）
        max_edges: 100,   // 1..=100
        max_output_bytes: 256 * 1024, // 1..=256 KiB
    },
)?;
```

`snapshot_id` 不匹配返回 typed `SnapshotMismatch { requested, loaded }`，在校验
其他参数之前拒绝，绝不回退到 `CURRENT`、其他代或磁盘上的另一个索引。
`symbol_id` 不存在返回 typed `UnknownSymbol { snapshot_id, symbol_id }`。
`origin` 为空或包含 NUL 返回 typed `InvalidOrigin`；其他非空字符串（包括
不存在的 origin）都按“未知 origin = 没有该 origin 的边”的既有单跳空结果语义
返回完整的 root-only 结果（见下）。方向由 `RelationshipDirection` 枚举在编译
期限定，不存在字符串解析/回退路径。

`RelationshipNeighborhoodOptions::default()` 等价于 depth 1、节点/边/输出字节
均为硬上限。所有值都严格校验、不 clamp：

| 字段 | 默认值/硬上限 | 允许范围 | 非法时错误 |
| --- | --- | --- | --- |
| `depth` | `DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH=1` / `MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH=2` | 1..=2 | `InvalidDepth { depth, max }` |
| `max_nodes` | `MAX_RELATIONSHIP_NEIGHBORHOOD_NODES=64` | 1..=64（root 计入） | `InvalidMaxNodes { value, max }` |
| `max_edges` | `MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES=100` | 1..=100 | `InvalidMaxEdges { value, max }` |
| `max_output_bytes` | `MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES=262144`（256 KiB） | 1..=262144 | `InvalidMaxOutputBytes { value, max }` |

错误校验顺序为：显式 pin → origin/depth/budgets → `symbols` 主键存在性 →
对应方向的复合 origin 索引存在性 → root-only 最小字节预算 → BFS。除最后
必需的一次 `EXISTS` / `sqlite_master` 定长探针外，非法输入不会执行邻接查询
或任何 Git/文件系统操作。旧 format-22 快照缺少复合索引
`idx_relationships_source_origin`（Outgoing）或
`idx_relationships_target_origin`（Incoming）时返回 typed
`MissingOriginIndex { index }`，文案保留“fresh index / 新输出目录 + 用原
origin 重新导入 SCIP”的恢复指引；不会静默退回逐行过滤或全表慢路径。其他
存储错误包装为 `Storage { message }`。

## 确定性 BFS 与输出

- root 为输入 `symbol_id`，位于 depth 0。按 discovery order 依次扩展所有
  `depth < requested depth` 的已发现节点；depth 1 只扩展 root，depth 2 还会
  扩展 depth 1 的节点。max depth 是查询范围上限，不宣称返回完整图。
- 每个节点的邻接来自既有 #63 helper：固定 SQL 形状使用
  `idx_relationships_source_origin(source_symbol_id, origin, id)` /
  `idx_relationships_target_origin(target_symbol_id, origin, id)`，同时 seek
  endpoint 与 origin，按真实 `symbol_relationships.id` 升序并带
  `LIMIT remaining_edges + 1`（多出的第 1 行只用于判断是否有后续边/预算
  截断，不返回该行 payload）。不调用无界 `scip_relationships_for_symbol`，
  不先取全表/全图再截断。
- 节点以本代 `symbol_id` 唯一，报告最小 discovery depth；已经发现的节点
  （包括 root、祖先、cycle 回边端点）不会重复加入队列或重复扩展。
- 边以原始 `relationship_id` 唯一；并行 evidence（同 endpoints 不同 flags
  的多行）全部保留，自环和回边作为真实边保留，不重复扩展也不推断新边。
- `Incoming` 查询保持真实存储方向 `source -> target` 不倒写：扩展当前节点
  的入边时，新发现的节点是边的 `source_symbol_id`，返回的 edge 仍是原始
  `source -> target` 投影。
- `edges` 的顺序是 BFS 扩展顺序：按节点 discovery order，每个节点内的边按
  `relationship_id` 升序。depth 1 时只有 root 扩展，因此 `edges` 与同 pin、
  同方向、同 origin、`limit` 足够大的 #63 `relationships_one_hop().edges`
  在顺序和每个字段上完全一致。
- 每条输出边都是未修改的 `RelationshipEdge`：`relationship_id`、`origin`、
  raw `source_symbol`/`target_symbol`、`source_symbol_id`/`target_symbol_id`、
  真实 `source_file_id` 与可空 `source_file`（由现有 `files.path` 连接得到，
  不编造路径）、四个真实 flag。不输出/不伪造 endpoint 位置、span、line/col
  或 L1 inferred call。所有输出边的两端节点都保证存在于 `nodes`，不会返回
  断裂或虚假边。

返回值（`RelationshipNeighborhood`）：

- `snapshot_id`、`root_symbol_id`、`origin`、`direction`、回显的
  `depth`/`max_nodes`/`max_edges`/`max_output_bytes`；
- `nodes: Vec<RelationshipNeighborhoodNode { symbol_id, depth }>`；
- `edges: Vec<RelationshipEdge>`；
- `output_bytes`（实际 compact UTF-8 投影字节数）；
- `partial: Option<RelationshipNeighborhoodPartial>`；
- `work: RelationshipNeighborhoodWork`。

未知 origin 与“已知 handle 但在该 origin/方向下零条边”都返回完整结果：
`nodes = [root depth 0]`、`edges = []`、`partial = None`；root 展开查询一次
（depth ≥ 1 时 `expanded_nodes=1`、`adjacency_queries=1`），不把空结果误报成
partial，也不把未读取的邻接当成零边。

## 预算、partial 与输出 bytes 口径

预算不足时返回 `partial: Some(RelationshipNeighborhoodPartial { reason,
expanded_nodes, unexpanded_nodes })`，而不是静默截断成“完整”结果：

- `NodeBudget`：下一条候选边会引入新节点，但 `nodes.len() == max_nodes`。
  该边和它的新节点都不加入，保持边两端节点都在结果中的不变量。
- `EdgeBudget`：剩余边预算为 0 时仍检测到后续原始邻接行，或本节点
  `LIMIT remaining_edges+1` 的 lookahead 证明还有边未读出。不会把未读出的
  行当作零边。
- `OutputByteBudget`：加入下一条边（及必要的新节点）后的完整 compact
  UTF-8 投影会超过 `max_output_bytes`。整条 raw 证据被拒绝，不截断字符串、
  不改写 flag/origin/raw spelling 来硬塞；即使单条 raw 值很大，也返回这个
  typed partial。`root` 本身是必返回的最小载荷：若预算连 root-only 投影都
  放不下，返回 typed `OutputByteBudgetTooSmall { required_bytes, limit }`，
  不返回超出预算的载荷。
- 恰好等于边界（nodes == K、edges == K、output_bytes == 预算）都是完整的；
  只有第 K+1 个候选或超 1 字节才触发 partial。partial 发生即停止继续扩展，
  尚未读取邻接的已发现非叶节点计入 `unexpanded_nodes`（只统计
  `depth < requested depth` 的节点）；已执行邻接查询的节点计入
  `expanded_nodes`。`expanded_nodes + unexpanded_nodes` 等于结果中所有
  in-scope 非叶节点数。partial 前的边前缀仍满足节点/边预算、两端存在、
  无重复和 origin 纯洁性。

### 输出字节的精确口径

`max_output_bytes` / `output_bytes` 只测量**返回的核心载荷**的 canonical
compact JSON（无空格）UTF-8 字节数，不包含回显的查询参数、`partial` 或
`work` 诊断字段：

```json
{"root_symbol_id":<id>,"nodes":[{"symbol_id":<id>,"depth":<n>},...],"edges":[{
  "relationship_id":<id>,"origin":<str>,"source_symbol":<str>,
  "target_symbol":<str>,"source_symbol_id":<id>,"target_symbol_id":<id>,
  "source_file_id":<id|null>,"source_file":<str|null>,
  "is_reference":<bool>,"is_implementation":<bool>,
  "is_type_definition":<bool>,"is_definition":<bool>
},...]}
```

实际序列化为单行无空白紧凑 JSON（上例仅换行展示）。字符串按 JSON 转义，
Unicode 保持原始 UTF-8；数字按十进制实际位数。`output_bytes` 等于对
`root_symbol_id`、`nodes`、`edges` 按上述字段构造 compact JSON 后的真实字节
长度（测试用独立 `serde_json::to_vec` 复算逐字节对拍；边界测试覆盖恰好预算、
少 1 字节、root-only、以及长 Unicode raw 证据整条拒绝）。

## 实测 work 计数与查询上界

`RelationshipNeighborhoodWork` 报告本次调用的真实计数：

- `algorithm = "sqlite_symbol_relationships_origin_index_bfs"`；
- `expanded_nodes`：实际执行邻接读取的节点数；
- `unexpanded_nodes`：已发现但未读取邻接的 in-scope 非叶节点数；
- `adjacency_queries`：实际执行的邻接 SQL SELECT 次数（当前每个
  `expanded_nodes` 恰好一次，因此 `adjacency_queries == expanded_nodes`）；
- `candidate_rows_read`：这些 SQL 实际读出的行数，含每个查询用于截断判断的
  唯一 K+1 lookahead 行，以及边预算耗尽后 `LIMIT 1` 探测到的 lookahead 行；
  绝不把未读行报成 0；
- `candidate_rows_evaluated`：BFS 循环实际检查的返回邻接行数（不含丢弃的
  lookahead 行，也不含因早停而虽已读入但未检查的行）；
- `sqlite_vm_steps`：所有邻接 SELECT 语句的 `StatementStatus::VmStep` 实测
  总和（不含前文常量次数的 `symbol_exists` / `sqlite_master` 探针）。

可独立验证的硬上界：`adjacency_queries == expanded_nodes <=
nodes.len() <= max_nodes <= 64`；每次邻接 SQL 的形状固定为
`LIMIT remaining_edges+1 <= 101`，因此单次查询最多读 `101` 行，整次调用
`candidate_rows_read <= expanded_nodes * (max_edges + 1) <= 6464`（实际通常
远小于该 coarse 上界；depth 1 只有一次查询，最多读 `max_edges+1` 行）。
除 `adjacency_queries` 统计的邻接 SELECT 外，进入 BFS 前有 1 次
`symbol_exists` 与 1 次 `has_index` 常量探针，每次调用共享 helper 内部还有
固定的 `has_table`/`has_index` 两次 `sqlite_master` 探针；因此整次调用的
SQL 语句总数上界是 `2 + 3 * expanded_nodes <= 194`，同样只由扩展节点数
限定，而不是由全表/结果长度决定。候选读取由扩展节点数 × 每次 lookahead
限定，不只是“结果长度 bounded”。不存在 cursor/session/自动续页。

### 高扇出 SQL work 对照（公开合成数据）

测试 `crates/xref-index/tests/scip_relationship_neighborhood.rs` 在真实临时
Git + 现有 SCIP importer 生成的两 origin 固定 generation 上，直接向
generation SQLite 注入公开合成扇出行（这不是真实 producer 语料，也不测量
或宣称生产延迟，只证明实际 SQL 行读取/查询数/VM step 有界）：

- 同一被查询 endpoint 上放入 **非目标 origin A** 的 10,000 → 100,000 条
  Outgoing/Incoming 边；
- 同一目标 origin B 下放入 **非目标 endpoint** 的 10,000 → 100,000 条边
  （非目标 source 与 target 各一组）。

实测（Windows，Git 2.53.0.windows.2，SQLite bundled）：

```text
fanout 10k->100k B outgoing depth1 rows=1->1 queries=1->1 vm=36->36;
depth2 rows=1->1 queries=2->2 vm=51->51;
incoming depth1 rows=1->1 queries=1->1 vm=36->36;
depth2 rows=2->2 queries=2->2 vm=73->73
```

即无关 origin/无关 endpoint 扇出放大 10 倍时，rows read、SQL query 数和
VM steps 均不增长（精确相等）。现有 `store::tests::one_hop_origin_filter_work_is_bounded_under_endpoint_fanout`
和 `EXPLAIN QUERY PLAN` 测试继续覆盖复合索引 seek 形状。

## 测试与可复跑命令

新增 `crates/xref-index/tests/scip_relationship_neighborhood.rs`（4 项）：

1. `two_origin_fixed_generation_neighborhood_matches_raw_sqlite_bfs_oracle`：
   真实公开临时 Git（固定 commit
   `bbc849bbd26db9e36013e9b68e989228818d0177`；固定身份/日期/分支、
   `core.autocrlf=false`、`core.safecrlf=false`、持久
   `core.precomposeunicode=false`、CRLF 文件字节校验、Unicode/空格/`+`/
   `%2B` 路径）+ 现有 SCIP importer 构造两 origin A/B（同名 local
   `local 0/1/2`、外部/占位 endpoint、Unicode 外部 raw、约 900 字节长
   Unicode raw、diamond、cycle、self-loop、并行 flags 行、两方向）；与独立
   SQLite `symbol_relationships` raw rows + 测试内独立 BFS oracle 逐节点/
   逐边（id、顺序、depth、四 flags、origin、raw source/target、
   source_file_id/source_file）对拍。验证 depth 1 与 #63
   `relationships_one_hop().edges` 完全一致、depth 2 可达性与无跨 origin
   伪边、A/B 固定 generation、替换 origin A 后新代删边而旧 pin 代不漂移、
   B 不变、错 pin typed 拒绝、外部占位 endpoint 不伪造位置、长 raw 完整。
2. `budgets_partial_reasons_and_projection_bytes_are_exact_without_truncation`：
   depth 默认 1/最大 2；节点/边/字节预算各自的恰好 K 边界 vs K-1/超限；
   NodeBudget/EdgeBudget/OutputByteBudget partial reason、
   expanded/unexpanded 计数、rows read/evaluated 与 lookahead；root-only
   字节边界与 `OutputByteBudgetTooSmall`；单条长 Unicode raw 过大返回
   partial 且不截断已有 raw；独立复算 compact UTF-8 投影字节。
3. `validation_unknown_origin_zero_edges_and_missing_origin_index_fail_closed`：
   错 pin 优先级、空/NUL origin、非法 depth/节点/边/字节预算（0 与硬上限
   +1）、未知 handle、未知 origin 与真实零边已知 handle 的 root-only 完整
   结果；模拟旧 format-22 删除两个复合索引后 Outgoing/Incoming 均返回
   typed `MissingOriginIndex`（含恢复指引），不退慢路径，且既有 #63 单跳
   返回同一 typed 错误。
4. `high_fanout_work_is_bounded_for_unrelated_origin_and_endpoint`：上面的
   10k→100k 公开合成高扇出 SQL work 对照。

```bash
cargo test --locked -p xref-index --test scip_relationship_neighborhood -- --test-threads=4 --nocapture
cargo test --locked -p xref-index --lib one_hop_relationship_query -- --nocapture
cargo test --locked -p xref-index --lib one_hop_origin_filter_work -- --nocapture
cargo test --locked -p xref-index --test scip_relationships
cargo fmt --all -- --check
cargo clippy --locked -p xref-index -p xref-server -p xref-cli --all-targets -- -D warnings
```

CI 既有的 Ubuntu/Windows `ci.yml` 与 macOS `ci-macos.yml` 都会运行
`cargo test --locked --workspace`，覆盖新增集成测试的三平台。固定 fixture
不依赖 Git blame 的 Git ≥ 2.45 版本门槛（仅使用既有 Git 仓库创建/SCIP
import/index 路径），因此 Linux/macOS CI 可直接运行；macOS 上
`core.precomposeunicode=false` 在写文件与 `git add` 前持久设置到仓库本地
配置，避免文件名校验/规范化差异。

## 明确不做的边界

- 不是调用图、控制/数据流或全树语义图；不推断传递类型/实现/调用关系，不
  把 `is_reference`/`is_implementation` 等 flags 当语义传递。
- 只返回存储的原始 `symbol_relationships` 证据和一个 origin 的有界邻接
  范围；max depth 只是本次查询范围，不是完整图；不提供跨 origin 合并、
  自动续页、图算法、路径加权或排序优化。
- 库层 #282 本身不改 HTTP/Web/MCP/context/retained/default route/CLI/API/
  schema/`INDEX_FORMAT`（仍为 22）；独立默认只读 HTTP 适配见
  `docs/relationship-neighborhood-http.md`（#293），不改变本文库层语义与边界；
  MCP 薄适配 `openxref_relationship_neighborhood`（#296）见该文档 MCP sibling 与
  `docs/api-v1.md`；
  不扩授权、不新建图数据库、不新增 inference，
  不改 #278/#279/#280/#281 行为。
- 高扇出测试是公开合成数据上的实际 SQLite rows/VM step 证据，不是生产
  延迟基准；真实 producer 范围仍以既有 SCIP importer 持久化行为为准。
