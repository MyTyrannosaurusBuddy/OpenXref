# Agent context 可控字段投影与紧凑证据离线可行性（#277）

本文件交付 #42/#277 的离线可行性测量：复用 #276 v2 已冻结的真实公开
Linux v6.12 `kernel/sched/` 七文件切片、A/B 固定快照和 12 个去重 raw response
body，研究两个显式、可控 opt-in 的 context 字段投影/紧凑证据表示是否能减少
#276 现有 context batch 的重复/包装字节，并与普通 GET/现有 context 同范围对拍。
本票只做离线设计与真实数据测量：不修改生产 HTTP/CLI/MCP/Web/API/schema、
不改写 #276 报告/任务/验证器，也不使用模型/付费 API/私有 AOSP。

## 方法与真实字节重算

工具：`tools/agent_context_projection.py`（离线投影/字节分解/三臂对拍）；验证器：
`tools/verify_agent_context_projection_report.py`；机器报告：
`docs/data/agent-context-projection-linux-v6.12-06ac8ac.results.json`
（schema `openxref-agent-context-projection-feasibility-v1`）。

- 输入只读 `docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json`
  （schema `openxref-agent-workflow-ab-benchmark-v2`，12 raw bodies；验证器同时
  重新运行 #276 v2 verifier，并保留历史 #160 verifier 兼容）。
- 只按 canonical compact UTF-8 JSON **实际 body bytes** 计数：请求 body 包含
  显式 projection 请求参数，响应包含投影后完整响应编码（含重算的
  `response_bytes`）；同时分列普通 GET、现有 context、候选离线表示三臂的
  request/response/total body bytes。不是 tokenizer/token 数，不做延迟或端到端
  性能声称。
- 先证明每个 context `item.data` 与对应普通 GET response body 的 UTF-8
  字节/SHA-256 完全相同：共 6 个唯一对（任务 1 file/xref；任务 2
  symbol_location/file/refs_page1/refs_page2），全部 `equal_bytes=true,
  equal_sha256=true`：544、1398、343、496、1466、1069 bytes。
- 精确拆分每个 context batch：`data_bytes`（成功 item.data 裸 body 之和）+
  `item_wrapper_and_framing_bytes`（`"items":`、数组/项 wrapper 与 `data` 键等）+
  `work_serialized_bytes`（含 `"work":` 键与 work 对象）+ `envelope_other_bytes`
  （其余顶层字段/括号/逗号）= 原始 response body bytes；`work_removal_delta_bytes`
  为仅删除 `work` 字段后的假想 raw body 差额（不是产品建议且响应 schema 会不完整）。

真实分解（每个 workflow 20 repeats 的 raw body/hash 完全相同，已核对）：

| 任务 | 普通 GET req+resp=total | 现有 context req+resp=total | context data / wrapper / work / envelope-other | 仅删 work 差额 | work 抵消完整 response/total 差额? |
|---|---:|---:|---:|---:|---|
| `search_select_file_xref` | 0 + 3,925 = **3,925 B** | 196 + 4,578 = **4,774 B** | 1,942 / 97 / 374 / 182 B | 375 B | 否：response 差 653→仍剩 278 B；total 差 849→仍剩 474 B |
| `prefix_location_file_refs_exact_pages` | 0 + 3,599 = **3,599 B** | 865 + 5,477 = **6,342 B** | 3,374 / 214 / 1,119 / 545 B | 1,122 B（3 batch） | 否：response 差 1,878→仍剩 756 B；total 差 2,743→仍剩 1,621 B |

即：**仅删除/关闭 work 一项仍无法抵消 context 相对普通 GET 的全部差额**，不能
靠隐藏 work 诊断冒充收益。

## 两种显式可控 opt-in 投影契约（默认关闭、离线派生）

两种模式请求均在原 `POST /api/v1/context` body 上增加
`"projection":"fields_v1"` 或 `"projection":"compact_evidence_v1"`；原
`snapshot_id`/`items`/坐标/参数不改，新 projection 字段的请求 body 字节计入
成本；默认输出保持原样，候选仅是离线表示，不假装是生产 API。两者都保留完整
context envelope、typed error wrapper、`work`/budget 摘要、固定 snapshot/pin、
源码原文行/路径/UTF-16 与 byte 坐标、symbol identity、origins、confidence/
confidence_scope、role、raw_symbol、rank/via、refs 全量 evidence tuples、
`complete`/`terminal`/`evidence_complete`/`evidence_budget_reached`/
`partial_reason`/ambiguous 状态以及真实 `next_cursor`；不使用自定义压缩/字典
编码，不删除任务所需 evidence，不在候选筛选/请求派生中使用隐藏 oracle。
两模式在 project/reconstruct 入口一致 fail closed：仅支持 `file`/`xref`/`refs`/
`symbol_location` 成功 item（其他 item 类型或错误包装不假装支持）；每个成功
item 的 `item.data.snapshot_id` 必须存在、为非空字符串且等于已校验的
envelope/expected pin，嵌套 pin A/B 混用、缺失/null/错误类型均 typed 拒绝；
必需路径/坐标/行/证据/provenance 字段缺失也拒绝，重建不会掩盖源数据缺失
（入口校验同时作用在原始与投影 body 上）。

