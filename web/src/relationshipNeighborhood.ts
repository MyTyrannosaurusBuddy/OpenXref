// Pure closed-contract validator for #293 GET
// /api/v1/symbols/relationship-neighborhood, shared by the Web panel and
// hermetic parity tests. Mirrors tools/test_api_v1_schema.py
// check_relationship_neighborhood_data_semantics without re-running BFS.

export const RELATIONSHIP_NEIGHBORHOOD_ENDPOINT =
  '/api/v1/symbols/relationship-neighborhood'
export const RELATIONSHIP_NEIGHBORHOOD_DEFAULT_DEPTH = 1
export const RELATIONSHIP_NEIGHBORHOOD_MAX_DEPTH = 2
export const RELATIONSHIP_NEIGHBORHOOD_MAX_NODES = 64
export const RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES = 100
export const RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES = 262144
export const RELATIONSHIP_NEIGHBORHOOD_ALGORITHM =
  'sqlite_symbol_relationships_origin_index_bfs'

export interface RelationshipNeighborhoodNode {
  symbol_id: number
  depth: number
}

export interface RelationshipNeighborhoodEdge {
  relationship_id: number
  origin: string
  source_symbol: string
  target_symbol: string
  source_symbol_id: number
  target_symbol_id: number
  source_file_id: number
  source_file: string | null
  is_reference: boolean
  is_implementation: boolean
  is_type_definition: boolean
  is_definition: boolean
}

export interface RelationshipNeighborhoodPartial {
  reason: 'node_budget' | 'edge_budget' | 'output_byte_budget'
  expanded_nodes: number
  unexpanded_nodes: number
}

export interface RelationshipNeighborhoodWork {
  algorithm: string
  expanded_nodes: number
  unexpanded_nodes: number
  adjacency_queries: number
  candidate_rows_read: number
  candidate_rows_evaluated: number
  sqlite_vm_steps: number
}

export interface RelationshipNeighborhoodResponse {
  snapshot_id: string
  root_symbol_id: number
  origin: string
  direction: 'incoming' | 'outgoing'
  depth: number
  max_nodes: number
  max_edges: number
  max_output_bytes: number
  nodes: RelationshipNeighborhoodNode[]
  edges: RelationshipNeighborhoodEdge[]
  partial: RelationshipNeighborhoodPartial | null
  work: RelationshipNeighborhoodWork
  output_bytes: number
}

export interface RelationshipNeighborhoodExpectation {
  snapshotId: string
  symbolId: number
  origin: string
  direction: 'incoming' | 'outgoing'
  depth: number
  maxNodes?: number
  maxEdges?: number
  maxOutputBytes?: number
}

export class RelationshipNeighborhoodResponseError extends Error {
  readonly code: 'snapshot_mismatch' | 'response_mismatch'

  constructor(
    code: 'snapshot_mismatch' | 'response_mismatch',
    message: string,
  ) {
    super(message)
    this.name = 'RelationshipNeighborhoodResponseError'
    this.code = code
  }
}

function fail(message: string, code: 'snapshot_mismatch' | 'response_mismatch' = 'response_mismatch'): never {
  throw new RelationshipNeighborhoodResponseError(code, message)
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function hasExactKeys(
  value: Record<string, unknown>,
  keys: readonly string[],
): boolean {
  const actual = Object.keys(value)
  return (
    actual.length === keys.length &&
    keys.every((key) => Object.prototype.hasOwnProperty.call(value, key))
  )
}

function isValidUtf8Text(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index)
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(index + 1)
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false
      index += 1
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return false
    }
  }
  return true
}

function requireUtf8String(value: unknown, label: string): string {
  if (typeof value !== 'string' || !isValidUtf8Text(value)) {
    fail(`relationship neighborhood ${label} must be a UTF-8 string`)
  }
  return value
}

function requireSafeInt(
  value: unknown,
  label: string,
  minimum: number,
  maximum: number,
): number {
  if (
    typeof value !== 'number' ||
    !Number.isSafeInteger(value) ||
    value < minimum ||
    value > maximum
  ) {
    fail(
      `relationship neighborhood ${label} must be a safe integer in ${minimum}..=${maximum}`,
    )
  }
  return value
}

function requireString(value: unknown, label: string): string {
  if (typeof value !== 'string') {
    fail(`relationship neighborhood ${label} must be a string`)
  }
  return value
}

