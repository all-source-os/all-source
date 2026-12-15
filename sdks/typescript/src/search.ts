import { AllSourceError } from "./types";

/** Parameters of `searchHybrid`. The tenant comes from the credential, never from a parameter. */
export interface HybridSearchParams {
  query: string;
  limit?: number;
  eventType?: string;
  entityId?: string;
  semanticWeight?: number;
  keywordWeight?: number;
}

/** Parameters of `searchSemantic`. */
export interface SemanticSearchParams {
  query: string;
  limit?: number;
  eventType?: string;
  minSimilarity?: number;
}

/** One search hit. Semantic hits carry no `semantic_score` or `keyword_score`. */
export interface SearchHit {
  event_id: string;
  score: number;
  semantic_score?: number | null;
  keyword_score?: number | null;
  event_type: string;
  entity_id: string;
  timestamp: string;
  /** The event's own payload, so a result renders without a second read. */
  payload: unknown;
}

export interface SearchResult {
  hits: SearchHit[];
  /** `X-Allsource-Search-Partial: true`: the tenant hit its index cap and results cover what is indexed. */
  partial: boolean;
  /** `X-Allsource-Search-Mode`, e.g. `"keyword"` when Core has no embedder; `null` when absent. */
  mode: string | null;
}

/** A search refusal: `code` is Core's `error` code, `message` its `message`. */
export class SearchError extends AllSourceError {
  constructor(message: string, status: number, body: unknown, retryAfterMs?: number) {
    super(message, status, body, retryAfterMs);
    this.name = "SearchError";
  }
}

/** `503 index_building` outlasted `searchIndexWait`: the tenant's index is still being built. */
export class SearchIndexBuildingError extends SearchError {
  constructor(message: string, status: number, body: unknown, retryAfterMs?: number) {
    super(message, status, body, retryAfterMs);
    this.name = "SearchIndexBuildingError";
  }
}

/** `503 search_capacity`: Core's search index is full and this tenant cannot enroll. Not retried. */
export class SearchCapacityError extends SearchError {
  constructor(message: string, status: number, body: unknown) {
    super(message, status, body);
    this.name = "SearchCapacityError";
  }
}

/** `503 search_unavailable`: no embedder, the index failed to start, or the query embedding failed. Not retried. */
export class SearchUnavailableError extends SearchError {
  constructor(message: string, status: number, body: unknown) {
    super(message, status, body);
    this.name = "SearchUnavailableError";
  }
}

export const DEFAULT_SEARCH_INDEX_WAIT_MS = 30_000;
export const DEFAULT_INDEX_BUILDING_RETRY_MS = 2_000;

/** The typed error for a search refusal, or `undefined` when the body carries no search code. */
export function searchError(error: AllSourceError): SearchError | undefined {
  const body = error.body;
  if (typeof body !== "object" || body === null) return undefined;
  const record = body as Record<string, unknown>;
  const code = record.error;
  if (typeof code !== "string") return undefined;
  const message = typeof record.message === "string" ? record.message : error.message;
  switch (code) {
    case "index_building":
      return new SearchIndexBuildingError(message, error.status, body, error.retryAfterMs);
    case "search_capacity":
      return new SearchCapacityError(message, error.status, body);
    case "search_unavailable":
      return new SearchUnavailableError(message, error.status, body);
    case "invalid_input":
    case "tenant_mismatch":
      return new SearchError(message, error.status, body);
    default:
      return undefined;
  }
}

export function hybridBody(params: HybridSearchParams): Record<string, unknown> {
  const body: Record<string, unknown> = { query: params.query };
  if (params.limit !== undefined) body.limit = params.limit;
  if (params.eventType !== undefined) body.event_type = params.eventType;
  if (params.entityId !== undefined) body.entity_id = params.entityId;
  if (params.semanticWeight !== undefined) body.semantic_weight = params.semanticWeight;
  if (params.keywordWeight !== undefined) body.keyword_weight = params.keywordWeight;
  return body;
}

export function semanticQuery(params: SemanticSearchParams): Record<string, unknown> {
  return {
    query: params.query,
    limit: params.limit,
    event_type: params.eventType,
    min_similarity: params.minSimilarity,
  };
}

export function searchResult(body: unknown, headers: Headers): SearchResult {
  const results = (body as { results?: SearchHit[] } | null)?.results ?? [];
  return {
    hits: results,
    partial: headers.get("X-Allsource-Search-Partial")?.toLowerCase() === "true",
    mode: headers.get("X-Allsource-Search-Mode"),
  };
}