- **`fields_v1`（显式字段省略 + 可重建安全去重）**：
  - 安全去重（可确定性重建）：`item.data.snapshot_id`（从 envelope snapshot_id
    重建）；xref target 的 `definitions`/`locations` 仅在确为 `[definition]`
    单元素且相等时移除（重建为 `[definition]`）。
  - 调用方显式 opt-in 省略的 convenience 字段：`xref.refs_endpoint`、
    `xref.refs_for`（不是证据/身份/provenance，`primary_symbol_id` 与 target
    `symbol_id` 保留）。
- **`compact_evidence_v1`（紧凑证据投影）**：在 `fields_v1` 的安全去重基础上，
  仅对满足全部保守条件的 refs 单证据冗余 summary scalars（`status`/`relation`/
  `confidence`/`confidence_scope`/`target_rank`/`target_symbol_id`）省略，并从
  完整保留的 evidence tuple 确定重建。保守条件是：refs item 为
  `evidence_complete=true`、`evidence_budget_reached=false`、
  `partial_reason=null`，且是 `complete=true` 或带真实字符串 `next_cursor` 的
  非终止续页（真实首次页码 `complete=false, terminal=false` 属于续页而非部分
  证据）；同时该 reference 恰有 1 个 resolved/primary evidence tuple、
  `via_alias=false`、`origins == [evidence.origin]` 单 origin、
  `untargeted_origins=[]`、`primary_conflict=false`、`primary_is_final=true`、
  `evidence_partial=false`、`partial_reason=null`、`candidates_truncated=false`，
  且 summary scalars 与 tuple 逐字段相等。任何 alias（`via_alias=true`）、
  untargeted origin、多 origin、多 evidence、`primary_conflict=true`、
  partial/预算未完成/不完整页、mixed/非 resolved 关系、或歧义 xref 都完全不
  裁剪 summary scalars 或 evidence；重建/等价检查对伪造的不合规省略也 fail
  closed（测试逐字段覆盖这些边界及真实 `refs1:` 续页）。

## 真实三臂字节结果（请求参数与响应编码均计入）

| 任务 | 模式 | 请求 body B | 响应 body B | 总 body B | vs 普通 GET | vs 现有 context |
|---|---|---:|---:|---:|---:|---:|
| `search_select_file_xref` | 现有 context | 196 | 4,578 | 4,774 | +849 | — |
| | `fields_v1` | 221 | 3,965 | 4,186 | **+261** | **-588** |
| | `compact_evidence_v1` | 231 | 3,965 | 4,196 | **+271** | **-578** |
| `prefix_location_file_refs_exact_pages` | 现有 context | 865 | 5,477 | 6,342 | +2,743 | — |
| | `fields_v1` | 940 | 5,341 | 6,281 | **+2,682** | **-61** |
| | `compact_evidence_v1` | 970 | 5,071 | 6,041 | **+2,442** | **-301** |

- 两个候选确实通过安全去重/显式省略减少了现有 context 的响应字节（任务 1
  -613 B response；任务 2 `fields_v1` -136 B、`compact_evidence_v1` -406 B
  response），但计入显式 projection 请求参数（每个 context POST +25 B /
  +35 B）后，总 body 仍比普通 GET 多：任务 1 +261/+271 B，任务 2
  +2,682/+2,442 B。
- **结论：`do_not_implement`（不建议为这两个冻结工作流新增生产投影
  API/schema）**。原因：现有 context batch 的 item wrapper/envelope/work
  固定开销与 POST projection 请求成本超过可安全去重/省略的字段总量；保留所有
  任务所需证据、provenance/confidence/continuations/budget 后，普通 GET 仍是
  最小实际 body 表示，且收益若只来自隐藏 work 会被验证器拒绝。若未来扩展任务
  包含更大/更多重复的 context items，可用同一离线工具与 verifier 重新评估，
  当前不提出生产切片。
- 以上是字节代理结论，不声称 LLM token 数/savings 或延迟收益，也不改写
  #276 报告。

## 证据等价、边界与正/负控

