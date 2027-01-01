# 固定快照单 origin 有界双跳原始 SCIP 关系邻域 HTTP 适配（#293）

本文记录 #293 的默认只读 HTTP 薄适配：`GET /api/v1/symbols/relationship-neighborhood`。
它直接调用 #282 库层 `Searcher::relationship_neighborhood`，只返回已存储的原始
`symbol_relationships` 证据，**不是完整调用图**，不推断传递 caller/callee/类型/
实现关系，不合并 origin，不跨代/不读 CURRENT，不提供 cursor/session/自动分页。
不改变 #63 单跳 `GET /api/v1/relationships`、retained router、CLI/Web/MCP/context、
索引格式或任何授权范围。

## 请求

- 默认路由（所有 `router_with_workers*` 默认构造）只允许 GET；所有非 GET 方法
  （含 HEAD、POST、PUT、DELETE、PATCH、OPTIONS）统一显式 `405 Method Not Allowed`
  + `Allow: GET` + 空 body，且零 query 提取/admission/DB 工作。retained router
  不注册该路由（404 或 static SPA HTML）。
- 严格 query 白名单（一次 form/percent decode，不写回、不二次 decode）：

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `snapshot_id` | 是 | 固定已加载 snapshot pin；空/缺失 400；非空 raw pin 逐字节比较不 trim，错/padded/旧/CURRENT pin 409 `snapshot_mismatch` 优先于其他校验 |
| `symbol_id` | 是 | 复用 #286 `parse_symbols_positive_symbol_id`：严格正 ASCII 十进制 i64（1..=9223372036854775807），不经浮点/舍入；缺/空/0/符号/小数/hex/空白/溢出 400；未知 handle 404 `not_found` |
| `origin` | 是 | 非空原始字符串，按一次 decode 后原样透传，不 trim/归一化；NUL 400；未知非空 origin 返回完整 root-only 200 |
| `direction` | 是 | 严格 `incoming` \| `outgoing`（区分大小写）；其他值/缺失 400 固定不回声消息 |
| `depth` | 否 | 默认 1，允许 1..=2，严格 ASCII 十进制；不 clamp；非法/超界 400 |
| `max_nodes` | 否 | 默认/硬上限 64（含 root），允许 1..=64；不 clamp |
| `max_edges` | 否 | 默认/硬上限 100，允许 1..=100；不 clamp |
| `max_output_bytes` | 否 | 默认/硬上限 262144（256 KiB），允许 1..=262144；不 clamp |

未知参数（含编码 key）、重复 decoded key、畸形 percent/非法 UTF-8 的结构/编码
错误在 shared admission/worker/DB 之前直接 typed 400 `bad_request`。其余字段语义
（缺/空 `snapshot_id`、exact raw pin 409 `snapshot_mismatch`、`symbol_id`/
`origin`/`direction` 与空/符号/小数/空白/溢出 option 数值校验）在 pin 校验后由
shared admission worker 执行，pin mismatch 409 优先于其他字段校验；因此普通
字段/数值 400 请求会消耗一条 admission queue entry（未知 key/编码错误不消耗）。
`max_output_bytes` 小于 root-only 最小投影时由 worker 返回 typed 400 `bad_request`
（`budget ... smaller than required root projection ... bytes`），不返回超预算或
截断 payload。

## 响应（闭集 13 字段）

`docs/api/schemas/relationship-neighborhood-response.schema.json` 定义成功 200：

- 身份/回显：`snapshot_id`、`root_symbol_id`、`origin`、`direction`、`depth`、
  `max_nodes`、`max_edges`、`max_output_bytes`。
- `nodes`：按 BFS discovery order 的唯一节点 `{symbol_id, depth}`；root 首项
  depth 0，其余为最小发现深度；每个非 root 节点必须有返回的 discovery edge
  指向 depth-1 父节点。
