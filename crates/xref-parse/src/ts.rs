//! tree-sitter driven extraction of definitions, references and includes.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Parser, Query, QueryCursor};
use xref_core::{Language, RefKind, SymbolKind};

use crate::langs::{config_for, is_ident_kind, is_scope_kind};
use crate::parsed::{Include, ParsedFile, ParsedRef, ParsedSymbol, Pos};

/// Parse one file. Returns an empty result for unsupported languages.
pub fn parse_file(lang: Language, source: &[u8]) -> ParsedFile {
    if lang == Language::Mig {
        return crate::mig::parse(source);
    }
    let Some(cfg) = config_for(lang) else {
        // Parser unavailable: leave `lang` absent so the index summary can
        // distinguish a hard parse failure from a legal zero-symbol file.
        return ParsedFile::default();
    };
    let mut out = ParsedFile {
        lang: Some(lang),
        ..Default::default()
    };
    let mut parser = Parser::new();
    if parser.set_language(&cfg.ts).is_err() {
        return ParsedFile::default();
    }
    let Some(tree) = parser.parse(source, None) else {
        return ParsedFile::default();
    };
    let root = tree.root_node();
    if root.has_error() {
        out.errors = 1;
    }
    let Some(query) = query_for(lang) else {
        return ParsedFile::default();
    };

    // C/C++ tags are not ordinary declarations: `struct S *p;` may introduce
    // S or merely use an earlier tag, and prototype-local tags are distinct
    // from file-scope tags. Classify tag specifiers once in source order so a
    // use never becomes a phantom definition.
    let tag_context = if matches!(lang, Language::C | Language::Cpp) {
        Some(TagContext::build(root, source, lang))
    } else {
        None
    };
    let function_macros = if matches!(lang, Language::C | Language::Cpp) {
        function_like_macros(root, source)
    } else {
        FunctionMacros::default()
    };

    let mut def_positions: HashSet<(u32, u32)> = HashSet::new();
    let mut seen: HashSet<(u32, u32, String, String)> = HashSet::new();
    // Enclosing scope paths are computed once per scope node.
    let mut scope_cache: HashMap<(usize, usize), Option<String>> = HashMap::new();

    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, root, source);
    while let Some(m) = matches.next() {
        let mut main: Option<(Node, bool, String)> = None;
        let mut name_cap: Option<(String, Node)> = None;
        for cap in m.captures {
            let cname = query.capture_names()[cap.index as usize];
            if cname == "name" {
                if let Ok(text) = cap.node.utf8_text(source) {
                    name_cap = Some((text.to_string(), cap.node));
                }
            } else if let Some(rest) = cname.strip_prefix("definition.") {
                main = Some((cap.node, true, rest.to_string()));
            } else if let Some(rest) = cname.strip_prefix("reference.") {
                main = Some((cap.node, false, rest.to_string()));
            }
        }
        let Some((node, is_def, kind)) = main else {
            continue;
        };
        // A bodyless tag specifier that refers to an existing tag is a use,
        // not a declaration. Leave the type_identifier reference query in
        // place; do not create a symbol or a def position.
        let tag_info = tag_context.as_ref().and_then(|context| context.info(node));
        if tag_info.is_some_and(|info| info.is_use) {
            continue;
        }
        // Respect an explicit member declarator (`struct Foo f{};`,
        // `struct ns::Foo other;`, `struct Foo *p{};`). A tag-only
        // declaration has no declarator and a tag-specifier type. Truncated
        // macro captures (`... MACRO("x")`) end with `)`; the nested real
        // field capture owns the member name.
        let mut member_decl = None;
        if is_def && kind == "field" && node.kind() == "field_declaration" {
            let declarator = node.child_by_field_name("declarator");
            let tag_type = node.child_by_field_name("type").is_some_and(|type_node| {
                matches!(
                    type_node.kind(),
                    "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier"
                )
            });
            let text = node.utf8_text(source).unwrap_or("").trim_end();
            if declarator.is_none() && tag_type {
                continue;
            }
            // A standalone decorator after a complete method
            // (`virtual int f(int) APPLE_KEXT_OVERRIDE;`) is parsed as a bare
            // field_declaration. It is not a member type. A bare name after a
            // macro-shaped declaration (`... XNU_PTRAUTH_SIGNED_PTR(...)
            // itk_settable_self;`) is the real field and stays.
            if declarator.is_none() && matches!(lang, Language::C | Language::Cpp) {
                let mut previous = node.prev_sibling();
                while previous.is_some_and(|node| node.kind() == "comment") {
                    previous = previous.unwrap().prev_sibling();
                }
                if previous.is_some_and(|previous| {
                    previous.kind() == "field_declaration"
                        && declared_method(previous, source).is_some()
                }) {
                    continue;
                }
            }
            // Truncated macro decorators end at the closing parenthesis. The
            // nested/next node owns the real declarator; publishing the macro
            // name as a Field would be noise. Real member functions with a
            // typed parameter list are kept by `is_function_declaration` even
            // when they end at `)` (e.g. a trailing APPLE_KEXT_OVERRIDE).
            if text.ends_with(')')
                && !(is_function_declaration(node, lang) && declarator_has_real_signature(node))
            {
                continue;
            }
            if matches!(lang, Language::C | Language::Cpp) {
                member_decl = member_declaration(node, source, &function_macros);
            }
        }
        let (name, name_node) = if let Some(decl) = &member_decl {
            (decl.name.clone(), decl.name_node)
        } else {
            match name_cap {
                Some(n) => n,
                None if is_def
                    && matches!(lang, Language::C | Language::Cpp)
                    && node.kind() == "function_definition" =>
                {
                    // Macro-decorated definitions are not guessed: the strict
                    // chain must prove the name.
                    match function_name_strict(node, source) {
                        Some(n) => n,
                        None => continue,
                    }
                }
                None if is_def
                    && matches!(lang, Language::C | Language::Cpp)
                    && node.kind() == "parameter_declaration" =>
                {
                    // `void f(thread_t)` / `void f(thread_t *)` have a type but
                    // no parameter name. ident_node's fallback would pick the
                    // type identifier and publish a bogus variable definition
                    // that shadows the type alias in the same header.
                    match parameter_declarator_name(node, source) {
                        Some(n) => n,
                        None => continue,
                    }
                }
                None if is_def => match ident_node(node, source) {
                    Some(n) => n,
                    None => continue,
                },
                None => match node.utf8_text(source) {
                    Ok(t) => (t.to_string(), node),
                    Err(_) => continue,
                },
            }
        };
        if name.is_empty() || name.len() > 256 {
            continue;
        }
        let pos = pos_of(name_node);
        if !seen.insert((pos.line, pos.col, name.clone(), kind.clone())) {
            continue;
        }

        if is_def {
            let forward = tag_info
                .map(|info| info.forward)
                .unwrap_or_else(|| is_type_forward_declaration(node));
            let scope = if tag_info.is_some() {
                tag_symbol_scope(node, source, lang)
            } else {
                scope_path(node, source, lang)
            };
            let (sym_kind, declaration) = if let Some(decl) = &member_decl {
                if decl.function {
                    (SymbolKind::Function, true)
                } else {
                    (SymbolKind::Field, false)
                }
            } else if is_function_declaration(node, lang) {
                (SymbolKind::Function, true)
            } else if forward {
                (symbol_kind(&kind), true)
            } else {
                (symbol_kind(&kind), false)
            };
            let is_local = nearest_scope_is_function(node, source, lang)
                || scope
                    .iter()
                    .any(|segment| segment.starts_with("<prototype@"));
            def_positions.insert((pos.line, pos.col));
            out.symbols.push(ParsedSymbol {
                name,
                kind: sym_kind,
                pos,
                container: scope.last().cloned(),
                scope,
                signature: signature_of(node, source),
                params: if let Some(decl) = &member_decl {
                    decl.params.clone()
                } else {
                    params_of(node, source)
                },
                internal_linkage: matches!(lang, Language::C | Language::Cpp)
                    && cpp_internal_linkage(node, source),
                is_local,
                declaration,
            });
        } else {
            // Reference scopes are not used for candidate ranking; only the
            // unambiguous enclosing scope path is recorded.
            let rk = if kind == "type" {
                RefKind::Type
            } else {
                ref_kind(node)
            };
            let mut enclosing = enclosing_key(node, source, lang, &mut scope_cache);
            if rk == RefKind::Type {
                if let Some(binding) = tag_context
                    .as_ref()
                    .and_then(|context| context.binding_for(node))
                {
                    if !binding.is_empty() {
                        enclosing = Some(crate::parsed::encode_scope(binding));
                    }
                }
            }
            out.refs.push(ParsedRef {
                name: name.clone(),
                kind: rk,
                pos,
                scope: Vec::new(),
                enclosing_key: enclosing,
                unsupported: is_dynamic_member(node)
                    || (matches!(lang, Language::C | Language::Cpp)
                        && is_c_syntax_reference(node, &name, &kind)),
            });
        }
    }

    // A token that is both a definition and a reference is a definition.
    out.refs
        .retain(|r| !def_positions.contains(&(r.pos.line, r.pos.col)));

    // A token can be matched by several queries (e.g. identifier and
    // type_identifier). Keep one reference per position and prefer the more
    // specific kind over a plain reference.
    let mut seen_ref: HashMap<(u32, u32, String), usize> = HashMap::new();
    let mut deduped: Vec<ParsedRef> = Vec::new();
    for r in out.refs.drain(..) {
        let key = (r.pos.line, r.pos.col, r.name.clone());
        match seen_ref.get(&key) {
            Some(&i) => {
                if deduped[i].kind == RefKind::Reference && r.kind != RefKind::Reference {
                    deduped[i].kind = r.kind;
                }
            }
            None => {
                seen_ref.insert(key, deduped.len());
                deduped.push(r);
            }
        }
    }
    out.refs = deduped;

    out.includes = extract_includes(lang, root, source);
    out
}

fn query_for(lang: Language) -> Option<&'static Query> {
    static CACHE: OnceLock<HashMap<Language, Query>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        for l in [
            Language::C,
            Language::Cpp,
            Language::Java,
            Language::Python,
            Language::JavaScript,
            Language::TypeScript,
            Language::Tsx,
            Language::Rust,
        ] {
            if let Some(cfg) = config_for(l) {
                match Query::new(&cfg.ts, cfg.query) {
                    Ok(q) => {
                        map.insert(l, q);
                    }
                    Err(e) => eprintln!("xref-parse: query for {l} failed to compile: {e}"),
                }
            }
        }
        map
    });
    cache.get(&lang)
}

fn pos_of(node: Node) -> Pos {
    let s = node.start_position();
    let e = node.end_position();
    Pos {
        line: s.row as u32 + 1,
        col: s.column as u32 + 1,
        end_line: e.row as u32 + 1,
        end_col: e.column as u32 + 1,
        start_byte: node.start_byte() as u32,
        end_byte: node.end_byte() as u32,
    }
}

/// Find the defining identifier of a declaration node.
fn ident_node<'a>(node: Node<'a>, source: &[u8]) -> Option<(String, Node<'a>)> {
    if is_ident_kind(node.kind()) {
        if let Ok(t) = node.utf8_text(source) {
            if !t.is_empty() {
                return Some((t.to_string(), node));
            }
        }
    }
    // Prefer explicit fields that name a declaration.
    for field in ["name", "declarator", "type"] {
        if let Some(child) = node.child_by_field_name(field) {
            if let Some(found) = ident_node(child, source) {
                return Some(found);
            }
        }
    }
    // Fallback: first identifier-ish child (bounded depth via recursion).
    // Parenthesized declarators (`int (*cb)(int);`) don't expose their inner
    // pointer as a named `declarator` field, so descend explicitly.
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if is_ident_kind(child.kind()) {
            if let Ok(t) = child.utf8_text(source) {
                if !t.is_empty() {
                    return Some((t.to_string(), child));
                }
            }
        }
        if matches!(
            child.kind(),
            "parenthesized_declarator"
                | "pointer_declarator"
                | "array_declarator"
                | "function_declarator"
                | "reference_declarator"
                | "abstract_pointer_declarator"
        ) {
            if let Some(found) = ident_node(child, source) {
                return Some(found);
            }
        }
    }
    None
}