- 对每个任务/模式重建候选 context 响应并与原 #276 原始 body 对比：
  `safe_reconstruction_equal`、完整 envelope/work/limits 保留、items
  wrapper/error 保留、provenance/confidence/origins 保留、refs cursor/续页保留、
  frozen Git/manifest oracle evidence 保留、候选请求参数仅来自实际 phase-1
  派生结果且未注入 oracle；报告逐项给出 checks 与 `all_checks_passed=true`。
- 合成边界测试覆盖：空结果数组（hits/lines/targets/references 为空）、合法
  partial/预算中止（`complete=false`/`limit_status.hit=true`/typed error 保留，
  不伪装成功）、ambiguous xref（多 target/多定义不裁剪）、typed error item、
  refs 真实 `refs1:` cursor 首次/续页、同名/多 origin/多 evidence（不丢
  summary/evidence）、alias/untargeted/单 target 多 origin/primary_conflict/
  mixed relation/item 级 `evidence_complete=false`/预算达到与 partial 边界
  （不丢 summary/evidence）、budget/work 信息不可丢、wrong pin 与嵌套 item
  pin A/B、缺失/null/错误类型 snapshot identity、不支持 item 类型、缺失必需
  provenance 的入口/重建 typed 拒绝。
- 验证器先按工具重算完整 expected 报告，再逐键给出既有 typed diagnostic，
  最后对完整 JSON 结构/键集/值/类型做严格递归比较；结论中任何未授权额外声称
  （如 `latency_improvement_pct`、`performance` 文本）或任意嵌套未知字段都会被
  typed 拒绝，不能靠未改动真实 bytes/hash 夹带虚构 claim。其余负控拒绝：源
  #276 报告 canonical hash/raw body hash/长度篡改、wrong pin、投影后 hash
  伪造、裁剪关键证据（如 file lines/refs cursor）、删除 provenance/partial/
  budget/continuation 检查、把 projection 请求参数漏计、隐藏/删除 work 冒充
  收益、候选请求 oracle 注入、篡改投影契约（省略 work/删 lines）、虚构 token
  savings/LLM token claims、私有宿主/temp 绝对路径泄漏、结论/三臂字节算术
  伪造；测试同时确认真实归档报告正控、#276 v2 报告/verifier 与旧 #160
  verifier 仍通过。
- 生产代码（Rust/Web/API/schema/index）零改动；#276 原始报告/任务/验证器未改；
  新增工具/验证器/报告/文档/测试与 CI package job 测试步骤。

## 复跑命令

```bash
# 从 #276 v2 归档 raw bodies 离线重算（拒绝覆盖已有输出）
python3 tools/agent_context_projection.py \
  --source-report docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json \
  --tasks tools/agent-workflow-ab.tasks.json \
  --corpus-manifest docs/data/linux-v6.12-sched.manifest.json \
  --out <new-report.json>

python3 tools/verify_agent_context_projection_report.py \
  --report docs/data/agent-context-projection-linux-v6.12-06ac8ac.results.json

python3 tools/test_agent_context_projection.py -v

# 既有 #276/#160 回归
python3 tools/verify_agent_workflow_ab_report.py \
  --report docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json
python3 tools/verify_mcp_real_project_report.py \
  --report docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json
```

本机实际执行结果：

```text
$ python tools/test_agent_context_projection.py -v
Ran 20 tests in 3.002s
OK

$ python tools/verify_agent_context_projection_report.py --report docs/data/agent-context-projection-linux-v6.12-06ac8ac.results.json
{"schema": "openxref-agent-context-projection-report-verification-v1", "ok": true, "status": "success",
 "projection_mode_count": 2, "raw_response_bodies_count": 12, "source_report_verified": true,
 "recommendation": "do_not_implement",
 "any_candidate_beats_plain_get_total_body_bytes": false,
 "any_candidate_beats_existing_context_total_body_bytes": true}
```

## 限制与未声称事项

- 仅覆盖 #276 冻结的两个 Linux v6.12 `kernel/sched/` 工作流和 12 个真实 raw
  bodies；不声称全 API 能力、所有 context item kind 或其它语料/规模的收益。
- 字节是 canonical UTF-8 JSON body 代理，不含 HTTP headers、TCP/TLS 或模型
  tokenizer 成本；不做端到端延迟/SLO/LLM 推理质量或 token savings 声称。
- L1 tree-sitter heuristic 证据只按 raw Git/manifest 冻结坐标/行/引用对拍，
  不提升为语义真值；候选不修改生产默认输出，所有投影仅离线可行性研究，结论
  为当前不建议实现；若未来扩展立项需重新走独立验证与向后兼容设计。
