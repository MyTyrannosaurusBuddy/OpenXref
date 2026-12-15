//! Per-language tree-sitter configuration and queries.
//!
//! Queries capture whole declaration nodes (`@definition.*`) and identifier
//! tokens (`@reference.*`); the Rust side derives the defining identifier.
//! An explicit `@name` capture overrides that derivation.

use tree_sitter::Language as TsLanguage;
use xref_core::Language;

pub struct LangConfig {
    pub ts: TsLanguage,
    pub query: &'static str,
}

pub fn config_for(lang: Language) -> Option<LangConfig> {
    Some(match lang {
        Language::C => LangConfig {
            ts: tree_sitter_c::LANGUAGE.into(),
            query: C_QUERY,
        },
        Language::Cpp => LangConfig {
            ts: tree_sitter_cpp::LANGUAGE.into(),
            query: CPP_QUERY,
        },
        Language::Java => LangConfig {
            ts: tree_sitter_java::LANGUAGE.into(),
            query: JAVA_QUERY,
        },
        Language::Python => LangConfig {
            ts: tree_sitter_python::LANGUAGE.into(),
            query: PYTHON_QUERY,
        },
        Language::JavaScript => LangConfig {
            ts: tree_sitter_javascript::LANGUAGE.into(),
            query: JS_QUERY,
        },
        Language::TypeScript => LangConfig {
            ts: tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            query: TS_QUERY,
        },
        Language::Tsx => LangConfig {
            ts: tree_sitter_typescript::LANGUAGE_TSX.into(),
            query: TS_QUERY,
        },
        Language::Rust => LangConfig {
            ts: tree_sitter_rust::LANGUAGE.into(),
            query: RUST_QUERY,
        },
        _ => return None,
    })
}

/// Node kinds that carry an identifier name.
pub fn is_ident_kind(kind: &str) -> bool {
    matches!(
        kind,
        "identifier"
            | "field_identifier"
            | "type_identifier"
            | "namespace_identifier"
            | "property_identifier"
            | "constant"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
            | "statement_identifier"
            | "type_parameter_identifier"
    )
}

/// Node kinds that introduce a named lexical scope.
pub fn is_scope_kind(_lang: Language, kind: &str) -> bool {
    matches!(
        kind,
        // C / C++ / Python share `function_definition`.
        "function_definition"
            | "struct_specifier"
            | "union_specifier"
            | "enum_specifier"
            | "class_specifier"
            | "namespace_definition"
            // Java
            | "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration"
            | "method_declaration"
            | "constructor_declaration"
            // Python
            | "class_definition"
            // JS / TS
            | "function_declaration"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            // Rust
            | "function_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "impl_item"
            | "mod_item"
    )
}

const C_QUERY: &str = r#"
; ---- definitions ----
(function_definition) @definition.function
(struct_specifier name: (type_identifier) @name) @definition.struct
(union_specifier name: (type_identifier) @name) @definition.struct
(enum_specifier name: (type_identifier) @name) @definition.enum
(type_definition) @definition.type_alias
(preproc_def name: (identifier) @name) @definition.macro
(preproc_function_def name: (identifier) @name) @definition.macro
(field_declaration) @definition.field
(parameter_declaration) @definition.variable
(declaration) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(type_identifier) @reference.type
(field_identifier) @reference.identifier
"#;

const CPP_QUERY: &str = r#"
; ---- definitions ----
(function_definition) @definition.function
(class_specifier name: (type_identifier) @name) @definition.class
(struct_specifier name: (type_identifier) @name) @definition.struct
(union_specifier name: (type_identifier) @name) @definition.struct
(enum_specifier name: (type_identifier) @name) @definition.enum
(namespace_definition name: (namespace_identifier) @name) @definition.namespace
(type_definition) @definition.type_alias
(preproc_def name: (identifier) @name) @definition.macro
(preproc_function_def name: (identifier) @name) @definition.macro
(field_declaration) @definition.field
(parameter_declaration) @definition.variable
(declaration) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(type_identifier) @reference.type
(field_identifier) @reference.identifier
(namespace_identifier) @reference.identifier
"#;

const JAVA_QUERY: &str = r#"
; ---- definitions ----
(class_declaration name: (identifier) @name) @definition.class
(interface_declaration name: (identifier) @name) @definition.interface
(enum_declaration name: (identifier) @name) @definition.enum
(record_declaration name: (identifier) @name) @definition.class
(method_declaration name: (identifier) @name) @definition.method
(constructor_declaration name: (identifier) @name) @definition.constructor
(field_declaration) @definition.field
(local_variable_declaration) @definition.variable
(formal_parameter) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(type_identifier) @reference.type
"#;

const PYTHON_QUERY: &str = r#"
; ---- definitions ----
(function_definition name: (identifier) @name) @definition.function
(class_definition name: (identifier) @name) @definition.class
(assignment left: (identifier) @name) @definition.variable
(parameters (identifier) @name) @definition.variable
(parameters (default_parameter name: (identifier) @name)) @definition.variable
(parameters (typed_parameter (identifier) @name)) @definition.variable
(parameters (typed_default_parameter name: (identifier) @name)) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(attribute attribute: (identifier) @reference.identifier)
"#;

const JS_QUERY: &str = r#"
; ---- definitions ----
(function_declaration name: (identifier) @name) @definition.function
(class_declaration name: (identifier) @name) @definition.class
(method_definition name: (property_identifier) @name) @definition.method
(lexical_declaration) @definition.variable
(variable_declaration) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(property_identifier) @reference.identifier
"#;

const TS_QUERY: &str = r#"
; ---- definitions ----
(function_declaration name: (identifier) @name) @definition.function
(class_declaration name: (type_identifier) @name) @definition.class
(interface_declaration name: (type_identifier) @name) @definition.interface
(method_definition name: (property_identifier) @name) @definition.method
(lexical_declaration) @definition.variable
(variable_declaration) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(property_identifier) @reference.identifier
(type_identifier) @reference.type
"#;

const RUST_QUERY: &str = r#"
; ---- definitions ----
(function_item name: (identifier) @name) @definition.function
(struct_item name: (type_identifier) @name) @definition.struct
(enum_item name: (type_identifier) @name) @definition.enum
(trait_item name: (type_identifier) @name) @definition.trait
(impl_item type: (type_identifier) @name) @definition.class
(mod_item name: (identifier) @name) @definition.module
(const_item name: (identifier) @name) @definition.variable
(static_item name: (identifier) @name) @definition.variable
(macro_definition name: (identifier) @name) @definition.macro
(type_item name: (type_identifier) @name) @definition.type_alias
(field_declaration name: (field_identifier) @name) @definition.field
(let_declaration pattern: (identifier) @name) @definition.variable

; ---- references ----
(identifier) @reference.identifier
(type_identifier) @reference.type
(field_identifier) @reference.identifier
"#;