- `edges`：按 BFS 展开顺序（节点 discovery order、节点内 `relationship_id`
  升序）的原始 12 字段 `RelationshipEdge`：`relationship_id`、`origin`、raw
  `source_symbol`/`target_symbol`、`source_symbol_id`/`target_symbol_id`、
  `source_file_id`、可空 `source_file`、四个 flags。每条边 `origin` 必须等于
  响应 origin，`relationship_id` 唯一，两端节点都必须在 `nodes` 中，平行 evidence/
  self-loop/回边保留；incoming 保持真实 source→target 方向；不返回 span/
  location/line-col 或 L1 推断调用。
- `output_bytes`：`{root_symbol_id,nodes,edges}` 按该字段顺序的 canonical compact
  UTF-8 JSON（无空格、原始 Unicode、serde_json 转义）的真实字节数；不含回显/
  partial/work/HTTP 字节。
- `partial`：`null` 或闭集 `{reason, expanded_nodes, unexpanded_nodes}`，reason
  为 `node_budget` / `edge_budget` / `output_byte_budget`；partial 前缀保持完整
  边/节点且不冒充完整；`node_budget` 时 `len(nodes)==max_nodes`。
- `work`：闭集 7 字段：`algorithm=sqlite_symbol_relationships_origin_index_bfs`、
  `expanded_nodes`、`unexpanded_nodes`、`adjacency_queries`、
  `candidate_rows_read`、`candidate_rows_evaluated`、`sqlite_vm_steps`。

未知 origin 或已知 handle 零匹配边返回完整 200 root-only 结果：
`nodes=[root depth 0]`、`edges=[]`、`partial=null`、`expanded_nodes=1`、
`adjacency_queries=1`、`candidate_rows_read=evaluated=0`，不是部分/空错误。

独立 `check_relationship_neighborhood_data_semantics`（`tools/test_api_v1_schema.py`）
校验闭集/类型/范围、节点 discovery order/最小深度与父边证据、BFS 顺序契约
（节点 depth 非降；边按 expanded node 节点 discovery 顺序分批且组内
`relationship_id` 严格升序，不要求全局 ID 升序；各非 root 节点在返回边序列中
的首次出现顺序等于节点 discovery 顺序；保留 diamond/cycle/平行边与 incoming
原 source→target 方向）、边端点存在/origin 纯度/方向深度约束、精确 compact
bytes、双侧 work 下上界（`expanded_nodes>=1`、`expanded<=len(nodes)`、
`adjacency_queries==expanded_nodes`、`expanded+unexpanded==in-scope 非叶节点数`、
`rows_evaluated<=rows_read<=expanded_nodes*(max_edges+1)`、
`rows_evaluated>=len(edges)`、complete 时 `unexpanded=0` 且
`rows_read==rows_evaluated`、zero-edge complete 零行读取、
`sqlite_vm_steps>=expanded_nodes`、partial/work 计数一致）及 cap 专属必要条件
（`node_budget`：`len(nodes)==max_nodes`、`len(edges)<max_edges` 且恰多评价
一条未加入候选边；`output_byte_budget`：`len(edges)<max_edges` 且恰多评价
一条未加入候选边；`edge_budget`：`len(edges)==max_edges`、全部返回边已评价且
恰有 1 条未评价 lookahead 行；未知 origin 的 0/0 root-only 只能是 complete
`partial=null`）及 optional expected/requested oracle context；不认证
SQLite/Git provenance（真实测试用独立 raw SQLite/BFS oracle）。

## 错误映射（全部脱敏，无 SQL/路径/账号/机器配置）

- 400 `bad_request`：query 白名单/编码/重复（shared admission 前）；缺失/空/
  非法 direction/空或 NUL origin/非法 symbol_id/越界或过小 budget（shared
  admission worker 内、pin 校验后；普通请求消耗一条 admission queue entry）。
- 404 `not_found`：未知正 `symbol_id` handle。
- 409 `snapshot_mismatch`：非空 raw pin 与加载快照不符（含 padded/旧/空白）。
- 409 `relationship_origin_index_missing`：旧 format-22 快照缺
  `idx_relationships_source_origin`（Outgoing）或
  `idx_relationships_target_origin`（Incoming）；保留 fresh index + 原 origin
  重导指引，不静默慢扫描/空成功。
