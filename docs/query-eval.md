# Opt-in Query AST 最小参考求值语义（#37 下一切片）

`xref_search::evaluate_query_ast` 只对已解析的 `QueryAst` v1 在有界内存小语料
上做参考求值；`docs/query-ast.md` 的解析契约保持不变。本切片**不接**
HTTP/CLI/trigram/UI，不新增符号字段、图或分页，也不声称端到端搜索已支持新语法。

## 输入与结果

- 输入语料 `&[EvalFile { path, text }]`，硬上限：
  - `MAX_EVAL_FILES = 64`；
  - `MAX_EVAL_FILE_BYTES = 64 KiB`（单个文件 `text.len()` UTF-8 字节）；
  - `MAX_EVAL_TOTAL_BYTES = 1 MiB`；
  - 重复路径、越界分别返回 typed `EvalError`，不静默截断。
- 仅返回 `matched=true` 的文件，按 path 字节序排序：
  `EvalResult { files: [EvalMatchedFile { path, hits: [EvalHit { start_byte,
  end_byte }] }] }`。`hits` 按 `(start_byte,end_byte)` 排序并去重；半开
  UTF-8 字节区间。
- 文件出现在结果中但 `hits=[]` 是合法状态，表示**文件级命中但没有文本命中
  证据**（见下）；未出现在结果中表示不匹配。不会伪造空文本命中或把过滤命中
  变成错误。
- 错误：`UnsupportedVersion`、`EmptyTextPattern`、`InvalidPathPattern`、
  `CorpusFileLimit`、`CorpusByteLimit`、`FileTooLarge`、`DuplicatePath`；
  以及 AST 结构/遍历/规划的安全错误：`AstNodeLimit`、`AstHeightLimit`、
  `AstValueByteLimit`、`UnknownFileId`、`AstInvariant`、
  `CandidatePlanStorage`。所有错误均为 typed `EvalError`，不靠 panic/assert 兜底。

## 谓词与层次

- **file/path 谓词 = 文件级**：`file:` 与 `path:` 是等价的文件路径谓词，使用
  与旧 `file:`/`-path:` 一致的大小写不敏感、未锚定 Rust regex 匹配整条文件
  `path`；从不匹配文件内容或 occurrence。非法 regex 返回 `InvalidPathPattern`。
  AST 保留字段名仅作来源信息，当前语义等价。
- **text 词 = occurrence 证据级，布尔真值按文件级组合**：literal/phrase 都是
  精确、大小写敏感、UTF-8 字节子串，返回非重叠最左匹配（例如 `aa` 在 `aaa`
  中只产生 `[0,2)`）；引号已由解析器剥离，phrase 不再做分词/空白归一化。
  v1 AST 没有 case 谓词，因此 AST v1 文本严格区分大小写；旧
  `parse_query`/Searcher 的大小写不敏感模式不变。
- **AND 是同文件任意行**：`Text("alpha") AND Text("beta")` 只要同一文件任意
  位置出现两者即为真；同一行、不同行都满足；**绝不跨文件**合并（A 文件有
  alpha、B 文件有 beta，两者都不因此匹配）。
- **OR/NOT 均为文件级布尔**：`OR` 任一分支为真；`NOT` 对整条子表达式的文件
  真值取反。`AND`/`OR` 混合按解析树的优先级/括号执行。
- **证据规则**：只收集在求值中实际为真分支内的**正向** `Text` occurrence：
  - `Text` 真：该词在该文件的全部非重叠出现；
  - `And` 真：左、右真分支证据并集；假则空；
  - `Or` 真：只并集真分支证据（纯 file 谓词分支贡献空）；假则空；
  - `Not` 无论真假都贡献空证据（否定词的出现不作为正向命中）。
  - 因此纯过滤 `file:src/`、纯否定 `NOT forbidden`、混合 OR 中纯过滤分支
    命中的文件、以及 double negation `NOT NOT alpha` 都返回空 `hits` 的合法
    文件级命中；`alpha AND NOT forbidden` 只返回 alpha 的出现。
- **不保证同一匹配单元/行内共现**：没有 overlap、行内或语法节点级关联；这
  是后续 evaluator 切片再扩展的范围。

## 32 层语法限制 vs AST 高度

`MAX_QUERY_AST_DEPTH = 32` 只限制解析语法嵌套（括号与 `NOT`）。旧解析器测试
已指出隐式 AND 链不受它限制：例如 45 个裸词合法且形成 44 层左深 AST；
程序化构造的树也可以更高。求值器使用显式工作栈的迭代遍历，不依赖递归深度，
也不把 32 当作 AST 高度上限。

