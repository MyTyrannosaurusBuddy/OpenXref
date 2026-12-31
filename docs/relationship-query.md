# 有界 SCIP 单跳关系查询（#63）

本切片提供库内只读的一跳关系查询：从已保存的 `symbol_relationships`
读取一个 symbol handle 的直接入边或出边，不修改存储格式、不迁移、不做图
遍历/推断调用边；HTTP 桥接见 `docs/api-v1.md` 的 `GET /api/v1/relationships`
（#72），不改 UI/MCP/refs。

相关库层切片：固定快照单 origin、最多两跳的有界原始关系邻域查询见
`docs/relationship-neighborhood.md`（#282）。它只在库层复用本文的 #63
有界索引邻接读取，不改变本文的一跳接口、HTTP 入口或错误契约。

## API

```rust
use xref_index::store::{
    RelationshipDirection, RelationshipQueryError, DEFAULT_RELATIONSHIP_LIMIT,
    MAX_RELATIONSHIP_LIMIT,
};
use xref_index::Searcher;

let page = searcher.relationships_one_hop(
    &snapshot_id,              // 显式 pin，必须等于该 Searcher handle 的 loaded snapshot
    symbol_id,                 // 该 snapshot 中已存在的 symbol handle
    RelationshipDirection::Outgoing, // 或 Incoming
    Some("scip-java@0.14.2"),  // 可选：仅返回该已有 origin
    None,                      // None 使用默认 20；硬上限 100
)?;
```

`Searcher` 已加载的句柄 + 显式 `snapshot_id` pin 共同确定查询代；pin 不匹配
返回 typed `SnapshotMismatch { requested, loaded }`，不读取别的代。`symbol_id`
不存在返回 typed `UnknownSymbol { snapshot_id, symbol_id }`；`limit` 为 0 或
大于 `MAX_RELATIONSHIP_LIMIT=100` 返回 typed `InvalidLimit`；旧 format-22 快照
缺少显式 origin 所需复合索引时返回 typed
`MissingOriginIndex { index }` 并给出准确恢复指引：在新输出目录做一次 fresh
index build，再用原 origin 重新严格导入 SCIP（不会静默退回逐行过滤的慢路径）；
其他存储错误包装为 `RelationshipQueryError::Store`。

## 查询层限制与顺序

- 四个固定 SQL 形状（Incoming/Outgoing × origin 有无）都以
  `WHERE source_symbol_id=?` 或 `WHERE target_symbol_id=?` 从已有索引
  `idx_relationships_source` / `idx_relationships_target` 出发。
- 显式 origin 的两个形状使用复合索引
  `idx_relationships_source_origin(source_symbol_id, origin, id)` 与
  `idx_relationships_target_origin(target_symbol_id, origin, id)`，在查询层
  同时 seek endpoint 与 origin 并直接按 `id` 顺序取 `LIMIT limit+1`；不会
  先扫描 endpoint 的全部 origin 扇出再逐行过滤。索引只新增在新建快照的
  `SCHEMA` 中，`INDEX_FORMAT` 仍为 22。既有未重建的 format-22 快照（包括
  本次变更前生成的 generation/pinned 代）缺少这两个索引时，显式 origin 查询
  在查询层 **fail closed** 返回 typed `MissingOriginIndex { index }`；不会
  静默执行旧的逐行过滤路径。恢复方式不是在同一输出目录重跑 `xref index`
  （相同源/相同输出目录会走 no-op，不会补索引），而是：在新输出目录做 fresh
  index build，然后用原 origin 重新严格导入 SCIP（旧 generation 保持不变）。
  不带 origin 的查询以及其他功能仍可读取旧快照。
- SQL 直接带 `LIMIT ?` 只取 `limit + 1` 行：多出的第 1 行仅用于设置
  `truncated=true` 并丢弃；不会先用无界查询取出全部边再截断。
- 稳定顺序按不可变 snapshot 内的 `symbol_relationships.id` 升序；同一代重复
  查询结果逐字段一致。
- 单测 `store::tests::one_hop_relationship_query_is_sql_limited_indexed_and_ordered`
  插入 120 条边验证 `limit=5` 只返回 5 条 + `truncated=true`，并断言
  `EXPLAIN QUERY PLAN` 使用 `idx_relationships_source`/`idx_relationships_target`
  （显式 origin 分别使用 `idx_relationships_source_origin`/
  `idx_relationships_target_origin`）且没有 `SCAN r` 或 `TEMP B-TREE`。
- 扇出放大对照 `store::tests::one_hop_origin_filter_work_is_bounded_under_endpoint_fanout`
  在同一 endpoint 上分别插入 100 与 100,000 条 origin A 边、末尾放 1 条
  origin B 边，用 `StatementStatus::VmStep` 直接统计 SQLite VM 指令：两方向
  origin B `LIMIT 6` 查询均返回 1 条且 VM 步骤在 100 与 100,000 扇出下都为
  **36**；不存在 origin 返回 0 条且都为 **15**（不随扇出增长；旧逐行过滤
  计划在 100,000 扇出下会达到数十万步）。这是 SQLite 查询工作量上界证明，
  不是生产延迟测量。

## 本地 context HTTP batch item（#128）

