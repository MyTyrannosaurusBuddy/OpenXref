# Opt-in retained 固定代目录历史分页 HTTP 适配（#244 / #34）

`crates/xref-server/src/retained_http.rs` 在 #240 的二十五条 retained 读路由
基础上新增两个显式 opt-in 构造器，挂载既有目录首父链历史分页路由
`GET /api/v1/directory/history/pages`（#92/#95/#96，docs/api-v1 §4.7）：

- `retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router(Arc<RetainedService>, old_generation, new_generation)`：
  默认复用既有 5000ms 搜索执行期 deadline（仅作用于 search；directory
  history/pages 与其余无 deadline 路由不受该 deadline 影响）。
- `..._file_diff_directory_history_pages_router_with_deadline(Arc<RetainedService>, old_generation, new_generation, Duration)`：
  同一二十六条路由，显式配置 search 执行期 deadline（对照/零 deadline 注入）；
  directory history/pages 无搜索期限。

固定 old/new pair 的语法校验与配置语义原样沿用 #240（空/空白/路径分隔符/
`..` 等非法 generation 返回既有 typed `InvalidGeneration`；pair 只作为该
constructor 固定配置，本路由不读取 pair 或修改任一 generation）。前四十四
构造器（#191 至 #240 的默认/显式 deadline 构造器）保持原路径集不变
（`/api/v1/directory/history/pages` 仍 404），前二十五条路由集保持。不改变
默认 `serve()`、`AppState`、默认 Router、`V1DirectoryHistoryPages`/strict
query validator、`directory_history_page_json`、#95 `DirectoryHistorySession`
#96 standalone 路由、#242 service session ownership、CLI/MCP/Web、
OpenAPI/schema、SQLite/索引格式、管理/GC/部署，也不改变既有 #194/#211/#221
单文件分页与 #236/#240 行为。

- **固定授权 repo_root 与固定代**：`RetainedService::new` 已要求非空固定
  `repo_root`；本路由复用该 root 与 index manifest，不在请求中接受
  root/repo/commit/revision 参数。首请求的 `snapshot_id` 为原始非空字面
  pin（不 trim），仅匹配当前已 resident 的指定 generation：不读
  CURRENT/default/HEAD/cwd、不冷加载、不从请求改预算/root/commit；
  错/旧/非驻留 pin 在 admission 前返回 409 `snapshot_mismatch`。续页请求只
  接受 `page_token`，不重新选择 generation。
- **严格 query 校验（复用 #96 validator）**：仅接受 `snapshot_id`、`path`、
  `page_size`、`page_token` 四个参数；未知键、重复 decoded key（含编码
  变体）、malformed percent/invalid UTF-8、同时混用首/续页参数等均在
  admission 前返回 typed 400 `bad_request`；非法/未知 `page_token` 语法返回
  400 `invalid_page_token`。保留一次 percent/form 解码（`+`→空格、字面 `+`
  需 `%2B`、`%25`→`%`、`%2525`→`%25`），不写回、不二次解码。
- **path/page_size/budgets**：`path` 按既有库 `validate_path` 作为字面 repo
  相对目录（非空、<=4096 UTF-8 bytes、非空段、无绝对/`..` traversal/控制
  字符/反斜杠、不 trim/NFC/ glob/前缀匹配）；缺失/根/非法路径及文件/缺失
  目录错误保留既有 typed `DirectoryHistory` mapping。`page_size` 由有效
  `DirectoryHistoryPagesOptions` 限制（默认值/上限、1..=page_size_max；
  leading zeros 数值解析，空/符号/小数/越界 400 `bad_request`）。目录容量、
  TTL（idle/max lifetime）、`max_commits_scanned`、`max_output_bytes` 均使用
  #242 有效 options 与注入 clock，不另建第二套配额/TTL。