程序化 AST（以及未来任何反序列化入口）另由共享 `validate_query_ast` 做
结构安全校验：`MAX_QUERY_AST_NODES = 4096`、`MAX_QUERY_AST_HEIGHT = 1024`
（root 深度为 1）、`MAX_QUERY_AST_VALUE_BYTES = 4096`（所有 `Text`/`File`
值的 UTF-8 字节总和）；超限分别返回 typed `AstNodeLimit`、`AstHeightLimit`、
`AstValueByteLimit`，非法 path regex 仍为 `InvalidPathPattern`。AST 形状保持
不变：`Expr::And/Or` 是二元非空结构，`Expr::Not` 必有操作数（不存在可构造的
“空列表/缺操作数” AST）；遍历栈不变量（缺操作数/额外结果等）若被违反返回
`AstInvariant` 而不是 `expect`/`assert!` panic。512 层左深 AST 仍在结构上限内
并继续有 evaluator 回归。

## 兼容性与测试

- `crates/xref-search/tests/query_eval.rs` 内置独立小型 oracle（独立递归求值、
  手写 UTF-8 字节边界 literal 扫描、独立路径模式匹配）与生产迭代求值器逐
  文件、逐 byte range 对拍完全一致，覆盖：同文件不同行、同一行、跨文件不
  合并、NOT/双 NOT、纯过滤、OR/AND 混合、引号 phrase、Unicode `猫/狗` 与
  `"猫 狗"`、大小写边界、重复 OR 去重。
- 具体断言还覆盖：`file:`/`path:` 等价文件级过滤、空证据合法命中、跨行
  AND 的完整证据排序、Unicode byte range、输入/深度/结构边界与 typed error。
- 旧模式不变：独立 legacy oracle 验证 `parse_query` 的大小写不敏感、文件级
  AND、`-foo` 字面、`-path:` 排除、`file:`/`path:` regex、phrase 仍保持原有
  语义；新增求值器不会改变旧入口。
- `cargo test -p xref-search` 覆盖库单测、解析集成与求值集成；未注册任何
  HTTP/CLI/trigram 入口。测试不硬编码通过条数，实际数量随测试套件输出。

## AST v1 最小候选规划（#37 后续库内切片）

`Searcher::plan_query_ast_candidates(&QueryAst) -> Result<AstCandidatePlan, EvalError>` 复用
现有不可变 trigram postings 与 path 列表，仅库内返回候选文件；候选不直接当结果，
不接 HTTP/CLI，不新增查询字段，不改 postings 格式。`plan_query_ast_candidates_with_budget`
允许测试/调用方传入 `AstPlannerBudget`；默认 `DEFAULT_AST_PLANNER_BUDGET` 只用于库内，
不等同于生产请求准入/调度预算。**默认预算只是安全网而非生产准入预算**：AOSP 规模
（约 200 万文件）会几乎每次查询都命中 `max_universe_files=100_000` 而恒定降级为
全文件标记（`full_scan=true, budget_hit=true`）；这保证绝不丢匹配，但 planner 在该
规模下没有收窄收益，需由 #36 调优预算后才接入生产入口。

- `AstCandidatePlan` 一次性定型，调用方不需要从 `full_scan` 猜原因：
  - `files: Option<Vec<String>>`：`Some(paths)` 是有限、排序去重的候选超集
    （约束证明无命中时可为 `Some([])`）；`None` 表示全部快照文件（**不物化**
    路径列表，避免百万文件下预算退化反而分配百 MB 列表）。
  - `full_scan = files.is_none()`；`budget_hit = degraded_reason.is_some()`。
  - 正常不可证明全扫描：`files=None, full_scan=true, budget_hit=false,
    degraded_reason=None`。
  - 预算耗尽：`files=None, full_scan=true, budget_hit=true,
    degraded_reason=Some(AstPlanDegradedReason { kind, limit, used })`；**绝不**
    返回截断的候选子集（那会静默丢匹配）。
- 预算（`AstPlannerBudget`，字段均可在测试中调低）：
  - `max_universe_files`（默认 100,000）：快照文件数上限；超过时不构造
    universe 集合，直接返回 `universe_files` 降级标记。
  - `max_file_regex_scans`（默认 1,000,000）：每个 `Expr::File` 节点按
    `快照文件数` 计一次路径扫描，累计超限返回 `file_regex_scans`。
  - `max_or_terms`（默认 256）：`Expr::Or` 二项节点数上限（每个节点计一个 OR
    项；超限返回 `or_terms`）。
  - `max_duplicate_terms`（默认 64）：整个 AST 中重复叶词（同类型同值）次数
    上限，超限返回 `duplicate_terms`。
  - `max_set_entries`（默认 200,000）：候选集合累计插入/合并条目上限，超限
    返回 `set_entries`。
  - 结构上限（`MAX_QUERY_AST_NODES=4096` / `MAX_QUERY_AST_HEIGHT=1024` /
    `MAX_QUERY_AST_VALUE_BYTES=4096`）是硬校验错误，见上文，不是降级预算。