/// Name of a C/C++ parameter's declarator, only when the declarator actually
/// declares a named identifier. Abstract parameter declarators (`thread_t *`,
/// `void (*)(int)`) and type-only parameters (`struct Foo`, `thread_t`) have
/// no variable to define; their type tokens stay references.
fn parameter_declarator_name<'a>(node: Node<'a>, source: &[u8]) -> Option<(String, Node<'a>)> {
    let declarator = node.child_by_field_name("declarator")?;
    let (name, name_node) = ident_node(declarator, source)?;
    if name_node.kind() != "identifier" {
        return None;
    }
    Some((name, name_node))
}

/// Enclosing named scopes, outermost first.
/// Strict function name from a declarator chain. Returns `None` when the
/// chain contains something we cannot interpret, e.g. a macro parsed as the
/// function name with the real name as a call argument.
fn function_name_strict<'a>(node: Node<'a>, source: &[u8]) -> Option<(String, Node<'a>)> {
    let mut cur = node.child_by_field_name("declarator");
    while let Some(n) = cur {
        match n.kind() {
            "identifier"
            | "field_identifier"
            | "type_identifier"
            | "namespace_identifier"
            | "property_identifier" => {
                let text = n.utf8_text(source).ok()?.to_string();
                return Some((text, n));
            }
            // Out-of-class definitions: `void S::f() {}`, `void n::S::f() {}`.
            // Walk to the innermost name: the outer identifier's name field is
            // itself a qualified identifier for nested qualifiers.
            "qualified_identifier" => {
                let mut name_node = n.child_by_field_name("name")?;
                while name_node.kind() == "qualified_identifier" {
                    name_node = name_node.child_by_field_name("name")?;
                }
                let text = name_node.utf8_text(source).ok()?.to_string();
                return Some((text, name_node));
            }
            // Destructors and operators keep their declared spelling.
            "destructor_name" | "operator_name" | "operator_cast" => {
                let text = n.utf8_text(source).ok()?.to_string();
                return Some((text, n));
            }
            "pointer_declarator"
            | "function_declarator"
            | "parenthesized_declarator"
            | "array_declarator"
            | "reference_declarator" => {
                if n.kind() == "function_declarator" {
                    let mut cursor = n.walk();
                    if n.children(&mut cursor)
                        .any(|c| matches!(c.kind(), "call_expression" | "ERROR"))
                    {
                        return None;
                    }
                }
                cur = n.child_by_field_name("declarator");
            }
            _ => return None,
        }
    }
    None
}

/// Name and function-ness of one scope node, using the conservative rules.
/// The single source of truth for scope paths, enclosing keys and is_local.
fn scope_of_node(node: Node, source: &[u8], lang: Language) -> Option<(String, bool)> {
    if node.kind() == "function_definition" && matches!(lang, Language::C | Language::Cpp) {
        // Never guess a function name from a macro-decorated definition. If
        // the strict chain cannot prove it, use an anonymous identity derived
        // from the same AST node.
        let name = match function_name_strict(node, source) {
            Some((name, _)) => name,
            None => format!("<anon@{}>", node.start_byte()),
        };
        return Some((name, true));
    }
    if is_scope_kind(lang, node.kind()) {
        let (name, _) = ident_node(node, source)?;
        // ident_node may pick a return type for odd nodes; only keep
        // plausible identifiers.
        if name.contains(' ') || name.contains('\n') {
            return None;
        }
        return Some((name, is_function_scope(node.kind())));
    }
    None
}

/// Named scopes enclosing `node`, outermost first, with whether each is a
/// function. This single helper feeds scope paths, enclosing keys and
/// `is_local`, so they cannot disagree.
fn scope_chain(node: Node, source: &[u8], lang: Language) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "function_definition" && matches!(lang, Language::C | Language::Cpp) {
            // A function contributes its own name, and an out-of-class
            // definition also contributes its qualifier (`S::f` -> S then f).
            let name = match function_name_strict(n, source) {
                Some((name, _)) => name,
                None => format!("<anon@{}>", n.start_byte()),
            };
            out.push((name, true));
            if lang == Language::Cpp {
                if let Some(prefix) = qualified_scope_prefix(n, source) {
                    // Collected inner-to-outer; the final reverse puts the
                    // qualifier before the function name.
                    for seg in prefix.into_iter().rev() {
                        out.push((seg, false));
                    }
                }
            }
        } else if let Some(x) = scope_of_node(n, source, lang) {
            out.push(x);
        }
        cur = n.parent();
    }
    out.reverse();
    out
}

fn scope_path(node: Node, source: &[u8], lang: Language) -> Vec<String> {
    let mut path: Vec<String> = scope_chain(node, source, lang)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    // `scope_chain` starts at the parent, so the node itself is not included:
    // an out-of-class definition contributes its qualifier as its scope.
    if lang == Language::Cpp && node.kind() == "function_definition" {
        if let Some(prefix) = qualified_scope_prefix(node, source) {
            path.extend(prefix);
        }
    }
    path
}

/// Qualifier segments of an out-of-class C++ definition (`n::S::f` -> [n, S]).
/// A global qualification (`::f`) yields no segments: it stays the global
/// scope. Destructors and operators keep their spelled name; only the scope
/// node is read here.
fn qualified_scope_prefix(node: Node, source: &[u8]) -> Option<Vec<String>> {
    let mut cur = node.child_by_field_name("declarator")?;
    loop {
        match cur.kind() {
            "qualified_identifier" => {
                // Nested qualifiers are chained: `n::A::f` is
                // qualified(scope=n, name=qualified(scope=A, name=f)).
                // Collect each level's scope, outermost first.
                let mut segs: Vec<String> = Vec::new();
                let mut q = cur;
                loop {
                    if let Some(scope) = q.child_by_field_name("scope") {
                        let text = scope.utf8_text(source).ok()?;
                        for s in text.split("::") {
                            let s = s.trim();
                            if !s.is_empty() {
                                segs.push(s.to_string());
                            }
                        }
                    }
                    match q.child_by_field_name("name") {
                        Some(name) if name.kind() == "qualified_identifier" => q = name,
                        _ => break,
                    }
                }
                return if segs.is_empty() { None } else { Some(segs) };
            }
            "pointer_declarator"
            | "function_declarator"
            | "parenthesized_declarator"
            | "reference_declarator"
            | "array_declarator" => {
                cur = cur.child_by_field_name("declarator")?;
            }
            _ => return None,
        }
    }
}

/// Enclosing scope path of a reference, encoded unambiguously.
/// Cached with path compression: every visited node maps to the result, so
/// each AST node is walked at most once per file.
fn enclosing_key(
    node: Node,
    source: &[u8],
    lang: Language,
    cache: &mut HashMap<(usize, usize), Option<String>>,
) -> Option<String> {
    let mut chain: Vec<(usize, usize)> = Vec::new();
    let mut cur = node.parent();
    let result = loop {
        let Some(n) = cur else {
            break None;
        };
        let k = (n.start_byte(), n.end_byte());
        if let Some(v) = cache.get(&k) {
            break v.clone();
        }
        if let Some((name, _)) = scope_of_node(n, source, lang) {
            let mut segs = scope_path(n, source, lang);
            segs.push(name);
            let encoded = if segs.is_empty() {
                None
            } else {
                Some(crate::parsed::encode_scope(&segs))
            };
            cache.insert(k, encoded.clone());
            break encoded;
        }
        chain.push(k);
        cur = n.parent();
    };
    for k in chain {
        cache.insert(k, result.clone());
    }
    result
}

/// Member access on a value (`x.foo`): the field name is dynamic and cannot
/// be resolved without type information.
fn is_dynamic_member(node: Node) -> bool {
    let Some(p) = node.parent() else {
        return false;
    };
    match p.kind() {
        "attribute" => p.child_by_field_name("attribute") == Some(node), // Python
        "field_access" => p.child_by_field_name("field") == Some(node),  // Java
        "member_expression" => p.child_by_field_name("property") == Some(node), // JS/TS
        "field_expression" => p.child_by_field_name("field") == Some(node), // C/C++
        "selector_expression" => p.child_by_field_name("field") == Some(node), // Rust
        _ => false,
    }
}

fn signature_of(node: Node, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?;
    let first = text.lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    let mut s = first.to_string();
    if s.chars().count() > 160 {
        s = s.chars().take(160).collect::<String>() + "…";
    }
    Some(s)
}

/// A C/C++ `declaration` whose declarator is a function declarator is a
/// function *declaration* (no body), not a variable.
fn function_prototype_owner(node: Node) -> Option<usize> {
    let mut cur = node.parent();
    let mut saw_parameter_list = false;
    let mut declarator_owner: Option<usize> = None;
    while let Some(parent) = cur {
        match parent.kind() {
            "parameter_list" => saw_parameter_list = true,
            "function_declarator" if saw_parameter_list => {
                declarator_owner.get_or_insert(parent.start_byte());
            }
            "function_definition" => return None,
            "declaration" | "field_declaration" if saw_parameter_list => {
                return declarator_owner.or(Some(parent.start_byte()))
            }
            "translation_unit" => return None,
            _ => {}
        }
        cur = parent.parent();
    }
    None
}

/// One C/C++ tag specifier classified as declaration or use.
#[derive(Debug, Clone, Copy)]
struct TagInfo {
    /// The specifier introduces a tag (a bodyless forward declaration or a
    /// complete definition).
    forward: bool,
    /// The specifier is only a use of an already visible tag.
    is_use: bool,
}

/// Tag declarations visible at a byte position. A tag declaration's scope is
/// the AST node that bounds its visibility: translation unit, compound block,
/// class/struct body, or a particular function (prototype or definition).
#[derive(Debug, Default)]
struct TagContext {
    by_name: HashMap<String, Vec<TagDecl>>,
    infos: HashMap<(usize, usize), TagInfo>,
    /// Type-identifier node -> lexical scope of the tag declaration it binds
    /// to. Only non-global bindings are stored; a global tag keeps the
    /// generic enclosing scope.
    type_bindings: HashMap<(usize, usize), Vec<String>>,
}

#[derive(Debug, Clone)]
struct TagDecl {
    start: usize,
    scope: (usize, usize),
    /// Full symbol scope path, including the synthetic block/prototype marker.
    scope_path: Vec<String>,
}

impl TagContext {
    fn build(root: Node, source: &[u8], lang: Language) -> Self {
        let mut nodes: Vec<Node> = Vec::new();
        collect_tag_specifiers(root, &mut nodes);
        nodes.sort_by_key(|n| n.start_byte());
        let mut context = TagContext::default();
        for node in nodes {
            let Some(name_node) = node.child_by_field_name("name") else {
                continue;
            };
            let Ok(name) = name_node.utf8_text(source) else {
                continue;
            };
            if name.is_empty() || name.len() > 256 {
                continue;
            }
            let has_body = node.child_by_field_name("body").is_some_and(|body| {
                matches!(body.kind(), "field_declaration_list" | "enumerator_list")
            });
            let parent = node.parent();
            let parent_kind = parent.map(|p| p.kind()).unwrap_or("");
            let inside_function = has_ancestor_kind(node, "function_definition");
            let standalone = parent.is_some_and(|p| {
                matches!(p.kind(), "compound_statement" | "translation_unit")
                    || (matches!(p.kind(), "declaration" | "field_declaration")
                        && p.child_by_field_name("declarator").is_none())
            });
            let visible = !has_body
                && matches!(
                    parent_kind,
                    "declaration"
                        | "field_declaration"
                        | "parameter_declaration"
                        | "type_definition"
                )
                && context.tag_visible_before(node, name, source);
            // A bodyless tag inside a function body, field, or definition
            // parameter is usually a use of a type brought in by an include.
            // L1 cannot see that include, so keep it as an unresolved
            // reference instead of inventing a local identity. Standalone
            // declarations and prototypes are real declarations.
            let declares = has_body
                || standalone
                || match parent_kind {
                    "parameter_declaration" => !inside_function && !visible,
                    "declaration" => !inside_function && !visible,
                    "type_definition" => !visible,
                    _ => false,
                };
            let info = TagInfo {
                forward: declares && !has_body,
                is_use: !declares,
            };
            context
                .infos
                .insert((node.start_byte(), node.end_byte()), info);
            if declares {
                context
                    .by_name
                    .entry(name.to_string())
                    .or_default()
                    .push(TagDecl {
                        start: node.start_byte(),
                        scope: tag_visibility_scope(node, source),
                        scope_path: tag_symbol_scope(node, source, lang),
                    });
            }
        }

        // Bind every type identifier to the nearest visible tag declaration.
        // This is what lets a reference inside a block resolve the inner
        // shadow instead of falling back to the file-scope tag.
        let mut type_ids: Vec<Node> = Vec::new();
        collect_nodes_of_kind(root, "type_identifier", &mut type_ids);
        for node in type_ids {
            // In C, a bare type_identifier can only name a typedef (the tag
            // namespace requires `struct S`). Binding it to an inner tag
            // would hijack a valid typedef use. C++ class names do share the
            // ordinary type namespace, so its bare names keep tag binding.
            if lang == Language::C && !is_explicit_tag_name(node) {
                continue;
            }
            let Ok(name) = node.utf8_text(source) else {
                continue;
            };
            let Some(decl) = context.visible_decl(node, name) else {
                continue;
            };
            if decl.scope_path.is_empty() {
                continue;
            }
            context.type_bindings.insert(
                (node.start_byte(), node.end_byte()),
                decl.scope_path.clone(),
            );
        }
        context
    }