- **成功 200 闭集 18 字段**：复用 #96 既有 JSON 字段
  `snapshot_id`、`recorded_commit`、`path`、`page_size`、
  `max_commits_scanned`、`max_output_bytes`、`entries`、
  `commits_scanned`、`output_bytes`、`has_next`、`range_exhausted`、
  `complete`、`truncated`、`shallow`、`renames_followed`、
  `rename_boundary_note`、`incomplete_reasons`、`next_page_token`。记录
  commit/路径来自 pinned generation manifest 与字面 path；首父链 tree OID
  比较、merge/删除重建/无关提交/浅仓/预算 partial/空 partial 终态/flags/
  entry 7 字段元数据/bytes 计数原样复用 #95/#96，不做 Git 算法重写。
- **HEAD 显式 405**：路由挂 `.head(directory_history_pages_head_not_allowed)`，
  HEAD 恒返回 405 + `Allow: GET` + 空 body，且**零 query/pin/token 校验、
  零序号推进、零 admission/queue/Git/session 副作用**；POST/PUT/DELETE/PATCH
  为 405 且不消耗 token/session。错误仅在 GET 上返回 typed JSON。
- **opaque `dhp1` token 协议（进程内、session 绑定）**：
  `dhp1:<sid>:<seq>:<mac>`。每个 `RetainedService` 独立随机 32-byte key
  与 8-byte instance nonce；`sid` 编码该 instance nonce 与本 service 本地
  session serial，解析时先核对 nonce 再构造本 service 的 typed
  `RetainedDirectoryHistorySessionId` 查找 #242 session；`mac` 为 keyed
  BLAKE3 且域分离（token 类型/版本、sid、seq、snapshot_id、字面 path）；
  与文件 `fhp1` 独立 secret/域，互相不能混用；
  token 不包含本地 root/manifest/path/commit 明文，错误 envelop 也不回显
  root/token。首请求 normal nonterminal 响应签发 seq=1 token；续页成功且
  仍有下一页时签发 seq+1 token；terminal 页 `next_page_token=null`。token
  仅进程内有效，不持久化/不序列化 session；重启、未知/过期/token 指向已
  移除 session、standalone #96 token、另一 service token 均 410
  `directory_history_page_unavailable`；篡改/绑定不符/未来序号为 409
  `directory_history_page_mismatch`；旧/重复/并发位置为 409
  `directory_history_page_conflict`；`fhp1`/`dhp1` 跨类型均 409 mismatch。
- **session/sequence delivery 与 HTTP ownership**：
  - 首/续页都只消耗 #242 session 的一页一次；#242 `DirectoryHistorySession`
    的真实 Git session、pool Arc/lease、容量/TTL/budget 与同步取消/panic/
    poisoned fail-closed 语义全部保留。HTTP 层只在 session 上维护必要的
    `http_next_seq` 与 delivery metadata，不另建 Git session。
  - 非 terminal 首/续页响应持有 #242 exclusive continuation delivery
    reservation（`DirectoryHttpBodyGuard`）：handler 返回或 JSON 序列化不提交
    delivery/序号、不释放 pool ownership；chunked body 实际 poll 到 `None`
    时才 CAS 推进 `http_next_seq` 并 commit delivery。首请求共享 worker 打开
    阶段（`open_directory_history_ready` + `OpenedDirectoryHistory`）在 publish
    前构造 session Arc、预留 exclusive delivery、arm 已消费页 RAII guard、
    构造 token/JSON，之后才发布 exact session；不进行 publish 后再次可 panic
    的 clock lookup，因此任何 unwind/drop/失败只移除该 exact session（或
    未发布直接释放）并归还 reservation/pool/lease，不批量按 path/gen 取消、
    不依赖 TTL 兜底。直接未 poll 丢弃 response、pre-poll drop、mid-body
    client RST、body error/cancel 或 worker 返回后未交付都 fail closed 该
    owned session（mark terminal、非阻塞清理真实 history、精确移除该
    session），不阻塞 async runtime，不误删其它 session；queued/未开始取消
    仅释放预留，session/token 保持可重试且不跳页。
  - terminal 首/续页没有 active session 与 next token；响应本身仍持有
    captured generation pool ownership 到整个 body drop/RST/error，保证
    terminal frame 仍被客户端/失败读取时非默认 generation 不会被提前回收。
  - HEAD/其它方法、非法 query/pin/token 与所有 pre-admission 错误不推进序号、
    不消耗 session/token、不创建 pending/session/permit/lease；service drop
    回收所有 session/token/ownership，之后对应 token 为 410。