function requireBoolean(value: unknown, label: string): boolean {
  if (typeof value !== 'boolean') {
    fail(`relationship neighborhood ${label} must be boolean`)
  }
  return value
}

const TOP_FIELDS = [
  'snapshot_id',
  'root_symbol_id',
  'origin',
  'direction',
  'depth',
  'max_nodes',
  'max_edges',
  'max_output_bytes',
  'nodes',
  'edges',
  'partial',
  'work',
  'output_bytes',
] as const
const NODE_FIELDS = ['symbol_id', 'depth'] as const
const EDGE_FIELDS = [
  'relationship_id',
  'origin',
  'source_symbol',
  'target_symbol',
  'source_symbol_id',
  'target_symbol_id',
  'source_file_id',
  'source_file',
  'is_reference',
  'is_implementation',
  'is_type_definition',
  'is_definition',
] as const
const PARTIAL_FIELDS = ['reason', 'expanded_nodes', 'unexpanded_nodes'] as const
const WORK_FIELDS = [
  'algorithm',
  'expanded_nodes',
  'unexpanded_nodes',
  'adjacency_queries',
  'candidate_rows_read',
  'candidate_rows_evaluated',
  'sqlite_vm_steps',
] as const

const encoder = new TextEncoder()

function coreJsonBytes(
  rootSymbolId: number,
  nodes: RelationshipNeighborhoodNode[],
  edges: RelationshipNeighborhoodEdge[],
): number {
  const parts: string[] = []
  parts.push(`{"root_symbol_id":${JSON.stringify(rootSymbolId)},"nodes":[`)
  nodes.forEach((node, index) => {
    if (index > 0) parts.push(',')
    parts.push(
      `{"symbol_id":${JSON.stringify(node.symbol_id)},"depth":${JSON.stringify(node.depth)}}`,
    )
  })
  parts.push('],"edges":[')
  edges.forEach((edge, index) => {
    if (index > 0) parts.push(',')
    parts.push('{')
    EDGE_FIELDS.forEach((field, fieldIndex) => {
      if (fieldIndex > 0) parts.push(',')
      parts.push(`${JSON.stringify(field)}:${JSON.stringify(edge[field])}`)
    })
    parts.push('}')
  })
  parts.push(']}')
  return encoder.encode(parts.join('')).length
}