    fn info(&self, node: Node) -> Option<TagInfo> {
        self.infos
            .get(&(node.start_byte(), node.end_byte()))
            .copied()
    }

    fn binding_for(&self, node: Node) -> Option<&Vec<String>> {
        self.type_bindings
            .get(&(node.start_byte(), node.end_byte()))
    }

    fn visible_decl<'a>(&'a self, node: Node, name: &str) -> Option<&'a TagDecl> {
        let position = node.start_byte();
        let decls = self.by_name.get(name)?;
        let mut cur = Some(node);
        while let Some(n) = cur {
            let key = (n.start_byte(), n.end_byte());
            if let Some(decl) = decls
                .iter()
                .filter(|decl| decl.start < position && decl.scope == key)
                .max_by_key(|decl| decl.start)
            {
                return Some(decl);
            }
            cur = n.parent();
        }
        None
    }

    fn tag_visible_before(&self, node: Node, name: &str, _source: &[u8]) -> bool {
        self.visible_decl(node, name).is_some()
    }
}

fn collect_nodes_of_kind<'a>(node: Node<'a>, kind: &str, out: &mut Vec<Node<'a>>) {
    if node.kind() == kind {
        out.push(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_nodes_of_kind(child, kind, out);
    }
}

fn is_explicit_tag_name(node: Node) -> bool {
    node.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier"
        )
    })
}

fn collect_tag_specifiers<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
    if matches!(
        node.kind(),
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier"
    ) {
        out.push(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_tag_specifiers(child, out);
    }
}

/// The symbol scope path for a tag declaration. Block-local and
/// prototype-local tags need a synthetic marker shared by the declaration and
/// every reference bound to it; a plain function scope would let sibling
/// blocks or prototypes collide.
fn tag_symbol_scope(node: Node, source: &[u8], lang: Language) -> Vec<String> {
    let mut scope = scope_path(node, source, lang);
    if let Some(owner) = function_prototype_owner(node) {
        scope.push(format!("<prototype@{owner}>"));
    } else if let Some(block) = enclosing_compound_block(node) {
        scope.push(format!("<block@{}>", block.start_byte()));
    }
    scope
}

/// The AST node bounding a tag declaration's visibility. Parameters of a
/// function definition are visible in its body; parameters of a prototype are
/// only visible in that prototype.
fn tag_visibility_scope(node: Node, _source: &[u8]) -> (usize, usize) {
    let mut cur = node.parent();
    let mut in_parameters = false;
    while let Some(n) = cur {
        match n.kind() {
            "parameter_list" => in_parameters = true,
            "function_declarator" if in_parameters => {
                let mut up = n.parent();
                while let Some(p) = up {
                    if p.kind() == "function_definition" {
                        return (p.start_byte(), p.end_byte());
                    }
                    if matches!(
                        p.kind(),
                        "declaration" | "field_declaration" | "translation_unit"
                    ) {
                        return (n.start_byte(), n.end_byte());
                    }
                    up = p.parent();
                }
                return (n.start_byte(), n.end_byte());
            }
            "function_definition" if in_parameters => {
                return (n.start_byte(), n.end_byte());
            }
            "compound_statement"
            | "translation_unit"
            | "field_declaration_list"
            | "for_statement" => {
                return (n.start_byte(), n.end_byte());
            }
            _ => {}
        }
        cur = n.parent();
    }
    (node.start_byte(), node.end_byte())
}

fn has_ancestor_kind(node: Node, kind: &str) -> bool {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == kind {
            return true;
        }
        cur = n.parent();
    }
    false
}

fn enclosing_compound_block(node: Node) -> Option<Node> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if n.kind() == "compound_statement" {
            return Some(n);
        }
        if n.kind() == "translation_unit" {
            return None;
        }
        cur = n.parent();
    }
    None
}

fn is_type_forward_declaration(node: Node) -> bool {
    match node.kind() {
        "struct_specifier" | "union_specifier" | "class_specifier" => node
            .child_by_field_name("body")
            .is_none_or(|body| body.kind() != "field_declaration_list"),
        "enum_specifier" => node
            .child_by_field_name("body")
            .is_none_or(|body| body.kind() != "enumerator_list"),
        _ => false,
    }
}

fn is_function_declaration(node: Node, lang: Language) -> bool {
    match node.kind() {
        "declaration" => {
            let mut d = node.child_by_field_name("declarator");
            while let Some(n) = d {
                if n.kind() == "function_declarator" {
                    return true;
                }
                d = n.child_by_field_name("declarator");
            }
            false
        }
        // C++ in-class method declaration: `void f(int);`. Function-pointer
        // fields (`void (*cb)(int);`) must stay fields, so the declarator chain
        // below the function declarator has to be a plain name, and its
        // parameter list must look like a real signature rather than a macro
        // argument list (`__counted_by(n)`).
        "field_declaration" if lang == Language::Cpp => {
            let Some(mut d) = node.child_by_field_name("declarator") else {
                return false;
            };
            loop {
                match d.kind() {
                    "pointer_declarator" | "reference_declarator" | "parenthesized_declarator" => {
                        match d.child_by_field_name("declarator") {
                            Some(inner) => d = inner,
                            None => return false,
                        }
                    }
                    "function_declarator" => {
                        let name_ok = matches!(
                            d.child_by_field_name("declarator").map(|n| n.kind()),
                            Some(
                                "identifier"
                                    | "field_identifier"
                                    | "qualified_identifier"
                                    | "destructor_name"
                                    | "operator_name"
                                    | "operator_cast"
                            )
                        );
                        return name_ok;
                    }
                    _ => return false,
                }
            }
        }
        _ => false,
    }
}

/// True when the declarator chain of a field declaration ends in a function
/// declarator with a real parameter list. Used only to decide whether a
/// declaration truncated at `)` is a real method or a macro decorator.
fn declarator_has_real_signature(node: Node) -> bool {
    let Some(mut d) = node.child_by_field_name("declarator") else {
        return false;
    };
    loop {
        match d.kind() {
            "pointer_declarator" | "reference_declarator" | "parenthesized_declarator" => {
                match d.child_by_field_name("declarator") {
                    Some(inner) => d = inner,
                    None => return false,
                }
            }
            "function_declarator" => return parameters_are_function_signature(d),
            _ => return false,
        }
    }
}

/// Distinguish a real parameter list from a decorator argument list.
/// tree-sitter parses `__counted_by(n)` arguments as parameters, but they
/// look like a bare type name. Real parameters either declare a name
/// (`IOService *client`, `int x`) or use a concrete type node (`unsigned long`).
fn parameters_are_function_signature(function_declarator: Node) -> bool {
    let Some(params) = function_declarator.child_by_field_name("parameters") else {
        return false;
    };
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        match child.kind() {
            "comment" => {}
            "variadic_parameter" => {}
            "parameter_declaration" | "optional_parameter_declaration" => {
                if child.child_by_field_name("declarator").is_none() {
                    let concrete_type = child
                        .child_by_field_name("type")
                        .is_some_and(|ty| !matches!(ty.kind(), "identifier" | "type_identifier"));
                    if !concrete_type {
                        return false;
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

/// One decision for a C/C++ member's name, role, params and kind. Name
/// recovery and classification must come from the same declarator analysis;
/// otherwise `__counted_by(len) data` is named `data` but classified from the
/// macro's `function_declarator`.
struct MemberDecl<'a> {
    name: String,
    name_node: Node<'a>,
    params: Option<String>,
    function: bool,
}

fn member_declaration<'a>(
    node: Node<'a>,
    source: &[u8],
    function_macros: &FunctionMacros,
) -> Option<MemberDecl<'a>> {
    // A function-like macro used as a declarator is a decorator when the real
    // field follows as a trailing ERROR identifier:
    // `int *DECORATE() a;` / `__counted_by(len) data`. If there is no trailing
    // identifier (`void tcp_add_fsw_flow(...);`), it is a real function that
    // happens to share a name with a conditional macro stub.
    if has_function_macro_declarator(node, source, function_macros) {
        if let Some((name, name_node)) = trailing_error_identifier(node, source) {
            return Some(MemberDecl {
                name,
                name_node,
                params: None,
                function: false,
            });
        }
    }
    // A real typed method signature wins: `void f(int) CONST;` is `f`, not
    // the trailing decorator `CONST`.
    if let Some(decl) = declared_method(node, source) {
        return Some(decl);
    }
    // A macro-shaped declarator keeps the real field as a trailing ERROR
    // identifier even when the macro definition is not visible in this file.
    let declarator = node.child_by_field_name("declarator")?;
    let plain_declarator = matches!(declarator.kind(), "identifier" | "field_identifier");
    if !plain_declarator && !has_macro_shaped_declarator(node, source, function_macros) {
        return None;
    }
    trailing_error_identifier(node, source).map(|(name, name_node)| MemberDecl {
        name,
        name_node,
        params: None,
        function: false,
    })
}

fn has_function_macro_declarator(
    node: Node,
    source: &[u8],
    function_macros: &FunctionMacros,
) -> bool {
    let mut declarator = node.child_by_field_name("declarator");
    while let Some(current) = declarator {
        if current.kind() == "function_declarator" {
            if let Some(name) = current.child_by_field_name("declarator") {
                if name
                    .utf8_text(source)
                    .is_ok_and(|name| function_macros.is_visible(name, node))
                {
                    return true;
                }
            }
        }
        declarator = current.child_by_field_name("declarator");
    }
    false
}

fn trailing_error_identifier<'a>(node: Node<'a>, source: &[u8]) -> Option<(String, Node<'a>)> {
    let declarator = node.child_by_field_name("declarator")?;
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find(|child| {
            child.kind() == "ERROR"
                && child.start_byte() >= declarator.end_byte()
                && child.utf8_text(source).is_ok_and(|value| {
                    let value = value.trim();
                    !value.is_empty()
                        && value
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                })
        })
        .and_then(|child| {
            child
                .utf8_text(source)
                .ok()
                .map(|text| (text.trim().to_string(), child))
        });
    found
}

fn collect_function_declarators<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
    if node.kind() == "function_declarator" {
        out.push(node);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_function_declarators(child, out);
    }
}

/// Function-like macro definitions with their source position and conditional
/// branch ancestry. A name being defined somewhere in the file is not enough:
/// an `#undef` or a definition in a mutually exclusive `#if` branch must not
/// hide a real method that happens to share the name.
#[derive(Default)]
struct FunctionMacros {
    events: Vec<MacroEvent>,
}

struct MacroEvent {
    name: String,
    start: usize,
    /// Conditional branch ancestry of the definition/undef as
    /// `(conditional node id, branch key)`. An event is only usable at a
    /// declaration when the declaration is inside the same branch; the
    /// `#else`/`#elif` child gets its own key because tree-sitter keeps both
    /// branches under one `preproc_ifdef` node.
    branches: Vec<(usize, usize)>,
    define: bool,
    /// True when the event is inside a conditional branch that is provably
    /// not compiled (e.g. `#if 0`), so it must not revoke/define evidence.
    dead: bool,
}

impl FunctionMacros {
    fn is_visible(&self, name: &str, node: Node) -> bool {
        let declaration_branches = conditional_ancestors(node);
        let mut visible = false;
        for event in &self.events {
            if event.start >= node.start_byte() {
                break;
            }
            if event.name != name || event.dead {
                continue;
            }
            // Different branches of the same conditional are mutually
            // exclusive: a define or undef there cannot affect this point.
            let mutually_exclusive = event.branches.iter().any(|(id, event_branch)| {
                declaration_branches
                    .iter()
                    .find(|(decl_id, _)| decl_id == id)
                    .is_some_and(|(_, decl_branch)| decl_branch != event_branch)
            });
            if mutually_exclusive {
                continue;
            }
            if event.define {
                // A define inside an unproven conditional is not definite
                // evidence for a point outside it.
                if !event
                    .branches
                    .iter()
                    .all(|branch| declaration_branches.contains(branch))
                {
                    continue;
                }
                visible = true;
            } else {
                // An undef that may execute (including inside a conditional
                // that ends before this point) cancels "definitely visible".
                visible = false;
            }
        }
        visible
    }
}

