import type { Event, SortOrder } from "./types";

/** Query for `listEntities`. Core sorts by last-event time, newest first by default. */
export interface ListEntitiesParams {
  /** Only entities with an event of this type prefix, e.g. `auth.org.`. */
  event_type_prefix?: string;
  limit?: number;
  offset?: number;
  order?: SortOrder;
}

/** One entity in a listing. */
export interface EntitySummary {
  entity_id: string;
  event_count: number;
  last_event_type: string;
  last_event_at: string;
}

/** Response from `listEntities`. Ties break on `entity_id`, so offset paging is stable. */
export interface ListEntitiesResponse {
  entities: EntitySummary[];
  /** Matching entities before `limit` and `offset`. */
  total: number;
  has_more: boolean;
}

/** Options for `detectDuplicates`. */
export interface DetectDuplicatesOptions {
  limit?: number;
  offset?: number;
}

/** Entities sharing the same values for the grouped payload fields. */
export interface DuplicateGroup {
  key: unknown;
  entity_ids: string[];
  count: number;
}

/** Response from `detectDuplicates`: only groups with more than one entity. */
export interface DetectDuplicatesResponse {
  duplicates: DuplicateGroup[];
  total: number;
  has_more: boolean;
}

/** A projection and its state, plus whatever else Core reports for it. */
export interface Projection {
  name: string;
  state?: unknown;
  [key: string]: unknown;
}

/** Response from `listProjections`. */
export interface ProjectionsResponse {
  projections: Projection[];
  total: number;
}

export interface ProjectionReplayEventType {
  event_type: string;
  count: number;
  share: number;
}

export interface ProjectionReplayEntity {
  entity_id: string;
  event_count: number;
}

/** A server-asserted replay safety invariant. */
export interface ProjectionReplayCheck {
  key: string;
  label: string;
  status: string;
  detail: string;
}

/** Read-only impact analysis for one tenant projection replay. */
export interface ProjectionReplayAnalysis {
  projection_name: string;
  projection_title: string;
  projection_kind: string;
  projection_status: string;
  current_entity_count: number;
  total_events: number;
  sampled_events: number;
  analysis_scope: string;
  event_type_distribution: ProjectionReplayEventType[];
  sampled_entity_count: number;
  sampled_entities: ProjectionReplayEntity[];
  first_event_at: string | null;
  last_event_at: string | null;
  analyzed_at: string;
  ready_to_replay: boolean;
  checks: ProjectionReplayCheck[];
  warnings: string[];
}

/** A tenant-scoped projection replay run. */
export interface ProjectionReplayRun {
  replay_id: string;
  projection_name: string;
  status: string;
  started_at: string;
  updated_at: string;
  completed_at: string | null;
  total_events: number;
  processed_events: number;
  failed_events: number;
  progress_percentage: number;
  events_per_second: number;
  error_message: string | null;
}

/** A durable consumer. `cursor_position` is the WAL offset acked so far; `null` replays from the start. */
export interface ConsumerState {
  consumer_id: string;
  event_type_filters: string[];
  cursor_position: number | null;
}

/** A polled event and the WAL offset to ack it at. */
export interface ConsumerEvent {
  position: number;
  event: Event;
}

/** Query for `listStreams`. */
export interface StreamsParams {
  /** Size each stream in bytes. Core walks every event of the tenant. */
  withBytes?: boolean;
  /** Applied when sizing. Core defaults to event count. */
  sort?: "events" | "bytes";
  limit?: number;
  offset?: number;
}

/** One stream. The byte and seven-day fields are present only with `withBytes`. */
export interface StreamInfo {
  stream_id: string;
  event_count: number;
  last_event_at: string | null;
  estimated_bytes?: number | null;
  events_last_7d?: number | null;
}

/** Response from `listStreams`. `total` counts the tenant's streams before `offset` and `limit`. */
export interface ListStreamsResponse {
  streams: StreamInfo[];
  total: number;
  /** `false` when the listing may skip or repeat streams; `incomplete` says why. */
  complete: boolean;
  /**
   * Why `complete` is false: `bytes_unavailable` (sizes asked for and not all
   * sent, as from a Core older than 0.30), `completeness_unknown` (a plain
   * listing without `complete`), `scan_interrupted` (events removed during
   * Core's scan), or Core's own `reason` such as `no_tenant`.
   */
  incomplete: string | null;
}

/** The calling tenant's event census. */
export interface TenantStats {
  event_types: Record<string, number>;
  /** RFC 3339. */
  oldest: string | null;
  /** RFC 3339. */
  newest: string | null;
}
