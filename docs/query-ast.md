# Opt-in Query AST （#37 解析契约切片）

`xref_search::parse_query_ast` 是**显式 opt-in** 的版本化查询 AST 解析入口；
旧 `xref_search::parse_query` 保持原行为不变。当前只交付解析/合约与测试：

- 没有注册 HTTP/CLI 入口；
- 没有接 evaluator、trigram 候选规划或任何端到端搜索结果；
- AST 仅表达结构化条件，不代表这些条件已经在搜索中执行。

## 语法与优先级

从左到右、优先级从高到低：

```text
or       := and ( "OR" and )*                 // 左结合
and      := not ( ["AND"] not )*              // 左结合；相邻表达式是隐式 AND
not      := "NOT" not | primary
primary  := "(" or ")" | term
term     := literal | phrase | file/path 条件 | 旧 "-path:"/"-file:" 取反
```

- `AND` / `OR` / `NOT` 仅在不加引号、不被字段/转义包含的**大写裸词**时是
  运算符；小写 `and/or/not`、引号内 `"AND"`、字段值 `file:AND`、转义
  `\AND` 都是普通文本。
- 相邻表达式（如 `foo bar`、`a NOT b`、`a (b OR c)`）等价于 `AND`，用于
  保持旧默认文本 `foo bar` 的语义。
- `NOT` 绑定高于 `AND`，`AND` 高于 `OR`；`AND`/`OR` 左结合，括号分组在 AST
  中体现为树结构。
- `file:` / `path:` 是 file-level 条件，AST 保留原始字段名；`literal` /
  `phrase` 是 occurrence-level 文本词。二者语义（尤其 file-level 与
  occurrence-level 的最终求值）留待单独验收。
- 引号与反斜杠保持旧解析器含义：只有最外层引号被剥离并标记 `phrase`；
  反斜杠保护下一个字符不参与空白/引号/括号/字段分隔，但反斜杠本身保留在
  值文本中（不转换 `\n` 等转义序列）。括号在引号/转义之外是结构符号。
- 旧 `-foo` 仍是无字段冒号的字面词 `-foo`；旧 `-path:x` / `-file:x` 解析为
  显式 `NOT (path:x)` / `NOT (file:x)`；带未支持字段语法的 `-lang:c` 同样
  明确报 `unsupported_field`，不会静默降级为文本。
- 旧 `lang:`、`sym:`、`case:` 等未支持字段和 `/regex/` 显式返回 typed
  error，绝不静默忽略或降级成字面词。未加引号/转义的 `field:value`（字段名
  为 ASCII 标识符形状）被视为字段语法；`std::vector` 这类文本需写成
  `"std::vector"` 或 `std\:vector`。

## 版本、限制与 typed error

- `QueryAst { version: QUERY_AST_VERSION (=1), root: Expr }`。
- AST 节点：`And{left,right}`、`Or{left,right}`、`Not{inner}`、
  `Text{pattern: literal|phrase, value}`、`File{field: file|path, value}`；
  `Expr` 可序列化为 JSON 供 golden 对拍。
- 输入上限 `MAX_QUERY_AST_INPUT_BYTES = 4096` UTF-8 字节；嵌套深度上限
  `MAX_QUERY_AST_DEPTH = 32`，每层括号或 `NOT` 计一层。超限分别返回
  `InputTooLong` / `NestingTooDeep`。
- `QueryAstError` 为 typed error，带稳定 `kind()` 与字节 `offset()`：
  `unexpected_token`、`unexpected_end`、`empty_query`、`empty_group`、
  `unclosed_group`、`unexpected_closing_paren`、`unterminated_quote`、
  `unterminated_regex`、`unsupported_field`、`empty_field_value`、
  `unsupported_pattern`、`input_too_long`、`nesting_too_deep`。

## 兼容性与测试

- `crates/xref-search/tests/query_ast.rs` 对照旧解析器验证：旧默认文本
  `foo bar`、`-foo`、`-path:`/`-file:`、引号/反斜杠、旧 regex/字段解析及旧
  宽容降级均未变化；新 AST 对支持子集给出相同文本值。`lang:`/`sym:`/`case:`
  与 `/regex/` 在旧解析器保持原行为，在新入口明确报错。
- `crates/xref-search/tests/golden/query_ast.json` 是 AST golden，覆盖运算符
  优先级/结合性/括号、同文本在字段与字面（`file:needle` vs
  `"file:needle"` vs `file\:needle`）、关键词边界、引号/转义，以及空分组、
  未闭合括号、非法运算符序列、未终止引号等错误与 offset。
- 输入长度 4096/4097 字节（含多字节 UTF-8）与深度 32/33 边界有独立测试。

## 明确未交付

- HTTP/CLI 入口与 capabilities 暴露；
- 真实 Searcher/trigram 接线、端到端搜索、分页/排序。

下一切片的最小参考求值语义（file/path 文件级、文本 AND 同文件任意行、
NOT/纯过滤/混合 OR 证据规则、独立 oracle 对拍与迭代遍历）见
`docs/query-eval.md`；它仍是仅库内的参考求值，不改变旧入口。
