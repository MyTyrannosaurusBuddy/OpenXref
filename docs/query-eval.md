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
  `CorpusFileLimit`、`CorpusByteLimit`、`FileTooLarge`、`DuplicatePath`。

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

## 兼容性与测试

- `crates/xref-search/tests/query_eval.rs` 内置独立小型 oracle（独立递归求值、
  手写 UTF-8 字节边界 literal 扫描、独立路径模式匹配）与生产迭代求值器在
  21 条查询上逐文件、逐 byte range 对拍完全一致，覆盖：同文件不同行、同一行、
  跨文件不合并、NOT/双 NOT、纯过滤、OR/AND 混合、引号 phrase、Unicode
  `猫/狗` 与 `"猫 狗"`、大小写边界、重复 OR 去重。
- 具体断言还覆盖：`file:`/`path:` 等价文件级过滤、空证据合法命中、跨行
  AND 的完整证据排序、Unicode byte range、输入/深度边界与 typed error。
- 旧模式不变：独立 legacy oracle 验证 `parse_query` 的大小写不敏感、文件级
  AND、`-foo` 字面、`-path:` 排除、`file:`/`path:` regex、phrase 仍保持原有
  语义；新增求值器不会改变旧入口。
- `cargo test -p xref-search`：库单测 41、解析集成 7、求值集成 7 全部通过；
  未注册任何 HTTP/CLI/trigram 入口。

## AST v1 最小候选规划（#37 后续库内切片）

`Searcher::plan_query_ast_candidates(&QueryAst) -> Result<AstCandidatePlan>` 复用
现有不可变 trigram postings 与 path 列表，仅库内返回候选文件；候选不直接当结果，
不接 HTTP/CLI，不新增查询字段，不改 postings 格式，生产工作预算另议：

- 抽象域：`Exact(file_ids)` 仅用于纯 path 表达式（文件级 regex 精确匹配）；
  `Superset(file_ids)` 来自 trigram postings（`candidate::literal`，>=3 字节 UTF-8
  字面/phrase；ASCII 折叠只扩大候选、不产生漏召回）；`All` 表示无可证明收窄。
  - `AND`：`Exact ∩ Exact` 仍 Exact；与 `All` 相交退化为 `Superset(Exact)`；
    `Exact ∩ Superset`/`Superset ∩ Superset` 为 Superset。
  - `OR`：任一 `All` 得 `All`；Exact 并集保持 Exact；其余为 Superset 并集。
  - `NOT`：仅对 `Exact` 求补集仍 Exact；对 `Superset`/`All` 只能返回 `All`。
  - 短词（<3 字节）、`NOT` 文本、含 `All` 的 OR 等不可证明分支使最终
    `full_scan=true`，且 `files` 显式列出全部快照文件（绝不返回空候选）。真正被
    约束证明为空（如必选 trigram 无 posting）才返回空候选且 `full_scan=false`。
- 复用现有 segments/doc_states：`eval_constraint` 会过滤被更新/删除的旧 posting，
  所以增量删除/改写文件后旧路径不会作为陈旧候选残留；已加载旧快照保持不变。
- 独立对拍测试 `crates/xref-index/tests/ast_candidates.rs`（**4/4 通过**，命令
  `cargo test -p xref-index --test ast_candidates -- --nocapture`）：
  - 语料同时含普通文件、大小写碰撞、trigram 碰撞（含 abc/bcd/cde/def 但无
    abcdef）、UTF-8 中文、quoted phrase、短词、路径目录等；对每个查询输出
    candidates/actual 并断言 `actual ⊆ candidates`、排序去重；
  - 可收窄正例：`needle`（candidate 3 < all）、`abcdef`（candidate 含
    collision.txt+match.txt，actual 仅 match.txt，证明候选≠结果）、
    `file:src/ AND needle`、`file:docs/ OR ...`、`猫`/`"猫 狗"`/`"quoted phrase"`、
    `foo\ bar`（保留反斜杠字面，actual 空且不误报）；
  - 不能安全收窄反例：`NOT needle`、`ab`、`needle OR ab`、
    `NOT (needle OR file:docs/)` 均 `full_scan=true` 且列出全部文件；纯路径
    `file:src/ OR file:docs/`、`NOT file:src/` 为 Exact 并与 actual 相等；
  - 增量：`a.txt/c.txt/gone.txt` 改写/删除且新增 `d.txt` 后重新 build，旧
    segment posting 被 doc_states 隐藏，新候选仅 `d.txt`、`uniqueword` 证明为空；
    已加载旧 searcher 仍看到旧候选；
  - typed error 与 evaluator 校验一致（错误 AST version、空文本、非法 path regex）。

## 明确未交付

- 入口接线、真实大语料执行与分页、生产工作预算/吞吐；
- regex/符号/语言/role 等新字段、行内/overlap/语义节点组合；
- case 谓词、Unicode case folding、跨文件组合、全图遍历或证据高亮接入。
