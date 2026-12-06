/** Base class of every error a work queue raises on its own account. */
export class QueueError extends Error {
  constructor(message: string) {
    super(message);
    this.name = new.target.name;
  }
}

/** An input broke a queue rule; nothing was sent. */
export class InvalidQueueInput extends QueueError {
  constructor(
    public readonly field: string,
    detail = "invalid value"
  ) {
    super(`invalid queue input: ${field}: ${detail}`);
  }
}

/** A payload measured over the 4,096-byte cap; nothing was sent. */
export class PayloadTooLarge extends QueueError {
  constructor(
    public readonly bytes: number,
    public readonly limit: number
  ) {
    super(
      `queue payload is ${bytes} bytes, over the ${limit}-byte limit; store the document elsewhere and pass its id as ref`
    );
  }
}

/** `enqueue` answered `409`: the item's entity already has events. */
export class AlreadyEnqueued extends QueueError {
  constructor(public readonly id: string) {
    super(`queue item ${id} already exists`);
  }
}

/**
 * The stored view differs from this SDK's definition, or its generation moved
 * under `migrateView`. Nothing was written; `migrateView` is the deliberate fix.
 */
export class QueueDefinitionMismatch extends QueueError {
  constructor(
    public readonly view: string,
    public readonly storedGeneration: number
  ) {
    super(`view ${view} at generation ${storedGeneration} is not this queue's definition`);
  }
}

/** Core answered `404 views_disabled`: `ALLSOURCE_VIEWS` is off. */
export class ViewsDisabled extends QueueError {
  constructor(public readonly view: string) {
    super(`views are disabled on this Core; ${view} cannot be read or defined`);
  }
}

/** The queue view does not exist and `defineView` is `false`. */
export class ViewNotDefined extends QueueError {
  constructor(public readonly view: string) {
    super(`view ${view} is not defined and defineView is false`);
  }
}

/** A job write found the item moved on: the lease lapsed and someone else wrote it. */
export class LeaseLost extends QueueError {
  constructor(public readonly id: string) {
    super(`lease on queue item ${id} was lost`);
  }
}

/** `dismiss` found the item closed, or still conflicting after its one recovery retry. */
export class ItemNotOpen extends QueueError {
  constructor(public readonly id: string) {
    super(`queue item ${id} is not open`);
  }
}

/** An append's outcome could not be established; the item may or may not have changed. */
export class OutcomeUnknown extends QueueError {
  constructor(public readonly id: string) {
    super(`outcome of the write to queue item ${id} is unknown`);
  }
}

/** The tenant's quota is spent (`402`, or `429 quota_exceeded`). Never resent. */
export class QuotaExceeded extends QueueError {
  constructor(public readonly status: number) {
    super(`tenant quota exceeded (${status})`);
  }
}

/** Core refused the event under strict schema enforcement (`422 schema_violation`). */
export class EventRejected extends QueueError {
  constructor(public readonly detail: unknown) {
    super("event rejected by schema enforcement");
  }
}
