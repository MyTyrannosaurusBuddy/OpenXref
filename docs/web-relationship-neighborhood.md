# Web 固定快照单 origin 有界双跳原始 SCIP 关系邻域面板（#297）

本切片只在现有 Web selected-symbol / point-xref 详情中增加只读面板，消费 #293
`GET /api/v1/symbols/relationship-neighborhood`（#282 库层）。不新增后端
evaluator/CLI/MCP/context/授权或索引格式，不改变 #129 单跳
`Stored SCIP relationships` 面板、symbol details/refs/file history 等既有行为；
不提供推断调用图、跨 origin 合并、源码跳转、图数据库或画布。

## 能力、入口与前置条件

- 独立能力门禁 `.xref-neighborhood-entry` 必须同时满足：
  `features.relationship_neighborhood === true`、`endpoints` 精确包含
  `/api/v1/symbols/relationship-neighborhood`、`limits` 中 5 个 bounded limits
  均为安全整数且等于支持的固定值：
  `relationship_neighborhood_depth_default=1`、`depth_max=2`、`nodes_max=64`、
  `edges_max=100`、`output_bytes_max=262144`。缺失、非整数、错误值或
  capabilities 404/瞬时失败均显示 `.xref-neighborhood-unavailable`
  （`data-capability-issue` 标明原因）且零请求；不借用 `features.relationships`
  或任何其它 capability，不回退到单跳 all-origin 视图。
- 入口位于现有 #129 单跳入口旁；选中符号不是正 JS safe integer
  （`!Number.isSafeInteger(symbolId) || symbolId <= 0`）时直接显示本地 typed
  `.xref-neighborhood-invalid-symbol`（`data-error-code=invalid_symbol_id`），
  零请求、不舍入/不替换 handle、不换代。
- 控件：方向 `outgoing`/`incoming`（默认 outgoing）、depth `1`/`2`（默认 1）、
  显式原始 origin 文本输入（`<datalist>` 提供已验证 pinned snapshot 的
  `stats.coverage.by_origin[]` + baseline `l1` 候选，不含空/all/default 选项；
  也允许输入任意字面 origin 以验证 unknown-origin complete 结果），以及显式
  `.xref-neighborhood-open`。空或含 NUL 的 origin 显示本地
  `.xref-neighborhood-input-error`（`invalid_origin`）零请求；不自动 trim、
  归一化或替换为 all/default/其它 origin。
- 只有当前已验证固定 snapshot、当前文件/符号详情、上述能力与合法前置全部成立
  且用户显式打开时才发请求；控件改变只关闭旧面板、不自动请求。同一仍连接面板
  身份重复点击会去重，不重复 GET。

## 请求与严格响应校验

- 唯一业务请求：
  `GET /api/v1/symbols/relationship-neighborhood?snapshot_id=<raw pin>&symbol_id=<positive safe id>&origin=<raw>&direction=<incoming|outgoing>&depth=<1|2>`。
  每个值只 `encodeURIComponent` 一次（空格 `%20`、`+` `%2B`、字面 `%2B`
  `%252B`、Unicode UTF-8），固定默认节点/边/byte limits（不发送
  `max_nodes`/`max_edges`/`max_output_bytes`、cursor、offset、limit 或额外参数），
  不重试、不分页、不回落、不换 pin、不跨 origin。
- 纯模块 `web/src/relationshipNeighborhood.ts` 对 200 响应做闭集 13 字段及
  inner nodes/edges/partial/work 严格校验，镜像 Python
  `check_relationship_neighborhood_data_semantics`：请求身份/预算回显、root
  first depth 0、唯一节点、非降 discovery depth、父边发现证据、raw edge 12
  字段与原 source→target 方向、唯一 relationship_id、origin 纯度、端点都在
  nodes、方向深度约束、平行边/cycle/self-loop/incoming 合法、BFS 展开批次与
  组内 relationship_id 严格升序及节点发现顺序、精确 compact core UTF-8 JSON
  `output_bytes` 与 `<= max_output_bytes`、work 双侧界、complete/partial 与
  `node_budget`/`edge_budget`/`output_byte_budget` cap 必要条件。JS 无法精确
  表示的超出 safe integer 数值 fail-closed；不重算 BFS、不自造/删边、不冒充
  完整调用图。任何结构/身份/语义不符都渲染 typed
  `.xref-neighborhood-response-mismatch`（502
  `relationship_neighborhood_response_mismatch`），不展示成功内容；错
  `snapshot_id`（HTTP 409 或 200 内嵌 pin 不符）渲染
  `.xref-neighborhood-snapshot-mismatch`（409 `snapshot_mismatch`）。