fn is_conditional_kind(kind: &str) -> bool {
    matches!(
        kind,
        "preproc_if" | "preproc_ifdef" | "preproc_else" | "preproc_elif" | "preproc_elifdef"
    )
}

fn conditional_ancestors(node: Node) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut current = node;
    while let Some(parent) = current.parent() {
        if is_conditional_kind(parent.kind()) {
            let branch = if matches!(
                current.kind(),
                "preproc_else" | "preproc_elif" | "preproc_elifdef"
            ) {
                current.id()
            } else {
                0
            };
            out.push((parent.id(), branch));
        }
        current = parent;
    }
    out
}

fn is_macro_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Evaluate a simple literal `#if` condition. Returns None for expressions we
/// do not evaluate (identifiers, macros, defined(), etc).
fn literal_condition_value(node: Node, source: &[u8]) -> Option<bool> {
    if node.kind() != "number_literal" {
        return None;
    }
    let text = node.utf8_text(source).ok()?.trim();
    let cleaned = text.trim_end_matches(['u', 'U', 'l', 'L']);
    let (digits, radix) = if let Some(rest) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        (rest, 16)
    } else if let Some(rest) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        (rest, 2)
    } else if cleaned.len() > 1 && cleaned.starts_with('0') {
        (&cleaned[1..], 8)
    } else {
        (cleaned, 10)
    };
    if digits.is_empty() {
        return None;
    }
    u128::from_str_radix(digits, radix)
        .ok()
        .map(|value| value != 0)
}

fn conditional_condition(node: Node, source: &[u8]) -> Option<bool> {
    if !matches!(node.kind(), "preproc_if" | "preproc_elif") {
        return None;
    }
    let condition = node.child_by_field_name("condition")?;
    literal_condition_value(condition, source)
}

/// Whether `node` is inside a conditional branch that is provably dead from
/// literal `#if`/`#elif` conditions. Unknown conditions return false.
fn node_in_dead_conditional_branch(node: Node, source: &[u8]) -> bool {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if matches!(
            parent.kind(),
            "preproc_if" | "preproc_ifdef" | "preproc_ifndef"
        ) {
            // Direct child of the group root on the path from node.
            let mut child = current;
            while child.parent().is_some_and(|p| p.id() != parent.id()) {
                child = child.parent().unwrap();
            }
            let branch_dead = if matches!(child.kind(), "preproc_elif" | "preproc_else") {
                // Walk the alternative chain to find which branch contains node.
                let mut alt = parent.child_by_field_name("alternative");
                let mut conditions = vec![conditional_condition(parent, source)];
                let mut found = None;
                while let Some(branch) = alt {
                    if branch.kind() == "preproc_elif" {
                        conditions.push(conditional_condition(branch, source));
                    }
                    let next = branch.child_by_field_name("alternative");
                    let in_next = next.is_some_and(|next| {
                        node.start_byte() >= next.start_byte() && node.end_byte() <= next.end_byte()
                    });
                    if in_next {
                        alt = next;
                        continue;
                    }
                    if branch.kind() == "preproc_else" {
                        found = Some((conditions.len(), true));
                    } else {
                        found = Some((conditions.len().saturating_sub(1), false));
                    }
                    break;
                }
                match found {
                    Some((branch_index, is_else)) => {
                        if is_else {
                            conditions.contains(&Some(true))
                        } else {
                            conditions[..branch_index].contains(&Some(true))
                                || conditions
                                    .get(branch_index)
                                    .is_some_and(|cond| *cond == Some(false))
                        }
                    }
                    None => false,
                }
            } else {
                // Consequence branch of the root conditional.
                conditional_condition(parent, source) == Some(false)
            };
            if branch_dead {
                return true;
            }
        }
        current = parent;
    }
    false
}

fn function_like_macros(root: Node, source: &[u8]) -> FunctionMacros {
    let mut events = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "preproc_function_def" => {
                if let Some(name) = node.child_by_field_name("name") {
                    if let Ok(name) = name.utf8_text(source) {
                        events.push(MacroEvent {
                            name: name.to_string(),
                            start: node.start_byte(),
                            branches: conditional_ancestors(node),
                            define: true,
                            dead: node_in_dead_conditional_branch(node, source),
                        });
                    }
                }
            }
            "preproc_call" => {
                let directive = node
                    .child_by_field_name("directive")
                    .and_then(|directive| directive.utf8_text(source).ok())
                    .map(|directive| directive.trim().trim_start_matches('#').trim());
                let argument = node
                    .child_by_field_name("argument")
                    .and_then(|argument| argument.utf8_text(source).ok())
                    .map(str::trim);
                if directive == Some("undef") {
                    if let Some(name) = argument.filter(|name| is_macro_identifier(name)) {
                        events.push(MacroEvent {
                            name: name.to_string(),
                            start: node.start_byte(),
                            branches: conditional_ancestors(node),
                            define: false,
                            dead: node_in_dead_conditional_branch(node, source),
                        });
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    events.sort_by_key(|event| event.start);
    FunctionMacros { events }
}

/// A decorator macro parsed as a function declarator with argument-list-like
/// parameters, e.g. `*__counted_by(len) data`. A real method signature does
/// not qualify.
fn has_macro_shaped_declarator(
    node: Node,
    source: &[u8],
    function_macros: &FunctionMacros,
) -> bool {
    let mut declarator = node.child_by_field_name("declarator");
    while let Some(current) = declarator {
        if current.kind() == "function_declarator" {
            let name_ok = matches!(
                current.child_by_field_name("declarator").map(|n| n.kind()),
                Some("identifier" | "field_identifier")
            );
            let is_function_macro = current
                .child_by_field_name("declarator")
                .and_then(|name| name.utf8_text(source).ok())
                .is_some_and(|name| function_macros.is_visible(name, node));
            if name_ok && (is_function_macro || !parameters_are_function_signature(current)) {
                return true;
            }
        }
        declarator = current.child_by_field_name("declarator");
    }
    false
}

/// Find a provable real method declarator, either in the named declarator
/// chain (`void f(int) CONST;`) or inside an ERROR child
/// (`void g(int) OVERRIDE;`). Macro argument lists and function-pointer
/// fields (`void (*cb)(int);`) are deliberately not methods.
fn declared_method<'a>(node: Node<'a>, source: &[u8]) -> Option<MemberDecl<'a>> {
    let mut candidates: Vec<Node<'a>> = Vec::new();
    let mut declarator = node.child_by_field_name("declarator");
    while let Some(current) = declarator {
        if current.kind() == "function_declarator" {
            candidates.push(current);
        }
        declarator = current.child_by_field_name("declarator");
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "ERROR" {
            collect_function_declarators(child, &mut candidates);
        }
    }
    for function in candidates {
        let Some(name_node) = function.child_by_field_name("declarator") else {
            continue;
        };
        if !matches!(
            name_node.kind(),
            "identifier"
                | "field_identifier"
                | "qualified_identifier"
                | "destructor_name"
                | "operator_name"
                | "operator_cast"
        ) {
            continue;
        }
        if !parameters_are_function_signature(function) {
            continue;
        }
        let Ok(name) = name_node.utf8_text(source) else {
            continue;
        };
        return Some(MemberDecl {
            name: name.to_string(),
            name_node,
            params: params_of(function, source),
            function: true,
        });
    }
    None
}

/// Normalized parameter list plus trailing cv/ref qualifiers, following the
/// declarator chain. `f()` and `f() const` must produce different signatures.
/// True only for an elaborated tag declaration/definition such as
/// `struct Inner;`, `struct Inner { ... };` or `class Foo : public Bar {...}`.
/// The tag capture owns these; the field fallback must not create a phantom
/// field. Decorated real fields can have a nested declarator-less
/// `field_declaration` whose text is just `name;`; those do not match and must
/// be processed.
fn params_of(node: Node, source: &[u8]) -> Option<String> {
    if let Some(p) = node.child_by_field_name("parameters") {
        let mut s = p
            .utf8_text(source)
            .ok()?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(
                child.kind(),
                "type_qualifier" | "ref_qualifier" | "noexcept"
            ) {
                if let Ok(t) = child.utf8_text(source) {
                    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !t.is_empty() {
                        s.push(' ');
                        s.push_str(&t);
                    }
                }
            }
        }
        return Some(s);
    }
    node.child_by_field_name("declarator")
        .and_then(|d| params_of(d, source))
}

/// Whether the nearest enclosing named scope is a function/method.
fn nearest_scope_is_function(node: Node, source: &[u8], lang: Language) -> bool {
    // scope_chain is outermost-first and can contain namespace/class scopes;
    // any enclosing function means the symbol is local (nested classes inside
    // a function must not leak across files either).
    scope_chain(node, source, lang)
        .iter()
        .any(|(_, is_fn)| *is_fn)
}

fn is_function_scope(kind: &str) -> bool {
    matches!(
        kind,
        "function_definition"
            | "method_declaration"
            | "constructor_declaration"
            | "function_declaration"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            | "function_item"
    )
}

/// C/C++ internal linkage: `static` at file/namespace scope, or any symbol
/// inside an anonymous namespace. A `static` class member is *not* internal.
fn cpp_internal_linkage(node: Node, source: &[u8]) -> bool {
    let mut has_static = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "storage_class_specifier" {
            if let Ok(t) = child.utf8_text(source) {
                if t.trim() == "static" {
                    has_static = true;
                }
            }
        }
    }
    let mut in_class = false;
    let mut anon_ns = false;
    let mut cur = node.parent();
    while let Some(n) = cur {
        match n.kind() {
            "class_specifier" | "struct_specifier" | "union_specifier" => {
                in_class = true;
                break;
            }
            "namespace_definition" if n.child_by_field_name("name").is_none() => {
                anon_ns = true;
            }
            _ => {}
        }
        cur = n.parent();
    }
    anon_ns || (has_static && !in_class)
}

fn symbol_kind(kind: &str) -> SymbolKind {
    match kind {
        "function" => SymbolKind::Function,
        "method" => SymbolKind::Method,
        "class" => SymbolKind::Class,
        "struct" => SymbolKind::Struct,
        "union" => SymbolKind::Union,
        "interface" => SymbolKind::Interface,
        "enum" => SymbolKind::Enum,
        "trait" => SymbolKind::Trait,
        "field" => SymbolKind::Field,
        "variable" => SymbolKind::Variable,
        "macro" => SymbolKind::Macro,
        "namespace" => SymbolKind::Namespace,
        "type_alias" => SymbolKind::TypeAlias,
        "module" => SymbolKind::Module,
        "constructor" => SymbolKind::Constructor,
        _ => SymbolKind::Other,
    }
}

fn is_c_syntax_reference(node: Node, name: &str, kind: &str) -> bool {
    const PRIMITIVES: &[&str] = &[
        "char", "int", "long", "short", "float", "double", "void", "signed", "unsigned", "bool",
        "_Bool", "_Complex",
    ];
    if kind == "type" && PRIMITIVES.contains(&name) {
        return true;
    }
    // Only the attribute name itself is syntax. Attribute arguments are
    // ordinary expressions and may reference project macros/types; they must
    // go through the normal resolver. Tree-sitter-c represents
    // `__attribute__((aligned(X)))` as an attribute_specifier containing an
    // argument_list with a call_expression, so distinguish the call target
    // from its arguments.
    let mut cur = node;
    for _ in 0..6 {
        let Some(parent) = cur.parent() else {
            return false;
        };
        match parent.kind() {
            "attribute" => {
                return ["name", "prefix"].iter().any(|field| {
                    parent
                        .child_by_field_name(field)
                        .is_some_and(|n| n.id() == node.id())
                });
            }
            "ms_declspec_modifier" => {
                return parent.child(0).is_some_and(|n| n.id() == node.id());
            }
            "argument_list" => {
                // Direct identifiers in the outer GNU attribute list are
                // names. Standard `[[name(args)]]` arguments live inside an
                // `attribute` argument_list, so they must stay normal refs.
                if parent.parent().is_some_and(|p| {
                    matches!(
                        p.kind(),
                        "attribute_specifier" | "attribute_declaration" | "ms_declspec_modifier"
                    )
                }) {
                    return true;
                }
                cur = parent;
            }
            "call_expression" => {
                let is_callee = parent
                    .child_by_field_name("function")
                    .is_some_and(|n| n.id() == node.id());
                if !is_callee {
                    return false;
                }
                // Only the outermost call directly inside the GNU attribute
                // list is an attribute name. A standard `[[...]]` attribute
                // has its name/prefix as fields; any call in its argument_list
                // is a normal project expression.
                let mut cur = parent.parent();
                for _ in 0..6 {
                    let Some(ancestor) = cur else { return false };
                    match ancestor.kind() {
                        "call_expression" | "attribute" => return false,
                        "attribute_specifier" | "attribute_declaration" => return true,
                        _ => cur = ancestor.parent(),
                    }
                }
                return false;
            }
            "attribute_specifier" | "attribute_declaration" => return false,
            _ => return false,
        }
    }
    false
}

