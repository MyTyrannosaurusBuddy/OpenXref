//! xref-index: indexing pipeline, storage and search over an indexed tree.

pub mod activate;
pub mod docids;
pub mod facts;
pub mod file_literal;
pub mod history;
pub mod literal_search;
pub mod pipeline;
pub mod pool_registry;
pub mod relationship_neighborhood;
pub mod repo;
pub mod resolver;
pub mod retention;
pub mod search;
pub mod segments;
mod source;
pub mod store;
pub mod symbol_details;
pub mod symbol_location;
pub mod symbol_prefix;
pub mod symbol_prefix_page;
pub mod symbol_qualified;
pub mod symbol_substring;
pub mod symbol_substring_offline_router;
pub mod symbol_trigram_offline;
pub mod tree_index;

pub use activate::{activate_generation, ActivationOptions, ActivationReport};
pub use file_literal::{
    FileLiteralMatch, FileLiteralOutcome, FileLiteralPage, FileLiteralQueryError, FileLiteralWork,
    DEFAULT_FILE_LITERAL_LIMIT, FILE_LITERAL_BINARY_SNIFF_BYTES, MAX_FILE_LITERAL_LIMIT,
    MAX_FILE_LITERAL_NEEDLE_BYTES, MAX_FILE_LITERAL_SCAN_BYTES,
};
pub use literal_search::{
    LiteralPatternKind, LiteralSearchBudget, LiteralSearchBudgetKind, LiteralSearchError,
    LiteralSearchOutcome, LiteralSearchPage, LiteralSearchRequest, LiteralSearchWork,
    DEFAULT_LITERAL_SEARCH_BUDGET, DEFAULT_LITERAL_SEARCH_LIMIT, LITERAL_SEARCH_ALGORITHM,
    LITERAL_SEARCH_CURSOR_VERSION, MAX_LITERAL_SEARCH_CURSOR_BYTES, MAX_LITERAL_SEARCH_LIMIT,
    MAX_LITERAL_SEARCH_QUERY_BYTES,
};
pub use pipeline::{
    build_index, IndexOptions, IndexReport, BINARY_SNIFF_BYTES, DEFAULT_MAX_FILE_SIZE,
};
pub use pool_registry::{
    DefaultSwitchReport, PoolRegistryError, PoolRegistryStatus, ResidentPoolStatus,
    RetainedPoolRegistry, RetainedPoolRegistryOptions, DEFAULT_MAX_RESIDENT_GENERATIONS,
    DEFAULT_WORKERS_PER_GENERATION, HARD_MAX_RESIDENT_GENERATIONS,
    HARD_MAX_TOTAL_SQLITE_CONNECTIONS, HARD_MAX_WORKERS_PER_GENERATION,
};
pub use relationship_neighborhood::{
    RelationshipNeighborhood, RelationshipNeighborhoodError, RelationshipNeighborhoodNode,
    RelationshipNeighborhoodOptions, RelationshipNeighborhoodPartial,
    RelationshipNeighborhoodPartialReason, RelationshipNeighborhoodWork,
    DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH, MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
    MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES, MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
    MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
};
pub use search::{
    byte_to_utf16_position, utf16_to_byte_col, AstCandidatePlan, AstPlanBudgetKind,
    AstPlanDegradedReason, AstPlannerBudget, BasenameMountQueryError, BasenameMountTopKPage,
    BasenameMountTopKWork, CandidateOrderStats, MountOwnedSearchError, QueryError,
    SearchDeadlineExceeded, SearchHit, SearchOutcome, SearchPhaseMetrics, SearchReadBudget,
    SearchReadBudgetError, Searcher, SearcherBindingError, DEFAULT_AST_PLANNER_BUDGET,
};
pub use store::{
    RefPathCursor, RefPathPage, RefPathQueryError, RelationshipDirection, RelationshipEdge,
    RelationshipPage, RelationshipQueryError, Store, DEFAULT_RELATIONSHIP_LIMIT,
    MAX_RELATIONSHIP_LIMIT,
};
pub use symbol_details::{
    SymbolDetails, SymbolDetailsLocation, SymbolDetailsOptions, SymbolDetailsPartial,
    SymbolDetailsPartialReason, SymbolDetailsQueryError, SymbolDetailsWork, SymbolLocationsStatus,
    DEFAULT_SYMBOL_DETAILS_LOCATION_LIMIT, DEFAULT_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES,
    DEFAULT_SYMBOL_DETAILS_OUTPUT_BYTES, MAX_SYMBOL_DETAILS_LOCATION_LIMIT,
    MAX_SYMBOL_DETAILS_MAX_SOURCE_READ_BYTES, MAX_SYMBOL_DETAILS_OUTPUT_BYTES,
};
pub use symbol_location::{
    SymbolIdentity, SymbolLocation, SymbolLocationQueryError, SymbolLocationResolution,
    SymbolLocationWork, MAX_SYMBOL_LOCATION_ROWS,
};
pub use symbol_prefix::{
    SymbolPrefixEntry, SymbolPrefixQueryError, SymbolPrefixTopKPage, SymbolPrefixTopKWork,
    DEFAULT_SYMBOL_PREFIX_LIMIT, MAX_SYMBOL_PREFIX_BYTES, MAX_SYMBOL_PREFIX_LIMIT,
};
pub use symbol_prefix_page::{
    SymbolPrefixPage, SymbolPrefixPageError, SymbolPrefixPageOutcome, SymbolPrefixPageRequest,
    SymbolPrefixPageWork, MAX_SYMBOL_PREFIX_PAGE_CURSOR_BYTES, SYMBOL_PREFIX_PAGE_ALGORITHM,
    SYMBOL_PREFIX_PAGE_CURSOR_VERSION,
};
pub use symbol_qualified::{
    SymbolQualifiedEntry, SymbolQualifiedOutcome, SymbolQualifiedQueryError,
    SymbolQualifiedTopKPage, SymbolQualifiedTopKWork, DEFAULT_SYMBOL_QUALIFIED_LIMIT,
    MAX_SYMBOL_QUALIFIED_BYTES, MAX_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
};
pub use symbol_substring::{
    SymbolSubstringEntry, SymbolSubstringOutcome, SymbolSubstringQueryError,
    SymbolSubstringTopKPage, SymbolSubstringTopKWork, DEFAULT_SYMBOL_SUBSTRING_LIMIT,
    MAX_SYMBOL_SUBSTRING_BYTES, MAX_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
};
pub use xref_parse::{language_capabilities, LanguageCapability};

/// Build provenance baked in by `build.rs`. `unknown` is explicit when git
/// metadata was unavailable; it is never a fabricated SHA.
#[derive(Debug, Clone, Copy)]
pub struct BuildInfo {
    pub version: &'static str,
    pub commit: &'static str,
    pub dirty: &'static str,
    pub index_format: u32,
}

pub fn build_info() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        commit: env!("OPENXREF_GIT_COMMIT"),
        dirty: env!("OPENXREF_GIT_DIRTY"),
        index_format: pipeline::INDEX_FORMAT,
    }
}
