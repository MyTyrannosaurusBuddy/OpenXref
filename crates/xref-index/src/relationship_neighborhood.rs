//! Fixed-snapshot bounded raw SCIP relationship neighborhood (#282).
//!
//! This module is library-only. The public entry point is the pinned
//! [`crate::search::Searcher::relationship_neighborhood`] method; the
//! low-level evaluator stays crate-private so external callers cannot bypass
//! the explicit snapshot pin, symbol existence check, option validation or
//! origin-index fail-closed check.
//!
//! The query is a deterministic, bounded BFS over stored raw
//! `symbol_relationships` evidence for one explicit non-empty origin and one
//! fixed direction (incoming or outgoing). It is **not** a call graph and
//! makes no transitive type/implementation/call inference: only stored rows
//! are returned, and every hop is bounded by explicit depth/node/edge/output
//! byte budgets. It reuses the existing #63 indexed
//! origin+endpoint+row-id `LIMIT K+1` adjacency helper and its exact row
//! projection; it never calls the unbounded `scip_relationships_for_symbol`
//! reader, never scans a full table/graph and never mixes origins.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use thiserror::Error;

use crate::search::Searcher;
use crate::store::{RelationshipDirection, RelationshipEdge};

/// Default and currently only default depth for the bounded neighborhood BFS.
pub const DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH: usize = 1;
/// Hard cap for the requested neighborhood depth (allowed range 1..=2).
pub const MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH: usize = 2;
/// Hard cap on returned/configurable neighborhood nodes (root included).
pub const MAX_RELATIONSHIP_NEIGHBORHOOD_NODES: usize = 64;
/// Hard cap on returned/configurable neighborhood edges.
pub const MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES: usize = 100;
/// Hard cap on the compact UTF-8 projection byte budget (256 KiB).
pub const MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES: usize = 256 * 1024;

/// Explicit budgets and depth for one fixed-snapshot relationship
/// neighborhood query.
///
/// `Default` uses depth 1 and the hard caps for all three budgets. Every
/// caller-supplied value is validated (never clamped): depth must be in
/// `1..=2`, node/edge budgets in `1..=64` / `1..=100`, and output bytes in
/// `1..=256 KiB`. Caller budgets may be smaller than the hard caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationshipNeighborhoodOptions {
    pub depth: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_output_bytes: usize,
}

impl Default for RelationshipNeighborhoodOptions {
    fn default() -> Self {
        Self {
            depth: DEFAULT_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
            max_nodes: MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
            max_edges: MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
            max_output_bytes: MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
        }
    }
}

/// One discovered symbol handle in a relation neighborhood.
///
/// Nodes are unique by this snapshot's `symbol_id` and reported in discovery
/// order (root first at depth 0, then minimum discovery depth). No location
/// or span is included or fabricated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipNeighborhoodNode {
    pub symbol_id: i64,
    pub depth: usize,
}

/// Why a neighborhood result is partial rather than a complete view of the
/// requested depth-bounded scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationshipNeighborhoodPartialReason {
    /// The next reachable symbol would exceed the node budget (root included).
    NodeBudget,
    /// More stored adjacency rows exist beyond the edge budget / lookahead.
    EdgeBudget,
    /// The next node and/or raw edge does not fit the compact projection byte
    /// budget. Raw evidence values are never truncated to make them fit.
    OutputByteBudget,
}

impl RelationshipNeighborhoodPartialReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NodeBudget => "node_budget",
            Self::EdgeBudget => "edge_budget",
            Self::OutputByteBudget => "output_byte_budget",
        }
    }
}

/// Explicit partial status: never silently treat unread adjacency as zero
/// edges or pretend the requested depth-bounded scope was exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationshipNeighborhoodPartial {
    pub reason: RelationshipNeighborhoodPartialReason,
    /// Nodes whose adjacency query was actually executed.
    pub expanded_nodes: usize,
    /// In-scope non-leaf nodes in `nodes` whose adjacency was not read.
    pub unexpanded_nodes: usize,
}

/// Measured work and independently checkable query bounds for one
/// neighborhood call.
///
/// `expanded_nodes` counts nodes whose adjacency read was executed (each
/// expansion performs exactly one `adjacency_queries` SQL SELECT through the
/// shared #63 origin+endpoint+row-id `LIMIT remaining+1` helper).
/// `candidate_rows_read` counts rows actually fetched by those adjacency
/// SELECTs, including the single K+1 lookahead row used to prove truncation
/// (and any rows fetched by the lookahead-only query after the edge budget is
/// full). `candidate_rows_evaluated` counts returned adjacency rows inspected
/// by the BFS loop; rows fetched but not inspected (lookahead or early stop)
/// are never reported as zero edges. `sqlite_vm_steps` is the measured sum of
/// SQLite VM steps over the adjacency SELECT statements only (the constant
/// `symbol_exists` and `sqlite_master` index probes are excluded).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RelationshipNeighborhoodWork {
    pub algorithm: &'static str,
    pub expanded_nodes: usize,
    pub unexpanded_nodes: usize,
    pub adjacency_queries: usize,
    pub candidate_rows_read: usize,
    pub candidate_rows_evaluated: usize,
    pub sqlite_vm_steps: usize,
}