/// Classify a reference by its immediate syntactic context.
fn ref_kind(node: Node) -> RefKind {
    let parent = match node.parent() {
        Some(p) => p,
        None => return RefKind::Reference,
    };
    match parent.kind() {
        "call_expression"
        | "method_invocation"
        | "function_call"
        | "object_creation_expression" => RefKind::Call,
        "superclass" => RefKind::Extends,
        "super_interfaces" | "extends_interfaces" => RefKind::Implements,
        _ => RefKind::Reference,
    }
}

fn extract_includes(lang: Language, root: Node, source: &[u8]) -> Vec<Include> {
    let mut out = Vec::new();
    walk(root, &mut |n| {
        let kind = n.kind();
        let interesting = match lang {
            Language::C | Language::Cpp => kind == "preproc_include",
            Language::Java => kind == "import_declaration",
            Language::Python => kind == "import_statement" || kind == "import_from_statement",
            Language::JavaScript | Language::TypeScript | Language::Tsx => {
                kind == "import_statement"
            }
            Language::Rust => kind == "use_declaration",
            _ => false,
        };
        if !interesting {
            return;
        }
        let Ok(raw) = n.utf8_text(source) else {
            return;
        };
        let pos = pos_of(n);
        let extracted: Vec<(String, bool, usize)> = if matches!(lang, Language::C | Language::Cpp) {
            // Trust the grammar's path node; never scan for the first quote.
            c_include_path(n, source).into_iter().collect()
        } else {
            parse_include_text(lang, raw)
        };
        for (target, quoted, offset) in extracted {
            let before = raw.get(..offset).unwrap_or(raw);
            let line_off = before.matches('\n').count() as u32;
            let col_off = before
                .rsplit_once('\n')
                .map(|(_, tail)| tail.len())
                .unwrap_or(before.len()) as u32;
            let target_line = pos.line + line_off;
            let target_col = if line_off == 0 {
                pos.col + col_off
            } else {
                col_off + 1
            };
            out.push(Include {
                kind: if matches!(lang, Language::C | Language::Cpp) {
                    RefKind::Include
                } else {
                    RefKind::Import
                },
                target,
                quoted,
                pos,
                target_line,
                target_col,
            });
        }
    });
    out
}

/// Locate the actual include path node produced by tree-sitter. This avoids
/// picking a quoted token out of a comment before the real target.
fn c_include_path(node: Node, source: &[u8]) -> Option<(String, bool, usize)> {
    let from_children = {
        let mut cursor = node.walk();
        let found = node
            .children(&mut cursor)
            .find(|child| matches!(child.kind(), "string_literal" | "system_lib_string"));
        found
    };
    let path = node.child_by_field_name("path").or(from_children)?;
    let text = path.utf8_text(source).ok()?;
    let bytes = text.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let quoted = match (bytes[0], bytes[bytes.len() - 1]) {
        (b'"', b'"') => true,
        (b'<', b'>') => false,
        _ => return None,
    };
    Some((
        text[1..text.len() - 1].to_string(),
        quoted,
        path.start_byte() + 1 - node.start_byte(),
    ))
}