- 500 sanitized `internal`：storage 错误固定消息。
- 503 `busy`（retryable=true + `Retry-After: 1`）：admission 排队超时。

## Capabilities

默认（#293 起）增加 `endpoints` 中
`/api/v1/symbols/relationship-neighborhood`、`features.relationship_neighborhood=true`
与 5 个编译期 limits：`relationship_neighborhood_depth_default=1`、`depth_max=2`、
`nodes_max=64`、`edges_max=100`、`output_bytes_max=262144`；默认 capabilities 为
36 endpoints / 34 features / 76 limits。可选 mount 路由各自独立增加 endpoint+
feature（最多 39/37/76）；不暴露 roots/mappings/路径。

## 测试

- `crates/xref-server/tests/relationship_neighborhood.rs`：真实临时公开 Git +
  现有 SCIP importer 两 origins A/B、Unicode/空格/`+`/`%2B`、外部/长 raw
  证据、diamond/cycle/self-loop/parallel flags、incoming/outgoing；depth1 与
  #63 `relationships_one_hop` 对拍，depth2 与独立 raw SQLite/BFS oracle 对拍；
  真实 loopback TCP 与库 JSON/work/bytes 对拍；节点/边/bytes K/K+1 partial、
  未知 origin/handle、错/padded pin、旧 format-22 缺索引 typed 409、重复/
  畸形 query、结构 400 零 admission 与 worker 字段/数值 400 单 admission、
  wrong pin 优先级、所有非 GET 方法 405 `Allow: GET` 空 body 零 admission、
  typed 503/连接回收等负控；旧 #63/#189/其他 API 回归。
- `tools/test_api_v1_schema.py`：`RelationshipNeighborhoodSchemaContractTest`
  覆盖 closed schema 正负控、语义 helper 双侧界/正例自检、OpenAPI 与
  capabilities 契约。

## HTTP context sibling（#304，POST /api/v1/context `relationship_neighborhood`）

`POST /api/v1/context` 增加一个 HTTP-only item `kind=relationship_neighborhood`，复用
上述同一 `Searcher::relationship_neighborhood` evaluator 与闭集 13 字段响应，成功
`data` 与同 pin 直接 GET 逐字段一致（不新增 BFS/图遍历、不改变本 GET 路由、不改变
MCP context/工具 inventory、不新增 capabilities）。闭集字段：required strict JSON i64
`symbol_id`（正值；合法 i64 <=0 为 item-local `bad_request`，未知正值为 item-local
404 `not_found`）、required 原始非空 `origin`（空/NUL item-local 400；未知非空
origin 完整 root-only 成功）、required `direction`（`incoming`|`outgoing`，非法/空字符串
item-local 400）；optional strict JSON 无符号整数 `depth`（1..=2 默认 1）、`max_nodes`
（1..=64 默认 64）、`max_edges`（1..=100 默认 100）、`max_output_bytes`（1..=262144
默认 262144，不 clamp；省略用默认，显式 null/负/浮点/字符串/错型为请求级 400，0/>max
为 item-local 400；不允许任何额外 pin/root/cursor/graph 字段）。继承 batch 顶层 exact
pin（错 pin 批级 409 `snapshot_mismatch` 优先于 item 工作，不回落 CURRENT）；旧
format-22 缺 origin index 为 item-local 409 `relationship_origin_index_missing`；
比 root-only 投影更小的 `max_output_bytes` 为 item-local 400。原始邻域只读关系元数据，
不读取源码，`work.file_bytes_read` 计 0；完整 `data` 仍受每 item graph byte cap 与批次
2 MiB 累计响应预算约束（完整序列化后超剩余预算的 item 为既有 typed
`batch_limit_exceeded`，不截断假成功/不吞 sibling，后续 skipped）；batch deadline 沿
既有 item 入/出检查。新增 additive `work.relationship_neighborhood_items_ok` 计数，
对所有 200 context 批次响应出现（仅旧 kind 批次也为 0）；仅允许未知字段的宽容
客户端可忽略，严格使用 #304 前闭集 `context-response.schema.json` 的消费者须
同步新版 schema（即使请求只含旧 kind）。
MCP context adapter 由 #306 在既有 `openxref_context` 工具内薄映射同形状第七分支（见 docs/api-v1.md §12）；仍 27 工具、无独立工具/GET、无第二套 BFS 或预算。