/// Result of one fixed-snapshot raw SCIP relationship neighborhood query.
///
/// `edges` are unmodified [`RelationshipEdge`] raw evidence values in
/// deterministic BFS expansion order (each expanded node's incident edges in
/// ascending relationship row id, nodes expanded in discovery order). Every
/// emitted edge's two endpoint `symbol_id`s are present in `nodes`; no broken,
/// fabricated or cross-origin edges are returned. `nodes` are unique by
/// `symbol_id` with minimum discovery depth (root depth 0). There is no
/// cursor, session or automatic pagination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipNeighborhood {
    pub snapshot_id: String,
    pub root_symbol_id: i64,
    pub origin: String,
    pub direction: RelationshipDirection,
    pub depth: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_output_bytes: usize,
    /// UTF-8 byte length of the canonical compact JSON projection
    /// `{"root_symbol_id":...,"nodes":[{"symbol_id":...,"depth":...},...],
    /// "edges":[<RelationshipEdge fields>...]}` for exactly the returned core
    /// payload. Echo fields, partial metadata and work counters are excluded.
    pub output_bytes: usize,
    pub nodes: Vec<RelationshipNeighborhoodNode>,
    pub edges: Vec<RelationshipEdge>,
    pub partial: Option<RelationshipNeighborhoodPartial>,
    pub work: RelationshipNeighborhoodWork,
}

/// Typed errors for the fixed-snapshot bounded relationship neighborhood.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RelationshipNeighborhoodError {
    #[error(
        "relationship neighborhood snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("unknown symbol handle {symbol_id} in snapshot {snapshot_id:?}")]
    UnknownSymbol { snapshot_id: String, symbol_id: i64 },
    #[error("invalid relationship neighborhood origin: {message}")]
    InvalidOrigin { message: &'static str },
    #[error("relationship neighborhood depth {depth} must be between 1 and {max}")]
    InvalidDepth { depth: usize, max: usize },
    #[error("relationship neighborhood node budget {value} must be between 1 and {max}")]
    InvalidMaxNodes { value: usize, max: usize },
    #[error("relationship neighborhood edge budget {value} must be between 1 and {max}")]
    InvalidMaxEdges { value: usize, max: usize },
    #[error("relationship neighborhood output byte budget {value} must be between 1 and {max}")]
    InvalidMaxOutputBytes { value: usize, max: usize },
    #[error(
        "relationship neighborhood output byte budget {limit} is smaller than the required root projection {required_bytes} bytes"
    )]
    OutputByteBudgetTooSmall { required_bytes: usize, limit: usize },
    #[error(
        "snapshot lacks required relationship origin index {index}; build a fresh index in a new output directory and re-import SCIP with the original origin(s)"
    )]
    MissingOriginIndex { index: &'static str },
    #[error("relationship neighborhood storage error: {message}")]
    Storage { message: String },
}

const NEIGHBORHOOD_ALGORITHM: &str = "sqlite_symbol_relationships_origin_index_bfs";

#[derive(Serialize)]
struct ProjectedNode {
    symbol_id: i64,
    depth: usize,
}

#[derive(Serialize)]
struct ProjectedEdge<'a> {
    relationship_id: i64,
    origin: &'a str,
    source_symbol: &'a str,
    target_symbol: &'a str,
    source_symbol_id: i64,
    target_symbol_id: i64,
    source_file_id: Option<i64>,
    source_file: Option<&'a str>,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
}

fn node_projection_bytes(node: &RelationshipNeighborhoodNode) -> usize {
    serde_json::to_vec(&ProjectedNode {
        symbol_id: node.symbol_id,
        depth: node.depth,
    })
    .expect("serialize relationship neighborhood node projection")
    .len()
}

fn edge_projection_bytes(edge: &RelationshipEdge) -> usize {
    serde_json::to_vec(&ProjectedEdge {
        relationship_id: edge.relationship_id,
        origin: &edge.origin,
        source_symbol: &edge.source_symbol,
        target_symbol: &edge.target_symbol,
        source_symbol_id: edge.source_symbol_id,
        target_symbol_id: edge.target_symbol_id,
        source_file_id: edge.source_file_id,
        source_file: edge.source_file.as_deref(),
        is_reference: edge.is_reference,
        is_implementation: edge.is_implementation,
        is_type_definition: edge.is_type_definition,
        is_definition: edge.is_definition,
    })
    .expect("serialize relationship neighborhood edge projection")
    .len()
}