- 抽象域：`Exact(file_ids)` 仅用于纯 path 表达式（文件级 regex 精确匹配）；
  `Superset(file_ids)` 来自 trigram postings（`candidate::literal`，>=3 字节 UTF-8
  字面/phrase；ASCII 折叠只扩大候选、不产生漏召回）；`All` 表示无可证明收窄。
  - `AND`：`Exact ∩ Exact` 仍 Exact；与 `All` 相交退化为 `Superset(Exact)`；
    `Exact ∩ Superset`/`Superset ∩ Superset` 为 Superset。
  - `OR`：任一 `All` 得 `All`；Exact 并集保持 Exact；其余为 Superset 并集。
  - `NOT`：仅对 `Exact` 求补集仍 Exact；对 `Superset`/`All` 只能返回 `All`。
  - 短词（<3 字节）、`NOT` 文本、含 `All` 的 OR 等不可证明分支得到正常
    `files=None` 全扫描标记；真正被约束证明为空来自必选 trigram postings 无
    命中（`eval_constraint` 返回空集），返回 `files=Some([])`/`full_scan=false`，
    不是 `Constraint::None` 分支（AST v1 `candidate::literal` 不可达该分支）。
  - 3×3 的 `AND`/`OR` 抽象域组合矩阵有独立穷举单测锁住。
- 无 panic 契约：planner/遍历栈的缺失操作数、额外结果（含防御性不变量，
  AST 形状本身仍是二元非空）返回 typed `AstInvariant`；未知 file id 映射返回
  `UnknownFileId`；regex 编译失败、空文本、结构超限均为 typed `EvalError`。
  pub planner 路径不使用 `expect`/`assert!`/`unwrap` 或越界索引。
- 复用现有 segments/doc_states：`eval_constraint` 会过滤被更新/删除的旧 posting，
  所以增量删除/改写文件后旧路径不会作为陈旧候选残留；已加载旧快照的 planner
  与 evaluator 都继续看到旧候选（有真实 re-plan/re-evaluate 回归）。
- 测试 `crates/xref-index/tests/ast_candidates.rs`（命令
  `cargo test -p xref-index --test ast_candidates`）覆盖：
  - 语料同时含普通文件、大小写碰撞、trigram 碰撞（含 abc/bcd/cde/def 但无
    abcdef）、UTF-8 中文、quoted phrase、短词、路径目录等；对每个查询输出
    candidates/actual 并断言 `actual ⊆ candidates`、排序去重、`full_scan`/
    `files=None`/`budget_hit`/`degraded_reason` 一致性；
  - 可收窄正例：`needle`（候选严格少于全文件集）、`abcdef`（候选含
    collision.txt+match.txt，actual 仅 match.txt，证明候选≠结果）、
    `file:src/ AND needle`、`file:docs/ OR ...`、`猫`/`"猫 狗"`/`"quoted phrase"`、
    `foo\ bar`（保留反斜杠字面，actual 空且不误报）；
  - 不能安全收窄反例：`NOT needle`、`ab`、`needle OR ab`、
    `NOT (needle OR file:docs/)` 均 `full_scan=true`、`files=None`、
    `budget_hit=false`；纯路径 `file:src/ OR file:docs/`、`NOT file:src/` 为
    Exact 并与 actual 相等；
  - 每种预算调低触发（universe/files regex/OR/duplicate/set entries）都断言
    `files=None + full_scan + budget_hit + degraded_reason(kind,limit,used)`，
    且 actual 仍为全文件超集；极端 fan-out（40 文件同一 Text）默认返回有限
    候选、调低预算退化为全扫描标记而非截断；
  - 随机 AST + 随机语料属性测试（多 seed、随机组合 Text/File/And/Or/Not）逐项
    验证 `actual ⊆ candidates`，并抽检强制低预算路径；深 AST（>32 层隐式 AND、
    512 层程序化左深链）、多代增量（旧/新 searcher 各自 planner+evaluator）、
    非 ASCII 大小写（Kelvin sign `K`、土耳其 `İ`/`i`）均有专门用例；
  - H1 typed error 用例（catch_unwind 断言不 panic）：超大值字节、超深、
    超节点数、非法 path regex、空文本、错误 version、未知 file id 映射与
    错误栈不变量（`crates/xref-index/src/search.rs` 单测，含抽象域 9 臂矩阵）。

## 最小 HTTP 入口（#59）