`POST /api/v1/context` 新增只读 `{"kind":"relationships","symbol_id":...,"direction":"incoming|outgoing","origin"?,"limit"?}`
item（`origin`/`limit` 可选，limit 默认 20、硬上限 100，与单条一致，不
clamp）。它复用同一 `Searcher::relationships_one_hop` 与同一个已加载快照，
`data` 与同 pin 的 `GET /api/v1/relationships` 逐字段一致（同一 `edges[]`、
raw source/target、可为 null 的 `source_file`、四 flags、顺序与 `truncated`），
不读源码、不计入 `file_bytes_read`，不做图遍历/推断/续页/跳转。错误按 item
隔离：不存在 symbol `not_found`、非法/空 direction 或 limit 0/101
`bad_request`、旧 format-22 缺复合 origin 索引
`relationship_origin_index_missing`（`retryable=false`，无空成功/无慢回落），
sibling item 仍按既有契约处理；错 pin 走 batch 级 409 `snapshot_mismatch`。
密集结果与其它 item 共用 2 MiB 累计响应预算与 5 s batch deadline；超预算返回
typed `batch_limit_exceeded` 且不返回 `data`。详见 `docs/api-v1.md` §6.1。
测试：`crates/xref-server/tests/context_relationships.rs` 3 passed +
`crates/xref-cli/tests/context_relationships_serve.rs` 1 passed（真实 TCP
Git A/B 两 origin 逐项对拍/旧索引负控）。

## 返回值（只含已有证据）

`RelationshipPage { snapshot_id, symbol_id, direction, origin, limit, edges, truncated }`；
`RelationshipEdge` 只暴露存储中已有的：

- `relationship_id`、`origin`；
- `source_symbol` / `target_symbol`（producer raw spelling）与
  `source_symbol_id` / `target_symbol_id`；
- `source_file_id` 与 `source_file`（从现有 `files.path` 连接得到，缺失时为
  `None`，不编造路径）；无论 Incoming 还是 Outgoing，它们都表示**关系边的来源
  文档/声明所在文件**（Outgoing 时也是起点文档），不是目标 endpoint 所在文件；
- `is_reference` / `is_implementation` / `is_type_definition` / `is_definition`
  四个已有 flag。

不输出/不伪造 span、line/column、candidate 或推断边；外部/关系占位 endpoint 若
是现有 symbol handle 也可查询，但其缺失的 location 不会被补造。

## 回归覆盖

```bash
cargo test -p xref-index --lib one_hop_relationship_query -- --nocapture
cargo test -p xref-index --test scip_relationships one_hop_relationship_query -- --nocapture
```

`scip_relationships.rs` 新增
`one_hop_relationship_query_is_pinned_bounded_and_tracks_origin_replace`：

- 两个 origin（A/B）含同 raw 名 `local 0`（含重名 local）和共享 external
  endpoint；分别验证 Outgoing/Incoming、origin 过滤、flag/source_file 证据、
  A/B local handle 不同且不会跨 origin 误查。
- `limit=2` 返回稳定前缀且 `truncated=true`；pin mismatch、unknown handle、
  limit 0/`MAX+1` 返回对应 typed error。
- 替换 A 关系为空后，新代只查询到 B 的边；旧 pinned 代用
  `Searcher::open_generation` + 旧 pin 仍查询到旧 A/B 边，且用新 pin 查询旧代
  返回 typed `SnapshotMismatch`。
- `old_format_22_snapshot_without_origin_indexes_fails_closed_for_explicit_origin`：
  模拟移除两个新复合索引的旧 format-22 快照后，仍可 `Searcher::open` 且
  不带 origin 的查询继续工作；显式 origin 的 Outgoing/Incoming 均返回对应
  typed `MissingOriginIndex`（含 fresh index / 新输出目录 + 原 origin 重新导入
  SCIP 的恢复指引），不会静默走慢路径。

## HTTP 桥接（#72）

`GET /api/v1/relationships` 复用上述库契约：必填显式 `snapshot_id`、
`symbol_id`、`direction`，可选 `origin`/`limit`（默认 20、上限 100）。
HTTP 返回与 `RelationshipPage` 同构的字段和原始 edge 证据；缺 pin/空 pin 为
`400 bad_request`，错 pin 为 `409 snapshot_mismatch`，未知 handle 为
`404 not_found`，非法 direction/limit 为 `400 bad_request`；旧 format-22 缺
显式 origin 索引时映射为 `409 relationship_origin_index_missing`（明确错误而非
空成功或慢扫描）。不带 `origin` 的查询仍可用。该桥接不新增图遍历/上下文
聚合/UI/MCP；`docs/api-v1.md` 第 9.1 节记录请求/响应/错误与证据边界。#125
在此基础上于本地只读 MCP stdio 适配器新增 `openxref_relationships` 薄映射本
接口（见 `docs/api-v1.md` 第 12 节），仍不改库/HTTP/证据语义。

限制：单跳查询与 HTTP 桥接；不提供多跳/图遍历/UI/refs（#125 的 MCP adapter
只读映射本接口）；不改变
`symbol_relationships` 表/格式（format 22 不变，仅新增两个查询复合索引，
旧快照显式 origin 需 fresh 新输出目录重建并重导原 origin）；未做真实大语料
查询延迟基准。