/// Exact compact UTF-8 byte length of the canonical JSON projection:
/// `{"root_symbol_id":<id>,"nodes":[...],"edges":[...]}` with no spaces.
fn compact_projection_bytes(
    root_symbol_id: i64,
    node_json_sum: usize,
    node_count: usize,
    edge_json_sum: usize,
    edge_count: usize,
) -> usize {
    const HEADER_PREFIX: &str = "{\"root_symbol_id\":";
    const BETWEEN_NODES: &str = ",\"nodes\":[";
    const BETWEEN_EDGES: &str = "],\"edges\":[";
    const FOOTER: &str = "]}";
    HEADER_PREFIX.len()
        + root_symbol_id.to_string().len()
        + BETWEEN_NODES.len()
        + node_json_sum
        + node_count.saturating_sub(1)
        + BETWEEN_EDGES.len()
        + edge_json_sum
        + edge_count.saturating_sub(1)
        + FOOTER.len()
}

fn validate_origin(origin: &str) -> Result<(), RelationshipNeighborhoodError> {
    if origin.is_empty() {
        return Err(RelationshipNeighborhoodError::InvalidOrigin {
            message: "origin must be a non-empty explicit string",
        });
    }
    if origin.contains('\0') {
        return Err(RelationshipNeighborhoodError::InvalidOrigin {
            message: "origin must not contain NUL",
        });
    }
    Ok(())
}

fn validate_options(
    origin: &str,
    options: RelationshipNeighborhoodOptions,
) -> Result<(), RelationshipNeighborhoodError> {
    validate_origin(origin)?;
    if options.depth == 0 || options.depth > MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH {
        return Err(RelationshipNeighborhoodError::InvalidDepth {
            depth: options.depth,
            max: MAX_RELATIONSHIP_NEIGHBORHOOD_DEPTH,
        });
    }
    if options.max_nodes == 0 || options.max_nodes > MAX_RELATIONSHIP_NEIGHBORHOOD_NODES {
        return Err(RelationshipNeighborhoodError::InvalidMaxNodes {
            value: options.max_nodes,
            max: MAX_RELATIONSHIP_NEIGHBORHOOD_NODES,
        });
    }
    if options.max_edges == 0 || options.max_edges > MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES {
        return Err(RelationshipNeighborhoodError::InvalidMaxEdges {
            value: options.max_edges,
            max: MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
        });
    }
    if options.max_output_bytes == 0
        || options.max_output_bytes > MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES
    {
        return Err(RelationshipNeighborhoodError::InvalidMaxOutputBytes {
            value: options.max_output_bytes,
            max: MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
        });
    }
    Ok(())
}

fn storage_error(error: anyhow::Error) -> RelationshipNeighborhoodError {
    RelationshipNeighborhoodError::Storage {
        message: error.to_string(),
    }
}

