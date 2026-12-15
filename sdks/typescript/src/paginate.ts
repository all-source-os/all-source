import type { EntitySummary, ListEntitiesParams, ListEntitiesResponse } from "./core-types";
import { type Event, ProtocolError, type QueryEventsParams, type QueryEventsResponse, ReadId } from "./types";

/** Per-page item count when the params set no `limit`. */
export const DEFAULT_PAGE_SIZE = 100;

/**
 * A page that starts at the same item as the previous one means the server
 * dropped `offset` and serves page one forever (Core before the fix for issue
 * #250). Refuse to spin instead of piling up duplicates.
 */
function noProgress(what: string, offset: number, head: string): ProtocolError {
  return new ProtocolError(
    `server ignored \`offset=${offset}\`: this page of ${what} starts at \`${head}\` again, ` +
      "the same item the previous page started at. Core applies `offset` on the list " +
      "endpoints since the fix for issue #250; an older Core drops it and serves page " +
      "one forever. Upgrade Core, or narrow the query so one page covers it."
  );
}

abstract class OffsetPaginator<T> implements AsyncIterable<T[]> {
  readonly pageSize: number;
  private nextOffset: number;
  private exhausted = false;
  private lastHead: string | undefined;

  constructor(limit: number | undefined, offset: number | undefined) {
    this.pageSize = Math.max(1, limit ?? DEFAULT_PAGE_SIZE);
    this.nextOffset = offset ?? 0;
  }

  protected abstract what: string;
  protected abstract fetchPage(
    limit: number,
    offset: number
  ): Promise<{ items: T[]; hasMore: boolean | undefined }>;
  protected abstract idOf(item: T): string;

  /** Offset the next page starts at: how many items were consumed so far. */
  get offset(): number {
    return this.nextOffset;
  }

  get isExhausted(): boolean {
    return this.exhausted;
  }

  /** The next page, or `null` once every page was read. */
  async nextPage(): Promise<T[] | null> {
    if (this.exhausted) return null;
    const requested = this.nextOffset;
    const { items, hasMore } = await this.fetchPage(this.pageSize, requested);
    const first = items[0];
    const head = first === undefined ? undefined : this.idOf(first);
    if (requested > 0 && head !== undefined && head === this.lastHead) {
      this.exhausted = true;
      throw noProgress(this.what, requested, head);
    }
    this.lastHead = head;
    this.nextOffset += items.length;
    // `has_more` is absent from an older Core: a short page ends the walk.
    if (hasMore === false || items.length < this.pageSize) this.exhausted = true;
    return items.length === 0 ? null : items;
  }

  /** Every remaining item in one array. Holds the whole result in memory. */
  async collectAll(): Promise<T[]> {
    const all: T[] = [];
    for await (const page of this) all.push(...page);
    return all;
  }

  async *[Symbol.asyncIterator](): AsyncIterator<T[]> {
    for (;;) {
      const page = await this.nextPage();
      if (page === null) return;
      yield page;
    }
  }
}

/**
 * Offset walk over `queryEvents`. Every page carries the same `read_id`.
 * Ascending order is stable for an append-only stream; a descending walk of a
 * stream still taking writes can shift.
 */
export class EventPaginator extends OffsetPaginator<Event> {
  protected what = "events";
  readonly readId: ReadId;

  constructor(
    private readonly query: (params: QueryEventsParams) => Promise<QueryEventsResponse>,
    private readonly params: QueryEventsParams
  ) {
    super(params.limit, params.offset);
    this.readId = params.read_id ?? ReadId.create();
  }

  protected async fetchPage(limit: number, offset: number) {
    const res = await this.query({ ...this.params, limit, offset, read_id: this.readId });
    return { items: res.events, hasMore: res.has_more };
  }

  protected idOf(event: Event): string {
    return event.id;
  }
}

/** Offset walk over `listEntities`. */
export class EntityPaginator extends OffsetPaginator<EntitySummary> {
  protected what = "entities";

  constructor(
    private readonly list: (params: ListEntitiesParams) => Promise<ListEntitiesResponse>,
    private readonly params: ListEntitiesParams
  ) {
    super(params.limit, params.offset);
  }

  protected async fetchPage(limit: number, offset: number) {
    const res = await this.list({ ...this.params, limit, offset });
    return { items: res.entities, hasMore: res.has_more };
  }

  protected idOf(entity: EntitySummary): string {
    return entity.entity_id;
  }
}