/// Extract the imported/included target(s) and the byte offset of each target
/// inside the declaration text. The offset lets spans decorate the real target
/// instead of `find`-ing a repeated token.
fn parse_include_text(lang: Language, input: &str) -> Vec<(String, bool, usize)> {
    let raw = input.trim();
    let offset = |part: &str| -> usize { part.as_ptr() as usize - input.as_ptr() as usize };
    match lang {
        Language::C | Language::Cpp => Vec::new(),
        Language::Java => {
            let t = raw
                .trim_start_matches("import")
                .trim_start_matches("static")
                .trim()
                .trim_end_matches(';')
                .trim();
            if t.is_empty() {
                Vec::new()
            } else {
                vec![(t.to_string(), false, offset(t))]
            }
        }
        Language::Python => {
            if let Some(rest) = raw.strip_prefix("from ") {
                // from .foo.bar import baz
                let module = rest.split_whitespace().next().unwrap_or("");
                if module.is_empty() {
                    Vec::new()
                } else {
                    vec![(
                        module.trim_end_matches(',').to_string(),
                        true,
                        offset(module),
                    )]
                }
            } else if let Some(rest) = raw.strip_prefix("import ") {
                rest.split(',')
                    .filter_map(|part| {
                        let p = part.trim();
                        let p = p.split_whitespace().next().unwrap_or("");
                        if p.is_empty() {
                            None
                        } else {
                            Some((p.to_string(), false, offset(p)))
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            }
        }
        Language::JavaScript | Language::TypeScript | Language::Tsx => {
            // import x from "spec" | import "spec"
            let mut out = Vec::new();
            let bytes = raw.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let quote = bytes[i];
                    if let Some(end) = raw[i + 1..].find(quote as char) {
                        let target = raw[i + 1..i + 1 + end].to_string();
                        out.push((target, true, offset(&raw[i + 1..i + 1 + end])));
                        i += end + 2;
                        continue;
                    }
                }
                i += 1;
            }
            out
        }
        Language::Rust => {
            let t = raw
                .trim_start_matches("use")
                .trim()
                .trim_end_matches(';')
                .trim();
            if t.is_empty() {
                Vec::new()
            } else {
                vec![(t.to_string(), false, offset(t))]
            }
        }
        _ => Vec::new(),
    }
}

fn walk(node: Node, f: &mut impl FnMut(Node)) {
    f(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, f);
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn trailing_macro_members_keep_real_symbols() {
        let cpp = b"class A { virtual LIBKERN_RETURNS_NOT_RETAINED IOService * probe(IOService *provider, SInt32 *score); };\nclass B { __xnu_returns_data_pointer virtual void *getBytesNoCopy(); };\nclass C { virtual IOService * matchLocation(IOService *client) APPLE_KEXT_OVERRIDE; };\nclass D { virtual void tellChangeDown( unsigned long ); };\nclass E { virtual bool initWithSpecification(IOPhysicalLength maxSegmentSize = 0, IOPhysicalLength alignment = 1); };\n";
        let pf = parse_file(Language::Cpp, cpp);
        let function_names: Vec<(&str, Option<&str>)> = pf
            .symbols
            .iter()
            .filter(|symbol| symbol.kind == SymbolKind::Function)
            .map(|symbol| (symbol.name.as_str(), symbol.params.as_deref()))
            .collect();
        for (expected, params) in [
            ("probe", "(IOService *provider, SInt32 *score)"),
            ("getBytesNoCopy", "()"),
            ("matchLocation", "(IOService *client)"),
            ("tellChangeDown", "( unsigned long )"),
            (
                "initWithSpecification",
                "(IOPhysicalLength maxSegmentSize = 0, IOPhysicalLength alignment = 1)",
            ),
        ] {
            let found = function_names
                .iter()
                .find(|(name, _)| *name == expected)
                .unwrap_or_else(|| panic!("missing {expected}: {function_names:?}"));
            assert_eq!(found.1, Some(params));
        }

        let fields = b"struct T { struct Foo f{}; struct ns::Foo other; struct Foo *p{}; };\nstruct S { struct inpcbhead *__counted_by(n) ipi_hashbase; };\nstruct D { uint8_t * __counted_by(len) data; };\n";
        let pf = parse_file(Language::C, fields);
        let names: Vec<(&str, Option<&str>)> = pf
            .symbols
            .iter()
            .filter(|symbol| symbol.kind == SymbolKind::Field)
            .map(|symbol| (symbol.name.as_str(), symbol.params.as_deref()))
            .collect();
        for expected in ["f", "other", "p", "ipi_hashbase", "data"] {
            assert!(
                names.iter().any(|(name, _)| *name == expected),
                "missing {expected}: {names:?}"
            );
        }
        assert!(
            !names.iter().any(|(name, _)| *name == "__counted_by"),
            "macro name must not be a Field: {names:?}"
        );
        assert!(
            names
                .iter()
                .any(|(name, params)| *name == "data" && params.is_none()),
            "decorated field must not inherit the macro argument list: {names:?}"
        );
    }

    #[test]
    fn parses_c_definitions_and_refs() {
        let src = br#"
#include <stdio.h>
#include "local.h"

struct point { int x; int y; };

int add(int a, int b) { return a + b; }

int main(void) {
    struct point p;
    p.x = add(1, 2);
    printf("%d", p.x);
    return 0;
}
"#;
        let pf = parse_file(Language::C, src);
        assert_eq!(pf.errors, 0);
        let names: Vec<_> = pf.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"add"), "symbols: {names:?}");
        assert!(names.contains(&"main"), "symbols: {names:?}");
        assert!(names.contains(&"point"), "symbols: {names:?}");
        assert!(names.contains(&"x"), "symbols: {names:?}");
        let ref_names: Vec<_> = pf.refs.iter().map(|r| r.name.as_str()).collect();
        assert!(ref_names.contains(&"printf"), "refs: {ref_names:?}");
        let includes: Vec<_> = pf.includes.iter().map(|i| i.target.as_str()).collect();
        assert_eq!(includes, vec!["stdio.h", "local.h"]);
        assert!(pf.includes[1].quoted);
    }

    #[test]
    fn c_include_uses_path_node_not_comments() {
        let src = br#"#include /* "fake.h" */ <real.h>
#include /* <fake2.h> */ "real2.h"
"#;
        let pf = parse_file(Language::C, src);
        let includes: Vec<_> = pf
            .includes
            .iter()
            .map(|i| (i.target.as_str(), i.quoted, i.target_line))
            .collect();
        assert_eq!(includes.len(), 2, "includes: {includes:?}");
        assert_eq!(includes[0], ("real.h", false, 1));
        assert_eq!(includes[1], ("real2.h", true, 2));
    }

    #[test]
    fn python_same_line_import_keeps_each_target() {
        let src = b"import a, b\n";
        let pf = parse_file(Language::Python, src);
        let includes: Vec<_> = pf
            .includes
            .iter()
            .map(|i| (i.target.as_str(), i.target_line, i.target_col))
            .collect();
        assert_eq!(includes.len(), 2, "includes: {includes:?}");
        assert_eq!(includes[0].0, "a");
        assert_eq!(includes[1].0, "b");
        assert_ne!(includes[0].2, includes[1].2);
    }

    #[test]
    fn c_attribute_names_are_unsupported_but_builtin_refs_are_normal() {
        let src = br#"
__attribute__((always_inline))
static int f(void) {
    char c = 0;
    return __builtin_expect((int)c, 0) + __func__[0];
}
"#;
        let pf = parse_file(Language::C, src);
        let attribute = pf
            .refs
            .iter()
            .find(|r| r.name == "always_inline")
            .expect("attribute name ref");
        assert!(attribute.unsupported, "attribute name is syntax");
        for builtin in ["__builtin_expect", "__func__"] {
            let reference = pf
                .refs
                .iter()
                .find(|r| r.name == builtin)
                .unwrap_or_else(|| panic!("missing builtin ref {builtin}"));
            assert!(
                !reference.unsupported,
                "{builtin} must stay resolvable so a project definition can win"
            );
        }
    }

    #[test]
    fn c_attribute_arguments_are_normal_references() {
        let src = br#"
#define ALIGNMENT 16
int x __attribute__((aligned(ALIGNMENT)));
"#;
        let pf = parse_file(Language::C, src);
        let attribute = pf
            .refs
            .iter()
            .find(|r| r.name == "aligned")
            .expect("attribute name ref");
        assert!(attribute.unsupported, "attribute name is syntax");
        let argument = pf
            .refs
            .iter()
            .find(|r| r.name == "ALIGNMENT")
            .expect("attribute argument ref");
        assert!(!argument.unsupported, "attribute argument is an expression");
    }

    #[test]
    fn c_project_names_that_look_like_attributes_stay_real_refs() {
        let src = br#"
int aligned(int x) { return x; }
int attribute_count(void) { return 1; }
#define __MY_FEATURE__ 1
int caller(void) { return aligned(attribute_count()) + __MY_FEATURE__; }
"#;
        let pf = parse_file(Language::C, src);
        for name in ["aligned", "attribute_count", "__MY_FEATURE__"] {
            let reference = pf
                .refs
                .iter()
                .find(|r| r.name == name)
                .unwrap_or_else(|| panic!("missing real ref {name}"));
            assert!(!reference.unsupported, "{name} must stay supported");
        }
    }

    #[test]
    fn c_nested_attribute_argument_call_is_not_an_attribute_name() {
        let src = br#"
#define MAX_ALIGN(x) (x)
int x __attribute__((aligned(MAX_ALIGN(16))));
"#;
        let pf = parse_file(Language::C, src);
        let attribute = pf
            .refs
            .iter()
            .find(|r| r.name == "aligned")
            .expect("attribute name ref");
        assert!(attribute.unsupported, "outer attribute name is syntax");
        let nested = pf
            .refs
            .iter()
            .find(|r| r.name == "MAX_ALIGN")
            .expect("nested call ref");
        assert!(!nested.unsupported, "nested call is a project reference");
    }

    #[test]
    fn cpp_standard_attribute_arguments_are_normal_references() {
        let src = br#"
#define ALIGNMENT 16
#define MAX_ALIGN(x) (x)
[[gnu::aligned(MAX_ALIGN(ALIGNMENT))]] int a;
[[gnu::aligned(ALIGNMENT)]] int b;
"#;
        let pf = parse_file(Language::Cpp, src);
        for name in ["MAX_ALIGN", "ALIGNMENT"] {
            let reference = pf
                .refs
                .iter()
                .find(|r| r.name == name)
                .unwrap_or_else(|| panic!("missing standard attribute argument ref {name}"));
            assert!(
                !reference.unsupported,
                "standard attribute argument must be a normal ref: {name}"
            );
        }
        let attribute = pf
            .refs
            .iter()
            .find(|r| r.name == "aligned")
            .expect("attribute name ref");
        assert!(attribute.unsupported, "aligned is an attribute name");
    }

    #[test]
    fn c_forward_struct_declaration_is_not_a_definition() {
        let src = b"typedef struct UNDReply *UNDReplyRef;\nstruct UNDReply { int x; };\n";
        let pf = parse_file(Language::C, src);
        let forward = pf
            .symbols
            .iter()
            .find(|s| s.name == "UNDReply" && s.pos.line == 1)
            .expect("forward declaration symbol");
        assert!(forward.declaration);
        let definition = pf
            .symbols
            .iter()
            .find(|s| s.name == "UNDReply" && s.pos.line == 2)
            .expect("definition symbol");
        assert!(!definition.declaration);
    }

    #[test]
    fn repeated_prototype_tag_is_a_use_of_the_first_declaration() {
        let src = b"void inspect(struct Packet *p, struct Packet *q);\n";
        let pf = parse_file(Language::C, src);
        let packets: Vec<_> = pf.symbols.iter().filter(|s| s.name == "Packet").collect();
        assert_eq!(packets.len(), 1, "the second Packet is a use");
        assert!(packets[0].scope[0].starts_with("<prototype@"));
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "Packet").collect();
        assert_eq!(uses.len(), 1, "the second Packet stays a reference");
        assert_eq!(
            uses[0].enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&packets[0].scope).as_str()),
            "the repeated prototype tag must bind to the prototype-local tag"
        );
    }

    #[test]
    fn tag_use_after_file_scope_definition_is_a_reference() {
        let src = b"struct S { int n; };\nvoid f(void) { struct S *p = 0; }\n";
        let pf = parse_file(Language::C, src);
        let symbols: Vec<_> = pf.symbols.iter().filter(|s| s.name == "S").collect();
        assert_eq!(symbols.len(), 1, "the body use must not become a symbol");
        assert!(!symbols[0].declaration);
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "S").collect();
        assert_eq!(uses.len(), 1, "the body use stays a reference");
        assert_eq!(uses[0].pos.line, 2);
    }

    #[test]
    fn function_definition_tag_without_local_evidence_is_a_reference() {
        let src = b"void f(struct Unknown *p) { (void)p; }\n";
        let pf = parse_file(Language::C, src);
        assert!(
            pf.symbols.iter().all(|s| s.name != "Unknown"),
            "an include-provided tag must not become a phantom local declaration"
        );
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "Unknown").collect();
        assert_eq!(uses.len(), 1);
    }

    #[test]
    fn inner_forward_tag_shadows_file_scope_tag() {
        let src = b"struct S { int n; };\nvoid f(void) { struct S; struct S *p = 0; }\n";
        let pf = parse_file(Language::C, src);
        let symbols: Vec<_> = pf.symbols.iter().filter(|s| s.name == "S").collect();
        assert_eq!(symbols.len(), 2, "inner forward declaration stays distinct");
        let outer = symbols.iter().find(|s| s.pos.line == 1).unwrap();
        let inner = symbols.iter().find(|s| s.pos.line == 2).unwrap();
        assert!(!outer.declaration);
        assert!(inner.declaration);
        assert_ne!(outer.scope, inner.scope);
        assert!(inner.scope.iter().any(|s| s.starts_with("<block@")));
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "S").collect();
        assert_eq!(uses.len(), 1, "pointer use refers to the inner tag");
        assert_eq!(
            uses[0].enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&inner.scope).as_str()),
            "the reference must bind to the inner lexical tag"
        );
    }

    #[test]
    fn nested_function_class_is_local_across_namespace_scopes() {
        let src = b"namespace n {\nvoid f() { struct S { int x; }; S s; }\nvoid g() { struct S *p; }\n}\n";
        let pf = parse_file(Language::Cpp, src);
        let f_tag = pf
            .symbols
            .iter()
            .find(|s| s.name == "S" && s.pos.line == 2)
            .expect("function-local tag");
        assert!(f_tag.is_local, "a class nested in a function is local");
        let g_use = pf
            .refs
            .iter()
            .find(|r| r.name == "S" && r.pos.line == 3)
            .expect("g parameter/body use");
        assert_ne!(
            g_use.enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&f_tag.scope).as_str()),
            "g must not bind f's local tag"
        );
    }

    #[test]
    fn cpp_class_field_tag_forward_and_definition_share_scope() {
        let src =
            b"class C {\n  struct Inner;\n  struct Inner { int x; };\n  struct Inner *p;\n};\n";
        let pf = parse_file(Language::Cpp, src);
        let inners: Vec<_> = pf.symbols.iter().filter(|s| s.name == "Inner").collect();
        assert_eq!(inners.len(), 2, "forward and definition are two locations");
        assert!(inners[0].declaration);
        assert!(!inners[1].declaration);
        assert_eq!(inners[0].scope, inners[1].scope);
        let use_ref = pf
            .refs
            .iter()
            .find(|r| r.name == "Inner" && r.pos.line == 4)
            .expect("class field tag use");
        assert_eq!(
            use_ref.enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&inners[1].scope).as_str())
        );
    }

    #[test]
    fn member_function_declaration_with_trailing_macro_is_a_function() {
        let src = b"class O { static OSPtr<O> withBoolean(bool value) __returns_nonnull_osptr; };\n__private_extern__ u_int64_t pf_state_expires(const struct pf_state *);\n";
        let pf = parse_file(Language::Cpp, src);
        for symbol in &pf.symbols {
            eprintln!("SYM {:?} {} {}", symbol.kind, symbol.name, symbol.pos.line);
        }
        assert!(pf.symbols.iter().any(|s| s.name == "withBoolean"));
        assert!(pf.symbols.iter().any(|s| s.name == "pf_state_expires"));
    }

    #[test]
    fn inline_tag_initializers_keep_fields() {
        let src = b"namespace ns { struct Foo { int a; }; }\nstruct Foo { int n; };\nstruct T { struct Foo f{}; struct ns::Foo other; struct Foo *p{}; };\nint get(T &t) { return t.f.n + t.other.a + t.p->n; }\n";
        let pf = parse_file(Language::Cpp, src);
        let names: Vec<_> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Field)
            .map(|s| s.name.as_str())
            .collect();
        for expected in ["f", "other", "p", "n", "a"] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        assert!(
            !names.contains(&"Foo"),
            "tag names must not be fields: {names:?}"
        );
    }

    #[test]
    fn inline_tag_definition_keeps_real_member_declarator() {
        let src = b"struct T { struct Inner { int n; } value; };\nint f(struct T *t) { return t->value.n; }\n";
        let pf = parse_file(Language::C, src);
        let fields: Vec<_> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Field)
            .collect();
        let value = fields
            .iter()
            .find(|s| s.name == "value")
            .expect("inline tag member field");
        assert_eq!(value.pos.line, 1);
        assert_eq!(value.pos.col, 36);
        assert_eq!(
            &src[value.pos.start_byte as usize..value.pos.end_byte as usize],
            b"value"
        );
        assert_eq!(value.container.as_deref(), Some("T"));
        assert!(
            fields.iter().all(|s| s.name != "Inner"),
            "tag name must not be a Field: {:?}",
            fields.iter().map(|s| s.name.as_str()).collect::<Vec<_>>()
        );
        assert!(fields.iter().any(|s| s.name == "n"));
    }

    #[test]
    fn union_specifier_has_union_kind() {
        let pf = parse_file(Language::C, b"union U { int a; };\nstruct S { int b; };\n");
        let union = pf
            .symbols
            .iter()
            .find(|symbol| symbol.name == "U")
            .expect("union U");
        assert_eq!(union.kind, SymbolKind::Union);
        let structure = pf
            .symbols
            .iter()
            .find(|symbol| symbol.name == "S")
            .expect("struct S");
        assert_eq!(structure.kind, SymbolKind::Struct);
    }

    #[test]
    fn tag_only_field_shapes_do_not_emit_fields() {
        let src = b"class C {\n  struct\tFwd;\n  struct/*comment*/Other;\n  struct Foo final {};\n  struct Real { int x; } member;\n};\n";
        let pf = parse_file(Language::Cpp, src);
        let mut names: Vec<_> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Field)
            .map(|s| s.name.as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(names, vec!["member", "x"], "fields: {names:?}");
    }

    #[test]
    fn inline_tag_definitions_with_member_declarators_are_fields() {
        let src = b"struct Outer {\n  struct Inner { int x; } inner;\n  union { int a; } u;\n};\n";
        let pf = parse_file(Language::C, src);
        let names: Vec<_> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Field)
            .map(|s| s.name.as_str())
            .collect();
        assert!(
            names.contains(&"inner"),
            "named inline tag field: {names:?}"
        );
        assert!(names.contains(&"u"), "anonymous union field: {names:?}");
        let tags: Vec<_> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Struct)
            .map(|s| s.name.as_str())
            .collect();
        assert!(
            tags.contains(&"Outer") && tags.contains(&"Inner"),
            "{tags:?}"
        );
    }

    #[test]
    fn review_52_decorated_cpp_field_and_real_methods() {
        let src = b"#define __counted_by(x)\n#define CONST const\n#define OVERRIDE\n#define ACPI_TABLE_HEADER_DEF\n#define ACPI_GENERIC_ADDRESS\nstruct S {\n    unsigned char * __counted_by(len) data;\n    int len;\n    void f(int) CONST;\n    void g(int) OVERRIDE;\n};\nstruct E { ACPI_TABLE_HEADER_DEF\n  ACPI_GENERIC_ADDRESS EcControl; };\n";
        let pf = parse_file(Language::Cpp, src);
        let members: Vec<_> = pf
            .symbols
            .iter()
            .filter(|symbol| {
                symbol.kind == SymbolKind::Field || symbol.kind == SymbolKind::Function
            })
            .collect();

        let data = members
            .iter()
            .find(|symbol| symbol.name == "data")
            .expect("decorated field data");
        assert_eq!(data.kind, SymbolKind::Field);
        assert!(!data.declaration, "decorated field is a definition");
        assert_eq!(data.params, None, "macro argument list is not params");
        assert_eq!(
            &src[data.pos.start_byte as usize..data.pos.end_byte as usize],
            b"data"
        );

        for (name, params) in [("f", "(int)"), ("g", "(int)")] {
            let method = members
                .iter()
                .find(|symbol| symbol.name == name)
                .unwrap_or_else(|| panic!("missing method {name}: {:?}", members));
            assert_eq!(method.kind, SymbolKind::Function);
            assert!(method.declaration, "class member method is a declaration");
            assert_eq!(method.params.as_deref(), Some(params));
            assert_eq!(
                &src[method.pos.start_byte as usize..method.pos.end_byte as usize],
                name.as_bytes()
            );
        }

        assert!(
            !members
                .iter()
                .any(|symbol| symbol.name == "CONST" || symbol.name == "OVERRIDE"),
            "decorator macros must not impersonate a Field/Function: {:?}",
            members
                .iter()
                .map(|symbol| &symbol.name)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn undef_directives_use_ast_boundaries() {
        let src = b"#define CONST const\n#define f(...) 0\n# undef f\nstruct S { void f(int) CONST; };\n#define g(...) 0\n#undef g/**/\nstruct T { void g(int) CONST; };\n#define h(...) 0\n#  undef h\nstruct U { void h(int) CONST; };\n";
        let pf = parse_file(Language::Cpp, src);
        for expected in ["f", "g", "h"] {
            let method = pf
                .symbols
                .iter()
                .find(|symbol| symbol.name == expected && symbol.kind == SymbolKind::Function)
                .unwrap_or_else(|| panic!("missing method {expected}: {:?}", pf.symbols));
            assert!(method.declaration);
            assert_eq!(method.params.as_deref(), Some("(int)"));
            assert_eq!(
                &src[method.pos.start_byte as usize..method.pos.end_byte as usize],
                expected.as_bytes()
            );
        }
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "CONST"),
            "trailing CONST must not become a Field"
        );
    }

    #[test]
    fn conditional_undef_cancels_macro_visibility() {
        let src = b"#define CONST const\n#define f(...) 0\n#if 1\n#undef f\n#endif\nstruct S { void f(int) CONST; };\n";
        let pf = parse_file(Language::Cpp, src);
        let method = pf
            .symbols
            .iter()
            .find(|symbol| symbol.name == "f" && symbol.kind == SymbolKind::Function)
            .unwrap_or_else(|| panic!("missing method f: {:?}", pf.symbols));
        assert!(method.declaration);
        assert_eq!(method.params.as_deref(), Some("(int)"));
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "CONST"),
            "conditional #undef must cancel definite macro visibility"
        );
    }

    #[test]
    fn dead_conditional_undef_does_not_hide_macro_field() {
        let src = b"#define DEC(T)\n#if 0\n#undef DEC\n#endif\nstruct S { int *DEC(int) data; };\n";
        for language in [Language::C, Language::Cpp] {
            let pf = parse_file(language, src);
            let field = pf
                .symbols
                .iter()
                .find(|symbol| symbol.name == "data" && symbol.kind == SymbolKind::Field)
                .unwrap_or_else(|| panic!("{language:?} missing data field: {:?}", pf.symbols));
            assert!(!field.declaration);
            assert_eq!(field.params, None);
            assert_eq!(
                &src[field.pos.start_byte as usize..field.pos.end_byte as usize],
                b"data"
            );
            assert!(
                !pf.symbols
                    .iter()
                    .any(|symbol| symbol.kind == SymbolKind::Function && symbol.name == "DEC"),
                "{language:?} phantom DEC function: {:?}",
                pf.symbols
            );
            assert!(
                pf.symbols
                    .iter()
                    .any(|symbol| symbol.kind == SymbolKind::Macro && symbol.name == "DEC"),
                "{language:?} real DEC macro symbol must remain"
            );
        }
    }

    #[test]
    fn dead_conditional_branches_do_not_revoke_macro_definition() {
        let cases: &[&[u8]] = &[
            b"#define DEC(T)\n#if 1\n#else\n#undef DEC\n#endif\nstruct S { int *DEC(int) data; };\n",
            b"#define DEC(T)\n#if 0\n#if 1\n#undef DEC\n#endif\n#endif\nstruct S { int *DEC(int) data; };\n",
            b"#define DEC(T)\n#if 0\n#elif 0\n#undef DEC\n#else\n#endif\nstruct S { int *DEC(int) data; };\n",
            b"#define DEC(T)\n#if 0\n#undef DEC\n#elif 1\n#endif\nstruct S { int *DEC(int) data; };\n",
        ];
        for src in cases {
            let pf = parse_file(Language::Cpp, src);
            assert!(
                pf.symbols
                    .iter()
                    .any(|symbol| symbol.name == "data" && symbol.kind == SymbolKind::Field),
                "dead branch undef hid data: {:?}\nsource={}",
                pf.symbols,
                String::from_utf8_lossy(src)
            );
            assert!(
                !pf.symbols
                    .iter()
                    .any(|symbol| symbol.kind == SymbolKind::Function && symbol.name == "DEC"),
                "phantom DEC: {:?}",
                pf.symbols
            );
        }
    }

    #[test]
    fn macro_identifier_condition_is_not_literal_zero() {
        let cases: &[&[u8]] = &[
            b"#define CONST const\n#define U 1\n#define f(...) 0\n#if U\n#undef f\n#endif\nstruct S { void f(int) CONST; };\n",
            b"#define CONST const\n#define U 1\n#define f(...) 0\n#if 0\n#elif U\n#undef f\n#endif\nstruct S { void f(int) CONST; };\n",
        ];
        for src in cases {
            let pf = parse_file(Language::Cpp, src);
            let method = pf
                .symbols
                .iter()
                .find(|symbol| symbol.name == "f" && symbol.kind == SymbolKind::Function)
                .unwrap_or_else(|| {
                    panic!(
                        "missing method f: {:?}\\nsource={}",
                        pf.symbols,
                        String::from_utf8_lossy(src)
                    )
                });
            assert!(method.declaration);
            assert_eq!(method.params.as_deref(), Some("(int)"));
            assert!(
                !pf.symbols
                    .iter()
                    .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "CONST"),
                "identifier condition must not be treated as literal zero"
            );
        }
    }

    #[test]
    fn function_macro_decorated_fields_keep_real_names() {
        let src = b"#define DECORATE()\n#define DECORATOR(T)\nstruct P { int val; };\nstruct S {\n    int *DECORATE() a;\n    struct P *DECORATE() b;\n    int *DECORATOR(int) c;\n    struct P *DECORATOR(int) d;\n};\n";
        for language in [Language::C, Language::Cpp] {
            let pf = parse_file(language, src);
            let members: Vec<_> = pf
                .symbols
                .iter()
                .filter(|symbol| {
                    symbol.kind == SymbolKind::Field || symbol.kind == SymbolKind::Function
                })
                .collect();
            for expected in ["a", "b", "c", "d"] {
                let field = members
                    .iter()
                    .find(|symbol| symbol.name == expected)
                    .unwrap_or_else(|| panic!("{language:?} missing {expected}: {members:?}"));
                assert_eq!(field.kind, SymbolKind::Field, "{language:?} {expected}");
                assert!(!field.declaration, "{language:?} {expected}");
                assert_eq!(field.params, None, "{language:?} {expected}");
                assert_eq!(
                    &src[field.pos.start_byte as usize..field.pos.end_byte as usize],
                    expected.as_bytes(),
                    "{language:?} range of {expected}"
                );
            }
            assert!(
                !members
                    .iter()
                    .any(|symbol| matches!(symbol.name.as_str(), "DECORATE" | "DECORATOR")),
                "{language:?} macro impersonated Field/Function: {:?}",
                members
                    .iter()
                    .map(|symbol| (&symbol.kind, &symbol.name))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn macro_visibility_respects_undef_and_source_order() {
        let src = b"#define CONST const\n#define f(...) 0\n#undef f\nstruct S { void f(int) CONST; };\nstruct T { void g(int) CONST; };\n#define g(...) 0\n";
        let pf = parse_file(Language::Cpp, src);
        for expected in ["f", "g"] {
            let method = pf
                .symbols
                .iter()
                .find(|symbol| symbol.name == expected && symbol.kind == SymbolKind::Function)
                .unwrap_or_else(|| panic!("missing method {expected}"));
            assert!(method.declaration);
            assert_eq!(method.params.as_deref(), Some("(int)"));
        }
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "CONST"),
            "trailing CONST must not become a Field"
        );
    }

    #[test]
    fn macro_visibility_respects_conditional_branches() {
        let src = b"#define CONST const\n#ifdef STUBS\n#define f(...) 0\n#else\nstruct S { void f(int) CONST; };\n#endif\n";
        let pf = parse_file(Language::Cpp, src);
        let method = pf
            .symbols
            .iter()
            .find(|symbol| symbol.name == "f" && symbol.kind == SymbolKind::Function)
            .expect("method f in the non-STUBS branch");
        assert!(method.declaration);
        assert_eq!(method.params.as_deref(), Some("(int)"));
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "CONST"),
            "mutually exclusive macro stub must not hide f"
        );
    }

    #[test]
    fn macro_stub_does_not_hide_real_function_declaration() {
        let src = b"#define tcp_add_fsw_flow(...)\nstruct tcpcb;\nstruct ifnet;\nvoid tcp_add_fsw_flow(struct tcpcb *, struct ifnet *);\n";
        let pf = parse_file(Language::C, src);
        let function = pf
            .symbols
            .iter()
            .find(|symbol| symbol.name == "tcp_add_fsw_flow" && symbol.kind == SymbolKind::Function)
            .expect("real function declaration");
        assert_eq!(function.kind, SymbolKind::Function);
        assert!(function.declaration);
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "tcp_add_fsw_flow"),
            "macro stub must not turn the real declaration into a Field"
        );
    }

    #[test]
    fn comment_inside_method_params_keeps_method() {
        let src = b"#define CONST const\nstruct S { void f(int /* arg */) CONST; };\n";
        let pf = parse_file(Language::Cpp, src);
        let method = pf
            .symbols
            .iter()
            .find(|symbol| symbol.name == "f")
            .expect("method f");
        assert_eq!(method.kind, SymbolKind::Function);
        assert!(method.declaration);
        assert_eq!(method.params.as_deref(), Some("(int /* arg */)"));
        assert_eq!(
            &src[method.pos.start_byte as usize..method.pos.end_byte as usize],
            b"f"
        );
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field && symbol.name == "CONST"),
            "trailing CONST must not become a Field"
        );
    }

    #[test]
    fn standalone_override_macro_is_not_a_field() {
        let src = b"#define APPLE_KEXT_OVERRIDE\nclass S {\n  virtual int matchLocation(int client) APPLE_KEXT_OVERRIDE;\n  /* doc */\n  virtual int matchPathLocation(int client) APPLE_KEXT_OVERRIDE;\n};\n";
        let pf = parse_file(Language::Cpp, src);
        for expected in ["matchLocation", "matchPathLocation"] {
            assert!(pf
                .symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Function && symbol.name == expected));
        }
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Field
                    && symbol.name == "APPLE_KEXT_OVERRIDE"),
            "standalone override macro must not be a Field: {:?}",
            pf.symbols
                .iter()
                .map(|symbol| (&symbol.kind, &symbol.name))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn function_pointer_and_tag_pointer_members_stay_fields() {
        let src =
            b"struct S {\n  int (*cb)(int);\n  struct S *next;\n  void (*hooks[2])(void);\n};\n";
        let pf = parse_file(Language::C, src);
        let fields: Vec<_> = pf
            .symbols
            .iter()
            .filter(|symbol| symbol.kind == SymbolKind::Field)
            .map(|symbol| symbol.name.as_str())
            .collect();
        for expected in ["cb", "next", "hooks"] {
            assert!(fields.contains(&expected), "missing {expected}: {fields:?}");
        }
        assert!(
            !pf.symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Function),
            "function pointer members must not become functions: {fields:?}"
        );
    }

    #[test]
    fn decorated_c_fields_keep_real_names() {
        let src = b"#define XNU_PTRAUTH_SIGNED_PTR(x)\n#define CONFIG_CSR 1\nstruct ipc_port { int value; };\nstruct exception_action { int value; };\nstruct task {\n#if CONFIG_CSR\n    struct ipc_port * XNU_PTRAUTH_SIGNED_PTR(\"task.itk_settable_self\") itk_settable_self;\n#endif\n    struct exception_action exc_actions[2];\n};\n";
        let pf = parse_file(Language::C, src);
        assert!(pf
            .symbols
            .iter()
            .any(|s| s.kind == SymbolKind::Field && s.name == "itk_settable_self"));
        assert!(
            !pf.symbols
                .iter()
                .any(|s| s.kind == SymbolKind::Field && s.name == "XNU_PTRAUTH_SIGNED_PTR"),
            "macro name must not be a separate Field"
        );
    }

    #[test]
    fn decorated_cpp_fields_keep_the_real_declarator_name() {
        let src = b"struct T {\n  int bpfp_type;\n  void *__sized_by(bpfp_header_length) bpfp_header;\n  struct ipc_port * XNU_PTRAUTH_SIGNED_PTR(\"T.p\") p;\n};\n";
        let pf = parse_file(Language::Cpp, src);
        let names: Vec<_> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Field)
            .map(|s| s.name.as_str())
            .collect();
        assert!(
            names.contains(&"bpfp_header"),
            "attribute-decorated field: {names:?}"
        );
        assert!(
            !names.contains(&"__sized_by") && !names.contains(&"XNU_PTRAUTH_SIGNED_PTR"),
            "macro capture must not be a Field: {names:?}"
        );
        // A macro invocation before the declarator is a pre-existing C++ AST
        // shape where the real declarator name is not exposed; this fix is
        // scoped to the extractor-19 regression, not that older limitation.
    }

    #[test]
    fn c_typedef_use_is_not_bound_to_an_inner_tag() {
        let src = b"typedef int S;\nvoid f(void) {\n  struct S { double n; };\n  S x = 1;\n  struct S y = {2.0};\n  (void)x; (void)y;\n}\n";
        let pf = parse_file(Language::C, src);
        let typedef = pf
            .symbols
            .iter()
            .find(|s| s.name == "S" && s.pos.line == 1)
            .expect("typedef symbol");
        let tag = pf
            .symbols
            .iter()
            .find(|s| s.name == "S" && s.pos.line == 3)
            .expect("inner tag symbol");
        let bare = pf
            .refs
            .iter()
            .find(|r| r.name == "S" && r.pos.line == 4)
            .expect("bare typedef use");
        assert_ne!(
            bare.enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&tag.scope).as_str()),
            "bare S is a typedef use, not the inner tag"
        );
        let explicit = pf
            .refs
            .iter()
            .find(|r| r.name == "S" && r.pos.line == 5)
            .expect("explicit struct S use");
        assert_eq!(
            explicit.enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&tag.scope).as_str())
        );
        assert!(!typedef.scope.iter().any(|s| s.starts_with("<block@")));
    }

    #[test]
    fn sibling_blocks_bind_and_define_independent_tags() {
        let src = b"void f(void) {\n  { struct S { int n; }; struct S *p = 0; }\n  { struct S { int n; }; struct S *q = 0; }\n}\n";
        let pf = parse_file(Language::C, src);
        let symbols: Vec<_> = pf.symbols.iter().filter(|s| s.name == "S").collect();
        assert_eq!(symbols.len(), 2, "sibling blocks must not share identity");
        assert_ne!(symbols[0].scope, symbols[1].scope);
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "S").collect();
        assert_eq!(uses.len(), 2);
        assert_eq!(
            uses[0].enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&symbols[0].scope).as_str())
        );
        assert_eq!(
            uses[1].enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&symbols[1].scope).as_str())
        );
    }

    #[test]
    fn same_block_forward_and_definition_share_scope() {
        let src = b"void f(void) { struct S; struct S { double n; }; struct S *p = 0; (void)p; }\n";
        let pf = parse_file(Language::C, src);
        let symbols: Vec<_> = pf.symbols.iter().filter(|s| s.name == "S").collect();
        assert_eq!(symbols.len(), 2, "forward + definition are two locations");
        assert_eq!(symbols[0].scope, symbols[1].scope);
        assert!(symbols[0].declaration);
        assert!(!symbols[1].declaration);
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "S").collect();
        assert_eq!(uses.len(), 1);
        assert_eq!(
            uses[0].enclosing_key.as_deref(),
            Some(crate::parsed::encode_scope(&symbols[1].scope).as_str())
        );
    }

    #[test]
    fn standalone_forward_tag_then_parameter_is_a_use() {
        let src = b"struct Packet;\nvoid inspect(struct Packet *p);\n";
        let pf = parse_file(Language::C, src);
        let packets: Vec<_> = pf.symbols.iter().filter(|s| s.name == "Packet").collect();
        assert_eq!(packets.len(), 1, "the parameter only uses Packet");
        assert!(packets[0].declaration);
        let uses: Vec<_> = pf.refs.iter().filter(|r| r.name == "Packet").collect();
        assert_eq!(uses.len(), 1);
    }

    #[test]
    fn cpp_class_forward_is_a_declaration() {
        let src = b"class C;\nclass C { int n; };\n";
        let pf = parse_file(Language::Cpp, src);
        let classes: Vec<_> = pf.symbols.iter().filter(|s| s.name == "C").collect();
        assert_eq!(classes.len(), 2);
        assert!(classes[0].declaration, "class C; is a declaration");
        assert!(!classes[1].declaration, "class body is a definition");
    }

    #[test]
    fn separate_prototype_declarators_have_distinct_scopes() {
        let src = b"void f(struct Packet *p), g(struct Packet *q);\n";
        let pf = parse_file(Language::C, src);
        let packets: Vec<_> = pf.symbols.iter().filter(|s| s.name == "Packet").collect();
        assert_eq!(packets.len(), 2);
        assert_ne!(packets[0].scope, packets[1].scope);
    }

    #[test]
    fn python_default_parameters_are_symbols() {
        let src = b"def f(cmd_args=None):\n    return cmd_args\n";
        let pf = parse_file(Language::Python, src);
        let names: Vec<_> = pf.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"cmd_args"), "symbols: {names:?}");
        assert!(names.contains(&"f"), "symbols: {names:?}");
    }

    #[test]
    fn parses_java() {
        let src = br#"
package com.example;
import java.util.List;

public class Greeter {
    private String name;
    public Greeter(String name) { this.name = name; }
    public String greet(int times) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < times; i++) sb.append("hi ");
        return sb.toString();
    }
}
"#;
        let pf = parse_file(Language::Java, src);
        let names: Vec<_> = pf.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Greeter"), "symbols: {names:?}");
        assert!(names.contains(&"greet"), "symbols: {names:?}");
        assert!(names.contains(&"name"), "symbols: {names:?}");
        assert_eq!(pf.includes[0].target, "java.util.List");
    }

    #[test]
    fn parses_typescript_and_tsx_with_distinct_grammars() {
        // `.ts` allows angle-bracket type assertions, which the TSX grammar
        // cannot disambiguate from JSX.
        let ts = b"interface Foo { n: number }\nconst x = <Foo>bar;\nexport function add(a: number): number { return a; }\n";
        let pf = parse_file(Language::TypeScript, ts);
        assert_eq!(pf.errors, 0, "plain TypeScript must use the TS grammar");
        assert!(pf.symbols.iter().any(|s| s.name == "add"));

        let tsx = b"export function App(): JSX.Element { return <div>hello</div>; }\n";
        let pf = parse_file(Language::Tsx, tsx);
        assert_eq!(pf.errors, 0, "TSX must use the TSX grammar");
        assert!(pf.symbols.iter().any(|s| s.name == "App"));

        // The same JSX text is not valid plain TypeScript: the two flavors
        // must not share one cache identity.
        let wrong = parse_file(Language::TypeScript, tsx);
        assert!(wrong.errors > 0, "plain TS must not silently accept JSX");
    }

    #[test]
    fn parses_python() {
        let src = br#"
import os
from .util import helper

class Thing:
    def method(self, x):
        return helper(x) + os.sep
"#;
        let pf = parse_file(Language::Python, src);
        let names: Vec<_> = pf.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Thing"), "symbols: {names:?}");
        assert!(names.contains(&"method"), "symbols: {names:?}");
        let includes: Vec<_> = pf.includes.iter().map(|i| i.target.as_str()).collect();
        assert_eq!(includes, vec!["os", ".util"]);
        // method is contained in Thing
        let m = pf.symbols.iter().find(|s| s.name == "method").unwrap();
        assert_eq!(m.container.as_deref(), Some("Thing"));
    }

    #[test]
    fn parses_cpp_class() {
        let src = br#"
namespace app {
class Widget {
public:
    void draw();
    int size() const { return 42; }
};
void Widget::draw() {}
}
"#;
        let pf = parse_file(Language::Cpp, src);
        let names: Vec<_> = pf.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Widget"), "symbols: {names:?}");
        assert!(names.contains(&"draw"), "symbols: {names:?}");
        assert!(names.contains(&"size"), "symbols: {names:?}");
        assert!(names.contains(&"app"), "symbols: {names:?}");
    }

    #[test]
    fn cpp_linkage_classification() {
        let src = br#"class Counter { static int count; };
static int file_fn() { return 0; }
namespace { int anon_fn() { return 0; } }
"#;
        let pf = parse_file(Language::Cpp, src);
        let get = |name: &str| pf.symbols.iter().find(|s| s.name == name).unwrap();
        assert!(
            !get("count").internal_linkage,
            "class static member is not internal linkage"
        );
        assert!(
            get("file_fn").internal_linkage,
            "file-scope static is internal linkage"
        );
        assert!(
            get("anon_fn").internal_linkage,
            "anonymous namespace is internal linkage"
        );
    }

    #[test]
    fn unnamed_c_cpp_parameters_do_not_define_type_names_as_variables() {
        let c_src = br#"typedef void *thread_t;
struct Foo;
extern void act_machine_sv_free(thread_t, int);
extern void takes_ptr(thread_t *);
extern void takes_struct(struct Foo);
extern void takes_named(thread_t thread, int count);
extern void takes_fnptr(void (*cb)(thread_t), void (*)(thread_t));
"#;
        let pf = parse_file(Language::C, c_src);
        assert_eq!(pf.errors, 0, "C fixture must parse cleanly");
        let var_names: Vec<&str> = pf
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Variable)
            .map(|s| s.name.as_str())
            .collect();
        for name in ["thread_t", "Foo"] {
            assert!(
                !var_names.contains(&name),
                "type name {name} must not become a parameter variable: {var_names:?}"
            );
        }
        assert!(
            var_names.contains(&"thread"),
            "named param missing: {var_names:?}"
        );
        assert!(
            var_names.contains(&"count"),
            "named param missing: {var_names:?}"
        );
        assert!(
            var_names.contains(&"cb"),
            "named fnptr param missing: {var_names:?}"
        );

        // The type occurrence in an unnamed parameter stays a type reference.
        let type_refs: Vec<_> = pf
            .refs
            .iter()
            .filter(|r| r.name == "thread_t" && r.kind == RefKind::Type)
            .map(|r| (r.pos.line, r.pos.col))
            .collect();
        assert!(
            type_refs.iter().any(|(line, _)| *line == 3),
            "unnamed parameter type reference was suppressed: {type_refs:?}"
        );
        assert!(
            type_refs.iter().any(|(line, _)| *line == 4),
            "abstract pointer parameter type reference was suppressed: {type_refs:?}"
        );

        let cpp_src = br#"namespace ns { using thread_t = int; struct Foo {}; }
void f(ns::thread_t, ns::thread_t value, const ns::Foo *, ns::Foo named);
void g(void (*)(ns::thread_t), void (*done)(ns::thread_t));
"#;
        let cpp = parse_file(Language::Cpp, cpp_src);
        assert_eq!(cpp.errors, 0, "C++ fixture must parse cleanly");
        let cpp_vars: Vec<&str> = cpp
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Variable)
            .map(|s| s.name.as_str())
            .collect();
        for name in ["ns", "thread_t", "Foo"] {
            assert!(
                !cpp_vars.contains(&name),
                "C++ type name {name} must not become a parameter variable: {cpp_vars:?}"
            );
        }
        assert!(
            cpp_vars.contains(&"value"),
            "named C++ param missing: {cpp_vars:?}"
        );
        assert!(
            cpp_vars.contains(&"named"),
            "named C++ param missing: {cpp_vars:?}"
        );
        assert!(
            cpp_vars.contains(&"done"),
            "named C++ fnptr param missing: {cpp_vars:?}"
        );
    }

    #[test]
    fn garbage_input_does_not_panic() {
        let pf = parse_file(Language::C, b"\xff\xfe not really c \x00 {{{");
        assert!(pf.errors > 0 || pf.symbols.is_empty());
    }
}