/// Crate-private evaluator called only after [`Searcher::relationship_neighborhood`]
/// has validated the exact snapshot pin. Validation order is: origin/depth/
/// budgets, symbol handle existence, required composite origin index, root
/// byte-budget minimum, then bounded BFS.
pub(crate) fn query_relationship_neighborhood(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
    origin: &str,
    direction: RelationshipDirection,
    options: RelationshipNeighborhoodOptions,
) -> Result<RelationshipNeighborhood, RelationshipNeighborhoodError> {
    validate_options(origin, options)?;

    let store = searcher.store();
    if !store.symbol_exists(symbol_id).map_err(storage_error)? {
        return Err(RelationshipNeighborhoodError::UnknownSymbol {
            snapshot_id: snapshot_id.to_string(),
            symbol_id,
        });
    }
    let required_index = match direction {
        RelationshipDirection::Outgoing => "idx_relationships_source_origin",
        RelationshipDirection::Incoming => "idx_relationships_target_origin",
    };
    if !store.has_index(required_index).map_err(storage_error)? {
        return Err(RelationshipNeighborhoodError::MissingOriginIndex {
            index: required_index,
        });
    }

    let root = RelationshipNeighborhoodNode {
        symbol_id,
        depth: 0,
    };
    let mut node_json_sum = node_projection_bytes(&root);
    let root_bytes = compact_projection_bytes(symbol_id, node_json_sum, 1, 0, 0);
    if root_bytes > options.max_output_bytes {
        return Err(RelationshipNeighborhoodError::OutputByteBudgetTooSmall {
            required_bytes: root_bytes,
            limit: options.max_output_bytes,
        });
    }

    let mut nodes = vec![root];
    let mut depth_by_id: HashMap<i64, usize> = HashMap::from([(symbol_id, 0usize)]);
    let mut edges: Vec<RelationshipEdge> = Vec::new();
    let mut edge_ids: HashSet<i64> = HashSet::new();
    let mut edge_json_sum = 0usize;
    let mut output_bytes = root_bytes;

    let mut next_index = 0usize;
    let mut expanded_nodes = 0usize;
    let mut adjacency_queries = 0usize;
    let mut candidate_rows_read = 0usize;
    let mut candidate_rows_evaluated = 0usize;
    let mut sqlite_vm_steps = 0usize;
    let mut partial_reason: Option<RelationshipNeighborhoodPartialReason> = None;

    'bfs: while next_index < nodes.len() {
        let current = &nodes[next_index];
        let current_id = current.symbol_id;
        let current_depth = current.depth;
        next_index += 1;
        if current_depth >= options.depth {
            continue;
        }
        let remaining_edges = options.max_edges.saturating_sub(edges.len());
        let (adjacency, adjacency_truncated, vm_steps) = store
            .relationships_one_hop_for_symbol_with_metrics(
                current_id,
                direction,
                Some(origin),
                remaining_edges,
            )
            .map_err(storage_error)?;
        expanded_nodes += 1;
        adjacency_queries += 1;
        sqlite_vm_steps = sqlite_vm_steps.saturating_add(vm_steps);
        candidate_rows_read = candidate_rows_read
            .saturating_add(adjacency.len())
            .saturating_add(usize::from(adjacency_truncated));

        for edge in adjacency {
            candidate_rows_evaluated += 1;
            if edge_ids.contains(&edge.relationship_id) {
                continue;
            }
            let other = match direction {
                RelationshipDirection::Outgoing => edge.target_symbol_id,
                RelationshipDirection::Incoming => edge.source_symbol_id,
            };
            let is_new_node = !depth_by_id.contains_key(&other);
            if is_new_node && nodes.len() >= options.max_nodes {
                partial_reason = Some(RelationshipNeighborhoodPartialReason::NodeBudget);
                break 'bfs;
            }
            if edges.len() >= options.max_edges {
                partial_reason = Some(RelationshipNeighborhoodPartialReason::EdgeBudget);
                break 'bfs;
            }
            let candidate_node = is_new_node.then(|| RelationshipNeighborhoodNode {
                symbol_id: other,
                depth: current_depth + 1,
            });
            let candidate_node_json = candidate_node.as_ref().map(node_projection_bytes);
            let candidate_edge_json = edge_projection_bytes(&edge);
            let candidate_node_count = nodes.len() + usize::from(is_new_node);
            let candidate_node_sum = node_json_sum + candidate_node_json.unwrap_or(0);
            let candidate_edge_count = edges.len() + 1;
            let candidate_edge_sum = edge_json_sum + candidate_edge_json;
            let candidate_output_bytes = compact_projection_bytes(
                symbol_id,
                candidate_node_sum,
                candidate_node_count,
                candidate_edge_sum,
                candidate_edge_count,
            );
            if candidate_output_bytes > options.max_output_bytes {
                partial_reason = Some(RelationshipNeighborhoodPartialReason::OutputByteBudget);
                break 'bfs;
            }

            if let Some(node) = candidate_node {
                depth_by_id.insert(other, current_depth + 1);
                nodes.push(node);
                node_json_sum = candidate_node_sum;
            }
            edge_ids.insert(edge.relationship_id);
            edges.push(edge);
            edge_json_sum = candidate_edge_sum;
            output_bytes = candidate_output_bytes;
        }

        if adjacency_truncated {
            partial_reason = Some(RelationshipNeighborhoodPartialReason::EdgeBudget);
            break 'bfs;
        }
    }

    let unexpanded_nodes = nodes
        .iter()
        .skip(next_index)
        .filter(|node| node.depth < options.depth)
        .count();
    let partial = partial_reason.map(|reason| RelationshipNeighborhoodPartial {
        reason,
        expanded_nodes,
        unexpanded_nodes,
    });
    let work = RelationshipNeighborhoodWork {
        algorithm: NEIGHBORHOOD_ALGORITHM,
        expanded_nodes,
        unexpanded_nodes,
        adjacency_queries,
        candidate_rows_read,
        candidate_rows_evaluated,
        sqlite_vm_steps,
    };
    Ok(RelationshipNeighborhood {
        snapshot_id: snapshot_id.to_string(),
        root_symbol_id: symbol_id,
        origin: origin.to_string(),
        direction,
        depth: options.depth,
        max_nodes: options.max_nodes,
        max_edges: options.max_edges,
        max_output_bytes: options.max_output_bytes,
        output_bytes,
        nodes,
        edges,
        partial,
        work,
    })
}