export function validateRelationshipNeighborhoodResponse(
  raw: unknown,
  expected: RelationshipNeighborhoodExpectation,
): RelationshipNeighborhoodResponse {
  if (!isRecord(raw)) {
    fail('relationship neighborhood response is not an object')
  }
  if (!hasExactKeys(raw, TOP_FIELDS)) {
    fail('relationship neighborhood response fields do not match closed 13-field contract')
  }
  const snapshotId = requireUtf8String(raw.snapshot_id, 'snapshot_id')
  if (
    !snapshotId ||
    snapshotId === '.' ||
    snapshotId === '..' ||
    /[/\\:\0]/.test(snapshotId)
  ) {
    fail('relationship neighborhood snapshot_id is not a safe generation component')
  }
  if (snapshotId !== expected.snapshotId) {
    fail(
      `relationship neighborhood response snapshot_id does not match pinned snapshot ${expected.snapshotId}`,
      'snapshot_mismatch',
    )
  }
  const rootSymbolId = requireSafeInt(
    raw.root_symbol_id,
    'root_symbol_id',
    1,
    Number.MAX_SAFE_INTEGER,
  )
  if (rootSymbolId !== expected.symbolId) {
    fail('relationship neighborhood root_symbol_id does not match requested symbol_id')
  }
  const origin = requireUtf8String(raw.origin, 'origin')
  if (!origin || origin.includes('\0')) {
    fail('relationship neighborhood origin must be non-empty NUL-free text')
  }
  if (origin !== expected.origin) {
    fail('relationship neighborhood response origin does not match requested origin')
  }
  const direction = requireString(raw.direction, 'direction')
  if (direction !== 'incoming' && direction !== 'outgoing') {
    fail('relationship neighborhood direction is invalid')
  }
  if (direction !== expected.direction) {
    fail('relationship neighborhood response direction does not match requested direction')
  }
  const depth = requireSafeInt(
    raw.depth,
    'depth',
    RELATIONSHIP_NEIGHBORHOOD_DEFAULT_DEPTH,
    RELATIONSHIP_NEIGHBORHOOD_MAX_DEPTH,
  )
  if (depth !== expected.depth) {
    fail('relationship neighborhood response depth does not match requested depth')
  }
  const maxNodes = requireSafeInt(
    raw.max_nodes,
    'max_nodes',
    1,
    RELATIONSHIP_NEIGHBORHOOD_MAX_NODES,
  )
  const maxEdges = requireSafeInt(
    raw.max_edges,
    'max_edges',
    1,
    RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES,
  )
  const maxOutputBytes = requireSafeInt(
    raw.max_output_bytes,
    'max_output_bytes',
    1,
    RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES,
  )
  if (
    maxNodes !== (expected.maxNodes ?? RELATIONSHIP_NEIGHBORHOOD_MAX_NODES) ||
    maxEdges !== (expected.maxEdges ?? RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES) ||
    maxOutputBytes !==
      (expected.maxOutputBytes ?? RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES)
  ) {
    fail('relationship neighborhood response option echoes do not match requested bounds')
  }

  const rawNodes = raw.nodes
  if (
    !Array.isArray(rawNodes) ||
    rawNodes.length < 1 ||
    rawNodes.length > RELATIONSHIP_NEIGHBORHOOD_MAX_NODES ||
    rawNodes.length > maxNodes
  ) {
    fail('relationship neighborhood nodes must be an array 1..=max_nodes')
  }
  const nodeDepth = new Map<number, number>()
  const nodeIndex = new Map<number, number>()
  const orderedNodeIds: number[] = []
  const nodes: RelationshipNeighborhoodNode[] = []
  rawNodes.forEach((value, index) => {
    if (!isRecord(value) || !hasExactKeys(value, NODE_FIELDS)) {
      fail(`relationship neighborhood nodes[${index}] must be a closed 2-field object`)
    }
    const symbolId = requireSafeInt(
      value.symbol_id,
      `nodes[${index}].symbol_id`,
      1,
      Number.MAX_SAFE_INTEGER,
    )
    const nodeDepthValue = requireSafeInt(
      value.depth,
      `nodes[${index}].depth`,
      0,
      depth,
    )
    if (nodeDepth.has(symbolId)) {
      fail(`relationship neighborhood duplicate node ${symbolId}`)
    }
    nodeDepth.set(symbolId, nodeDepthValue)
    nodeIndex.set(symbolId, orderedNodeIds.length)
    orderedNodeIds.push(symbolId)
    nodes.push({ symbol_id: symbolId, depth: nodeDepthValue })
    if (index > 0 && nodes[index - 1].depth > nodeDepthValue) {
      fail(
        'relationship neighborhood nodes must be in nondecreasing BFS discovery depth order',
      )
    }
  })
  if (orderedNodeIds[0] !== rootSymbolId || nodeDepth.get(rootSymbolId) !== 0) {
    fail('relationship neighborhood root node must be first at depth 0')
  }

  const rawEdges = raw.edges
  if (
    !Array.isArray(rawEdges) ||
    rawEdges.length > maxEdges ||
    rawEdges.length > RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES
  ) {
    fail('relationship neighborhood edges must be an array <= max_edges')
  }
  const edgeIds = new Set<number>()
  const seenParent = new Set<number>()
  const edgeBatches: Array<{
    ownerIndex: number
    relationshipId: number
    otherId: number
  }> = []
  const edges: RelationshipNeighborhoodEdge[] = []
  rawEdges.forEach((value, index) => {
    if (!isRecord(value) || !hasExactKeys(value, EDGE_FIELDS)) {
      fail(`relationship neighborhood edges[${index}] must be a closed 12-field object`)
    }
    const relationshipId = requireSafeInt(
      value.relationship_id,
      `edges[${index}].relationship_id`,
      -Number.MAX_SAFE_INTEGER,
      Number.MAX_SAFE_INTEGER,
    )
    if (edgeIds.has(relationshipId)) {
      fail(`relationship neighborhood duplicate relationship_id ${relationshipId}`)
    }
    edgeIds.add(relationshipId)
    const edgeOrigin = requireUtf8String(
      value.origin,
      `edges[${index}].origin`,
    )
    if (edgeOrigin !== origin) {
      fail('relationship neighborhood edge origin does not match response origin')
    }
    const sourceSymbol = requireUtf8String(
      value.source_symbol,
      `edges[${index}].source_symbol`,
    )
    const targetSymbol = requireUtf8String(
      value.target_symbol,
      `edges[${index}].target_symbol`,
    )
    const sourceId = requireSafeInt(
      value.source_symbol_id,
      `edges[${index}].source_symbol_id`,
      1,
      Number.MAX_SAFE_INTEGER,
    )
    const targetId = requireSafeInt(
      value.target_symbol_id,
      `edges[${index}].target_symbol_id`,
      1,
      Number.MAX_SAFE_INTEGER,
    )
    const sourceDepth = nodeDepth.get(sourceId)
    const targetDepth = nodeDepth.get(targetId)
    if (sourceDepth === undefined || targetDepth === undefined) {
      fail(
        `relationship neighborhood edge ${relationshipId} endpoints must both be present in nodes`,
      )
    }
    const sourceFileId = requireSafeInt(
      value.source_file_id,
      `edges[${index}].source_file_id`,
      -Number.MAX_SAFE_INTEGER,
      Number.MAX_SAFE_INTEGER,
    )
    const sourceFile =
      value.source_file === null
        ? null
        : requireUtf8String(
            value.source_file,
            `edges[${index}].source_file`,
          )
    const isReference = requireBoolean(
      value.is_reference,
      `edges[${index}].is_reference`,
    )
    const isImplementation = requireBoolean(
      value.is_implementation,
      `edges[${index}].is_implementation`,
    )
    const isTypeDefinition = requireBoolean(
      value.is_type_definition,
      `edges[${index}].is_type_definition`,
    )
    const isDefinition = requireBoolean(
      value.is_definition,
      `edges[${index}].is_definition`,
    )
    if (direction === 'outgoing') {
      if (sourceDepth >= depth) {
        fail(
          `relationship neighborhood outgoing edge ${relationshipId} source depth not expanded`,
        )
      }
      if (targetDepth > sourceDepth + 1) {
        fail(
          `relationship neighborhood outgoing edge ${relationshipId} target depth gap > 1`,
        )
      }
      if (targetDepth === sourceDepth + 1) seenParent.add(targetId)
      edgeBatches.push({
        ownerIndex: nodeIndex.get(sourceId)!,
        relationshipId,
        otherId: targetId,
      })
    } else {
      if (targetDepth >= depth) {
        fail(
          `relationship neighborhood incoming edge ${relationshipId} target depth not expanded`,
        )
      }
      if (sourceDepth > targetDepth + 1) {
        fail(
          `relationship neighborhood incoming edge ${relationshipId} source depth gap > 1`,
        )
      }
      if (sourceDepth === targetDepth + 1) seenParent.add(sourceId)
      edgeBatches.push({
        ownerIndex: nodeIndex.get(targetId)!,
        relationshipId,
        otherId: sourceId,
      })
    }
    edges.push({
      relationship_id: relationshipId,
      origin: edgeOrigin,
      source_symbol: sourceSymbol,
      target_symbol: targetSymbol,
      source_symbol_id: sourceId,
      target_symbol_id: targetId,
      source_file_id: sourceFileId,
      source_file: sourceFile,
      is_reference: isReference,
      is_implementation: isImplementation,
      is_type_definition: isTypeDefinition,
      is_definition: isDefinition,
    })
  })
  for (const nodeId of orderedNodeIds.slice(1)) {
    const nodeD = nodeDepth.get(nodeId)!
    if (nodeD < 1) {
      fail('relationship neighborhood non-root node must have depth >= 1')
    }
    if (!seenParent.has(nodeId)) {
      fail(
        `relationship neighborhood node ${nodeId} at depth ${nodeD} lacks returned discovery edge from depth ${nodeD - 1}`,
      )
    }
  }

  const outputBytes = requireSafeInt(
    raw.output_bytes,
    'output_bytes',
    1,
    RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES,
  )
  if (outputBytes > maxOutputBytes) {
    fail('relationship neighborhood output_bytes exceeds max_output_bytes')
  }
  const exactCoreBytes = coreJsonBytes(rootSymbolId, nodes, edges)
  if (outputBytes !== exactCoreBytes) {
    fail(
      `relationship neighborhood output_bytes ${outputBytes} != exact compact core UTF-8 JSON bytes ${exactCoreBytes}`,
    )
  }

  const rawWork = raw.work
  if (!isRecord(rawWork) || !hasExactKeys(rawWork, WORK_FIELDS)) {
    fail('relationship neighborhood work must be a closed 7-field object')
  }
  const algorithm = requireString(rawWork.algorithm, 'work.algorithm')
  if (algorithm !== RELATIONSHIP_NEIGHBORHOOD_ALGORITHM) {
    fail('relationship neighborhood work.algorithm mismatch')
  }
  const expandedNodes = requireSafeInt(
    rawWork.expanded_nodes,
    'work.expanded_nodes',
    1,
    RELATIONSHIP_NEIGHBORHOOD_MAX_NODES,
  )
  const unexpandedNodes = requireSafeInt(
    rawWork.unexpanded_nodes,
    'work.unexpanded_nodes',
    0,
    RELATIONSHIP_NEIGHBORHOOD_MAX_NODES - 1,
  )
  const adjacencyQueries = requireSafeInt(
    rawWork.adjacency_queries,
    'work.adjacency_queries',
    1,
    RELATIONSHIP_NEIGHBORHOOD_MAX_NODES,
  )
  const rowsRead = requireSafeInt(
    rawWork.candidate_rows_read,
    'work.candidate_rows_read',
    0,
    64 * (RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES + 1),
  )
  const rowsEvaluated = requireSafeInt(
    rawWork.candidate_rows_evaluated,
    'work.candidate_rows_evaluated',
    0,
    64 * (RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES + 1),
  )
  const vmSteps = requireSafeInt(
    rawWork.sqlite_vm_steps,
    'work.sqlite_vm_steps',
    1,
    Number.MAX_SAFE_INTEGER,
  )
  if (expandedNodes > nodes.length) {
    fail('relationship neighborhood work.expanded_nodes > len(nodes)')
  }
  if (adjacencyQueries !== expandedNodes) {
    fail('relationship neighborhood work.adjacency_queries != expanded_nodes')
  }
  const inScopeNodes = nodes.filter((node) => node.depth < depth).length
  if (
    expandedNodes + unexpandedNodes !== inScopeNodes ||
    expandedNodes > inScopeNodes
  ) {
    fail(
      'relationship neighborhood expanded+unexpanded does not match in-scope non-leaf nodes',
    )
  }
  if (rowsEvaluated > rowsRead) {
    fail('relationship neighborhood candidate_rows_evaluated > candidate_rows_read')
  }
  if (rowsRead > expandedNodes * (maxEdges + 1)) {
    fail('relationship neighborhood candidate_rows_read exceeds measured upper bound')
  }
  if (rowsEvaluated < edges.length) {
    fail('relationship neighborhood candidate_rows_evaluated < len(edges)')
  }
  if (vmSteps < expandedNodes) {
    fail('relationship neighborhood sqlite_vm_steps < expanded_nodes')
  }

  let previousOwner: number | null = null
  let previousLocalRelationshipId: number | null = null
  const discoveredNodes = new Set<number>([rootSymbolId])
  let nextDiscoveredNode = 1
  for (const batch of edgeBatches) {
    if (batch.ownerIndex >= expandedNodes) {
      fail(
        `relationship neighborhood edge ${batch.relationshipId} owner index ${batch.ownerIndex} >= expanded_nodes ${expandedNodes}`,
      )
    }
    if (previousOwner !== null) {
      if (batch.ownerIndex < previousOwner) {
        fail(
          `relationship neighborhood edge ${batch.relationshipId} owner batch order is not monotonic`,
        )
      }
      if (
        batch.ownerIndex === previousOwner &&
        previousLocalRelationshipId !== null &&
        batch.relationshipId <= previousLocalRelationshipId
      ) {
        fail(
          `relationship neighborhood edge ${batch.relationshipId} is not strictly ascending after ${previousLocalRelationshipId} in its expanded-node batch`,
        )
      }
    }
    previousOwner = batch.ownerIndex
    previousLocalRelationshipId = batch.relationshipId
    if (!discoveredNodes.has(batch.otherId)) {
      discoveredNodes.add(batch.otherId)
      if (
        nextDiscoveredNode >= orderedNodeIds.length ||
        orderedNodeIds[nextDiscoveredNode] !== batch.otherId
      ) {
        fail(
          `relationship neighborhood node discovery order mismatch: edge ${batch.relationshipId} discovers ${batch.otherId}`,
        )
      }
      nextDiscoveredNode += 1
    }
  }
  if (nextDiscoveredNode !== orderedNodeIds.length) {
    fail('relationship neighborhood nodes are not discovered in returned edge order')
  }

  let partial: RelationshipNeighborhoodPartial | null = null
  if (raw.partial !== null) {
    if (!isRecord(raw.partial) || !hasExactKeys(raw.partial, PARTIAL_FIELDS)) {
      fail('relationship neighborhood partial must be null or a closed 3-field object')
    }
    const reason = requireString(raw.partial.reason, 'partial.reason')
    if (
      reason !== 'node_budget' &&
      reason !== 'edge_budget' &&
      reason !== 'output_byte_budget'
    ) {
      fail('relationship neighborhood partial.reason is invalid')
    }
    const partialExpanded = requireSafeInt(
      raw.partial.expanded_nodes,
      'partial.expanded_nodes',
      1,
      RELATIONSHIP_NEIGHBORHOOD_MAX_NODES,
    )
    const partialUnexpanded = requireSafeInt(
      raw.partial.unexpanded_nodes,
      'partial.unexpanded_nodes',
      0,
      RELATIONSHIP_NEIGHBORHOOD_MAX_NODES - 1,
    )
    if (
      partialExpanded !== expandedNodes ||
      partialUnexpanded !== unexpandedNodes
    ) {
      fail('relationship neighborhood partial/work expanded/unexpanded mismatch')
    }
    partial = {
      reason,
      expanded_nodes: partialExpanded,
      unexpanded_nodes: partialUnexpanded,
    }
  }
  if (partial === null) {
    if (unexpandedNodes !== 0) {
      fail('relationship neighborhood complete result requires unexpanded_nodes=0')
    }
    if (rowsRead !== rowsEvaluated) {
      fail('relationship neighborhood complete result requires candidate_rows_read==candidate_rows_evaluated')
    }
    if (edges.length === 0 && (rowsRead !== 0 || rowsEvaluated !== 0)) {
      fail('relationship neighborhood complete zero-edge result requires zero candidate rows')
    }
  } else {
    if (partial.reason === 'node_budget') {
      if (nodes.length !== maxNodes) {
        fail('relationship neighborhood node_budget partial requires len(nodes)==max_nodes')
      }
      if (edges.length >= maxEdges) {
        fail('relationship neighborhood node_budget partial requires len(edges)<max_edges')
      }
      if (rowsEvaluated !== edges.length + 1) {
        fail('relationship neighborhood node_budget partial requires exactly one evaluated non-appended candidate edge')
      }
    } else if (partial.reason === 'output_byte_budget') {
      if (edges.length >= maxEdges) {
        fail('relationship neighborhood output_byte_budget partial requires len(edges)<max_edges')
      }
      if (rowsEvaluated !== edges.length + 1) {
        fail('relationship neighborhood output_byte_budget partial requires exactly one evaluated non-appended candidate edge')
      }
    } else {
      if (edges.length !== maxEdges) {
        fail('relationship neighborhood edge_budget partial requires len(edges)==max_edges')
      }
      if (rowsEvaluated !== edges.length) {
        fail('relationship neighborhood edge_budget partial requires all returned edges evaluated')
      }
      if (rowsRead !== rowsEvaluated + 1) {
        fail('relationship neighborhood edge_budget partial requires one unevaluated lookahead row')
      }
    }
  }

  return {
    snapshot_id: snapshotId,
    root_symbol_id: rootSymbolId,
    origin,
    direction,
    depth,
    max_nodes: maxNodes,
    max_edges: maxEdges,
    max_output_bytes: maxOutputBytes,
    nodes,
    edges,
    partial,
    work: {
      algorithm,
      expanded_nodes: expandedNodes,
      unexpanded_nodes: unexpandedNodes,
      adjacency_queries: adjacencyQueries,
      candidate_rows_read: rowsRead,
      candidate_rows_evaluated: rowsEvaluated,
      sqlite_vm_steps: vmSteps,
    },
    output_bytes: outputBytes,
  }
}