## MCP sibling（#296，`openxref_relationship_neighborhood`）

`xref mcp` 新增第 24 个只读本地工具 `openxref_relationship_neighborhood`，薄映射
本文默认 `GET /api/v1/symbols/relationship-neighborhood`；不改变 HTTP/库/索引、
旧 23 工具、context、CLI/Web/retained router。严格闭集 schema：required 显式 raw
非空 `snapshot_id`（缺失/真正空串/错类型本地 typed 400 零请求；非空 raw pin 含
空白/LF/CR 一次编码原样转发不 trim/不二次编码，错 pin 由后端 409
`snapshot_mismatch`）、required 严格正 signed i64 JSON integer `symbol_id`
（1..=9223372036854775807；float/exponent/string/bool/null/array/object/<=0/超 i64
本地 400 零请求，>2^53 十进制 exact 不经浮点/舍入）、required 原始非空 `origin`
（不 trim/大小写/Unicode 归一化，一次编码；未知非空 origin 由后端返回完整
root-only 200）、required `direction`（`incoming`|`outgoing`，区分大小写）；
optional strict integer `depth` 1..=2 default 1、`max_nodes` 1..=64 default 64、
`max_edges` 1..=100 default 100、`max_output_bytes` 1..=262144 default 262144
（省略不发送沿用 HTTP 默认，绝不 clamp；越界/非整数本地 400 零请求）。
`additionalProperties=false`；每次结构合法调用恰一次 GET，每个值一次 percent/form
编码；无 capability preflight、隐式 pin 填充、自动 re-pin/retry/fallback/自动分页、
额外 backend 请求或二次 BFS/计算。200 响应完整闭集 13 字段直接作为
`structuredContent` 与 `response`（无 wrapper，text JSON 相等），不裁剪或伪造；
Rust validator fail-closed 镜像 `check_relationship_neighborhood_data_semantics`
的闭集/节点 discovery order 与父边证据/边 12 字段/两端节点存在/origin 纯度/方向
深度/精确 compact core `output_bytes`/partial/work 计数与双侧界/耦合；200 错
`snapshot_id` 本地 typed 409 `snapshot_mismatch` + re-pin hint；其余后端 typed
400/404/409/503/500 原样透传并带 `_meta.http_status`/retryability，partial 绝不当
完整。真实临时 Git+SCIP 两 origins/两固定快照、stdio→记录 loopback TCP 实际 GET
与 HTTP 逐字段对拍（incoming/outgoing、depth1/2、节点/边/byte K/K+1、root-only
67B exact cap 与 66B cap-1、unknown origin work/partial、unknown handle、raw
padded/whitespace/LF/CR pin 409、相邻 `2^53` vs `2^53+1` exact IDs、Unicode/`+`/
`%2B` origin 编码、old-format typed error/503、本地 malformed 零请求、mock 畸形
响应 fail-closed）在 `crates/xref-cli/tests/mcp_relationship_neighborhood_serve.rs`；
Rust validator 与 Python helper 共用
`tools/fixtures/relationship-neighborhood-validator-parity.json`（13 正控/13 负控）
做同组 fixture 判定 parity 断言；真实 depth=2 HTTP 响应另派生逆序非 root 节点/
逆序 raw edge 数组的相邻负控。官方 SDK 1.27.0 真实调用/直连 HTTP 对拍及历史
23/24-tool 库存档位在 `tools/verify_mcp_sdk_interop.py` /
`tools/verify_mcp_real_project_report.py`。