- 共享 fixture `tools/fixtures/relationship-neighborhood-validator-parity.json`
  （13 正控/13 负控）由 Rust (#296) 与 Python
  `RelationshipNeighborhoodSchemaContractTest` 消费；Web hermetic 测试直接读取
  同一 fixture 对 Web validator 做同型 accept/reject parity 断言，并追加 Web
  侧额外 forged mutation 负控。

## 展示语义

- 全部使用 DOM text node / `textContent`（无 `innerHTML`）。成功面板
  `.xref-neighborhood-panel` / `.xref-neighborhood-result`（带
  `data-state`/`data-snapshot-id`/`data-root-symbol-id`/`data-origin`/
  `data-direction`/`data-depth`/`data-max-*`/`data-output-bytes`/
  `data-node-count`/`data-edge-count`/`data-partial`/`data-partial-reason`/
  `data-complete`/`data-root-only`）展示：
  - root symbol、BFS discovery order 节点列表（root 首项 depth 0 标注
    `.xref-neighborhood-node[data-root=true]`）及每个节点最小发现 depth；
  - API 顺序 raw `.xref-neighborhood-edge` 行：明确标注 raw stored edge
    `source → target` 原方向（incoming 查询也不倒写端点）、origin、raw
    `source_symbol`/`target_symbol`、`relationship_id`、source/target ids、
    `source_file_id`、可空 `source_file`（null 显式 `source_file: null`）和
    四个原始 SCIP flags；display-only 无源码跳转/链接/按钮；
  - 明确说明是 raw stored SCIP producer evidence，不是完整调用图、不推断
    callers/callees/transitive edges、不返回/不承诺 location/span；
  - partial 区（`.xref-neighborhood-partial`，带 `data-reason`/
    `data-expanded-nodes`/`data-unexpanded-nodes`）与 work 区
    （`.xref-neighborhood-work` 7 字段分别显示）及 budgets 区分展示。
- 三种 root-only 形态明确区分：
  - complete 未知 origin/零边：`.xref-neighborhood-empty`
    (`data-state=complete_zero_edges`) + `.xref-neighborhood-complete`，
    `partial=null`，work candidate rows 0/0；文案说明未知 origin 或零边 origin
    也会返回此完整 root-only 结果，不是错误/partial；
  - bounded partial：`.xref-neighborhood-partial` 存在，
    `.xref-neighborhood-empty` 不存在；若 nodes/edges 仅 root 则额外渲染
    `.xref-neighborhood-root-only-partial`（`data-reason`）并明确
    `NOT a complete zero-edge result`，空边提示
    `.xref-neighborhood-edges-empty-partial` 声明不代表关系不存在。Web 固定
    默认 `max_nodes=64`/`max_edges=100`/`max_output_bytes=262144` 下，
    real HTTP/coherent mock 的 `output_byte_budget` root-only partial 可直接
    呈现；`node_budget` root-only 需要显式 `max_nodes=1`（Web 面板固定默认不
    发送），由 real HTTP 显式上限测试 + shared validator parity fixture
    （预期 max_nodes=1 接受、默认 64 拒绝）覆盖并在测试中标明。

## 错误与生命周期

- typed 错误保留 `data-error-code`/`data-http-status`/`data-retryable` 与
  区分样式：400 `.xref-neighborhood-bad-request`、404 `not_found`
  `.xref-neighborhood-not-found`、409 `snapshot_mismatch`
  `.xref-neighborhood-snapshot-mismatch`、409
  `relationship_origin_index_missing` `.xref-neighborhood-origin-index-missing`
  （无慢扫描/空成功 fallback）、503 `busy` `.xref-neighborhood-busy`
  （retryable=true，不当作空/完整）、500 typed error、网络错误、
  non-JSON 2xx `.xref-neighborhood-non-json`（`relationship_neighborhood_non_json`）
  与 HTML fallback `.xref-neighborhood-html-fallback`。错误均保留当前文件正文、
  selected-symbol 详情、URL/history；显式 `.xref-neighborhood-retry` 复用同一
  captured pin/symbol/origin/direction/depth，绝不自动重试。
- 独立 `relationshipNeighborhoodToken`/`relationshipNeighborhoodPanel` +
  panel 连接状态 + `viewEpoch`/`detailEpoch`/currentPath/snapshot/symbol/origin/
  direction/depth/capability 守卫：Close、重复点击、控件改变、切符号/文件、
  Back/Forward、reload、能力重发现/失效均丢弃迟到成功或错误，不复活面板；
  与 #129 单跳面板、ref preview、file history/diff/blame 等面板独立互斥。
  关闭只移除本面板，不修改文件/符号/URL/history，并将焦点还给仍连接的
  `.xref-neighborhood-open`。

## 测试

- `web/tests/relationship-neighborhood.spec.ts`（hermetic）：
  shared fixture 13 正/13 负 parity + 额外 validator 负控；capability 三重要求
  与 limits 9 组变体零请求、独立于 `features.relationships`；非法/非 safe
  symbol id 本地拒绝零请求；精确一次五参数 GET 与原始 `+`/`%2B`/空格/Unicode
  一次编码、raw metadata/flags/nullable `source_file`/work/budgets 文本渲染与
  XSS 安全、重复点击去重、depth/direction/origin 切换与未知 origin complete
  root-only、空/NUL origin 本地错误、typed 400/404/409×2/503/500/网络/
  non-JSON/HTML 与 16 类 forged success 拒绝且保留文件/符号/无自动重试、
  coherent output-byte root-only partial 与 complete unknown-origin root-only
  对照、close/重复点击/控件切换/切符号/Back/Forward/reload/能力失效迟到响应
  丢弃与既有单跳面板互斥/回归。
- `web/tests/relationship-neighborhood-real.e2e.ts`（真实 Git + SCIP 两 origins
  固定 A/B 索引 + 实际 CLI/TCP + Chromium，已加入
  `playwright.real.config.ts`）：临时公开仓库 `src/graph.c` + 两个 SCIP
  origins（`producer-a + %2B 中` 含 Unicode/空格/`+`/字面 `%2B`、
  `producer-b@1`）构建固定 gen A/B 独立索引（nullable `source_file` 外部证据、
  diamond/parallel/cycle/self-loop/四 flags）；depth1 与真实 #63
  `/api/v1/relationships` 逐边对拍、depth2 与独立 raw SQLite/BFS oracle 对拍
  （含两代与 incoming/outgoing）；真实 HTTP 三 root-only 对照（unknown origin
  complete 0/0、显式 `max_nodes=1` `node_budget` root-only 1/1、显式
  `max_output_bytes=rootOnlyBytes` `output_byte_budget` root-only 1/1）、真实
  404 unknown handle（含 `2^53` 边界与 i64 max）与 409 pin mismatch；真实
  Chromium 浏览器对拍 depth1/depth2/incoming/outgoing/cycle/self-loop、特殊
  origin 与未知 origin 一次编码、请求精确一次且无自动跨 origin/推断、重复
  点击去重、late pending close/符号切换丢弃、真实 TCP 重写 404/409 错误保留
  文件/符号 + 显式同参数 retry；受控 coherent mock（明确标注）覆盖
  output-byte root-only partial（固定默认 262144）、503 busy 与 nodes/edge/
  bytes/work/partial 伪成功拒绝。`node_budget` root-only 在 Web 固定默认
  64 下不发送自定义 limits，由真实显式 HTTP 正控与 shared fixture/validator
  parity 覆盖。