- **错误映射**：继续复用 #96 `directory_history_api_error`/既有 typed
  directory errors（`snapshot_mismatch` 409、`history_repository_unavailable`
  / `history_repository_unsupported` / `history_object_missing` /
  `snapshot_revision_unavailable` 409、`not_found` 404、Git unsupported 500、
  sanitized internal 500 等）；本层补充：`page_token` 非法语法 400
  `invalid_page_token`，未知/过期/跨实例/重启 410
  `directory_history_page_unavailable`，旧/重复/并发 409
  `directory_history_page_conflict`，篡改/绑定不符/跨类型 409
  `directory_history_page_mismatch`，目录 session cap 429
  `directory_history_pages_capacity_reached`，队列超时/no-idle 503 `busy` +
  `Retry-After: 1`，poisoned 500 `internal`；错误 envelope 保持闭集
  `{error,code,retryable}`。
- **真实测试**：新增 `crates/xref-server/tests/retained_http_directory_history_pages.rs`
  （6 项，真实本地 Git 2.53.0.windows.2，临时本地仓库/索引，禁止远程、
  不做外部探测）：
  1. `retained_http_directory_history_pages_real_git_oracle_parity_routes_pins_switch_and_readonly`：
     真实 clean Git A/B/C（merge 首父链、side-only 分支、目标目录/相邻前缀
     sibling `src/中文 空格+%2B目录` 与 `_extra`、根级 `topdir`、delete+
     recreate、C 后 live HEAD D + dirty/untracked、CURRENT 保持 C）；独立
     raw Git `rev-list --first-parent` + tree OID oracle 与 #95
     `open_directory_history_session_for_snapshot`/`DirectoryHistorySession`
     逐页 18 字段/bytes/budget parity；#96 standalone HTTP exact JSON/bytes
     对照（同代独立 service token 不互通）；新 26 路由（含显式 deadline
     sibling）和 pair 语法校验、旧 44 constructor 本路由 404；B default/A
     pin 下 A 初始非终页、default A↔B 切换后继续 A、B 文件可读、A
     `PoolStillReferenced`/cap2 满时 C `CapacityExceeded`、terminal 清理后
     release A lease0 并可加载 C；index/CURRENT/Git 只读指纹不变。
  2. `retained_http_directory_history_pages_strict_query_pins_head_tokens_cross_type_and_errors`：
     strict query（未知/重复/编码/缺参/非法 page_size/混用参数/空 token）400；
     pin 缺失/空白/错误/非驻留/前后空白 409 且先于 admission、无冷加载；非法
     path/缺失目录既有 typed 映射、leading-zero page_size；HEAD 首/续页 405
     `Allow: GET` 空 body、POST/PUT/DELETE/PATCH 405 且零副作用；token
     tamper/未来 seq/sid 伪造错误且不泄露 root/token；`fhp1`/`dhp1` 双向跨
     类型 409；standalone #96 与另一 service token 410；重复/terminal token
     409/410；只读指纹不变。
  3. `retained_http_directory_history_pages_budgets_ttl_capacity_shallow_and_errors`：
     scan cap 2 partial pages 与 #95 逐页 parity；active_sessions=1 容量 429
     零 admission、page_size 错误先于容量；replay conflict/terminal 410；
     idle timeout 与 max lifetime 注入 clock 过期 410 并清理 session；
     真实 shallow repo `shallow_repository` partial 全轮 parity/terminal
     flags；非 Git fixed root 409 `history_repository_unavailable` 无 session；
     只读指纹不变。
  4. `retained_http_directory_history_pages_queue_timeout_queued_cancel_no_idle_and_delayed_tokens`：
     单 worker/单 queue 真实 TCP：queue timeout 503 `busy` + `Retry-After:1`
     无 pending/session 泄漏；deterministic queued initial/continuation 取消
     只清 pending/不增加 execution 且同 token 可重试；queued 请求在 holder
     释放后执行捕获的 pinned A；checkout no-idle 503 后同 token 恢复；
     GateClock 有界 barrier 延迟旧 token：nonterminal 409 conflict（winner
     继续正常序列）、terminal 410 零额外 admission；真实 TCP queued RST 取消
     清理 pending/admission 无 session；只读指纹不变。
  5. `retained_http_directory_history_pages_body_gate_rst_prepoll_drop_concurrent_and_ownership`：
     同 cursor 并发 race 恰好一个 200 一个 409 conflict 且序列完整；确定性
     body gate 卡住非 terminal continuation 首帧：A `PoolStillReferenced`、
     C cap `CapacityExceeded`、B 可读、同 token 409 conflict，drain 后序号
     提交并继续 terminal；terminal 响应 body gate（session 已移除）仍持 A
     ownership，normal drain 与零延迟 client RST 均只在 body drop 后释放 A
     并可加载 C；pre-poll gate 下 initial/continuation original body 从未被
     poll 时零延迟 RST 触发 #242 fail-closed 清理、释放 A lease0 且 C 可
     load、旧 token 410、B 可读；positive pre-poll resume 正常提交全分页；
     direct Router 未 poll Response drop 清理 session/release A/C load；只读
     指纹不变。
  6. `retained_http_directory_history_pages_initial_handoff_clock_fault_cleanup_and_same_path_survivor`：
     独立注入 `now_ms` 单次故障（原 P2 第 3 次 HTTP lookup 位置）验证首请求
     只做 reserve/worker 两次 clock 读取、无 publish 后 clock lookup，正常
     交付 nonterminal 页并可继续原 token 至 terminal（A lease0/C load/B
     可读）；worker 阶段 clock panic 映射 typed 500 `internal` 且 active/
     pending=0、A release lease0、C load、B 可读；两个同 snapshot/同 path/
     同 page_size 的独立会话，丢弃会话1已消费未 poll 续页后仅该 exact
     session fail closed（旧 token 410），会话2 仍精确继续原 #95 oracle
     全序列，A 仍 held/C cap，terminal 后 release A/C load，只读指纹不变。
- **限制/未声称**：仅显式 opt-in retained 第二十六条
  `GET /api/v1/directory/history/pages` 薄适配；不默认启用、不接
  serve/AppState/CLI/MCP/Web/OpenAPI/schema/SQLite/索引格式、不提供公开
  监听/生产热切换/部署/自动 GC/跨进程 token 持久化/通用历史分页 API；
  嵌入调用方继续负责 loopback 监听与授权边界；session/token 为进程内存，
  service 重启后 token 按未知 410；不重做 #95/#96 Git 算法，也不代表 #34
  整体完成。

复现：

```bash
cargo test --locked -p xref-server --test retained_http_directory_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_service_directory_history -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_file_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_file_diff -- --test-threads=1
cargo test --locked -p xref-server --test retained_http_directory_history -- --test-threads=1
cargo test --locked -p xref-server --test directory_history_pages -- --test-threads=1
cargo test --locked -p xref-server --test retained_service_ownership -- --nocapture
cargo test --locked -p xref-server --test retained_service_pair_ownership -- --nocapture
cargo test --locked -p xref-server --test api_v1 -- --nocapture
```