- 新增显式 opt-in `GET /api/v1/search/ast?q=...&snapshot_id=...`（见
  `docs/api-v1.md` 3.1），只接 text literal/phrase 与 `file:`/`path:` 谓词及
  `AND`/`OR`/`NOT`；旧 `/api/v1/search` 不变。#71 增加固定全序
  （path 升序→hit 位置升序；空 hit 文件为 1 个 file item）的 keyset 游标
  `limit`(默认/上限 500)+`cursor`（绑定规范化 AST blake3 digest、snapshot pin、
  plan mode、last_item 与 resume；损坏/版本/错 pin/错 query/错 plan mode
  typed 拒绝），响应 `next_cursor`/`partial`/`exhausted`；cap 截断可续，期限
  仍 typed 504 不可续；`complete=false` 仅表示本页不是全集（页满有下一页）或
  `truncated=true`（预算/cap 工作截断），不等于数据被丢弃，按 `next_cursor`
  续页；文件内续页携带 `file_context`（全量求值的正向贡献文本值 + 每
  contributor 已探测 `Next{start,end}`/`Exhausted` state + UTF-16 起点），续页
  直接用已探测 state 播种有序归并，不再为未消费的稀疏 literal 每页重扫尾部；
  消费命中后沿完整文本的 leftmost-first 非重叠链推进该 contributor 的 state，
  不按页边界重新对齐链（避免 `aba OR bab`/`aa OR a` 重复/漏报），保留完整文件
  AND/OR/NOT 真值、同起点不同结束与跨行/重叠命中；lookahead 命中不消费，留给
  下一页；UTF-16 位置增量推进，生成范围数按页上限+lookahead 有界。`file_context`
  为空/超限/不一致时忽略并回退整文件求值（不 400），编码侧不发不可用 context。
  不提供 offset、总数、相关度排序或 origin refs 变更。
- 复用 `parse_query_ast`、`CompiledQueryAst`（编译一次 path regex 的流式
  exact 语义，与 `evaluate_query_ast` 同一 `eval_expr_on_file` 实现）与
  `Searcher::plan_query_ast_candidates_with_budget`。返回 `files[{path,hits[]}]`
  文件级匹配（path-only/否定可空 hits）和精确字节/UTF-16 范围；不支持字段或
  语法 typed 400。
- 候选 planner 预算耗尽时返回 full-scan 回退，不物化全部路径列表、不静默
  漏报（仍评估全部候选文件）但强制 `complete=false`/`truncated=true`/
  `partial_reason="candidate_planner_budget_exhausted"`；评估有
  `MAX_AST_SCAN_FILES=10000` 硬上限与共享 search 5 s 执行期限，触达扫描上限即
  incomplete（`ast_scan_file_limit_reached`），期限触发 typed 504，均不报 complete。
  期限从请求进入（parse/compile/规划前）起算并检查前后节点及**所有 200 结果
  返回前**（覆盖最后一次评估期间到期与 cap 提前结束，单次 parse/compile/planner
  调用不中途抢占，planner 自身有预算）。空精确候选只做期限检查后直接返回空
  结果、不查询 `files` 表；有限候选只按候选路径经 `path_key` 唯一索引分块取
  `FileMeta`；full-scan 从已加载快照的 `(path,id)` 排序内存页分批读取，不做全表
  SQL/每请求全排序。无新分页/语义字段/UI。
- 真实 HTTP 测试：`cargo test -p xref-server --test search_ast -- --nocapture`
  用独立小语料 oracle 核对布尔/Unicode/path-only、不支持字段/pattern 稳定
  kind 400、非法 path regex 400、旧 pin 409、legacy `/search` 不变、低预算降级，
  并用改名 `files` 表 canary 证明空候选不触达文件表；
  `cargo test -p xref-server --lib search_ast -- --nocapture` 验证 300 文件
  full-scan 分页/扫描上限精确截断、期限覆盖 parse/规划前，用可注入 fake clock
  （无 sleep）验证有限候选与 full-scan cap 分支最后一次评估跨期限均返回 typed
  504（保留未过期对照），并验证 scan-cap 游标续页无重无漏与深页每页
  `scanned_files` 恒定（有限候选 11/10、full-scan 6/5）的深页工作量证据；
  `cargo test -p xref-index --lib file_metas_by_paths -- --nocapture` 验证候选
  路径批量查询使用 `path_key` 索引且保持输入顺序。

## 明确未交付

- 真实大语料性能/吞吐、生产并发调度与分页（AST 入口无分页）；
- regex/符号/语言/role/repo 等新字段、行内/overlap/语义节点组合；
- case 谓词、Unicode case folding、跨文件组合、全图遍历、UI 或证据高亮接入。
