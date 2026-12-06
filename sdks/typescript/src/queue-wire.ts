import type { ViewDefinition } from "./types";

export const QUEUE_NAME = /^[a-z][a-z0-9_]{0,41}$/;
export const LANE = /^[a-z0-9_]{1,32}$/;
export const WORKER = /^[A-Za-z0-9_.-]{1,64}$/;
export const ULID = /^[0-9A-HJKMNP-TV-Z]{26}$/;
export const RANK_MAX = 999_999_999;
export const DEFAULT_RANK = 500_000_000;
export const PAYLOAD_LIMIT = 4096;
export const REF_LIMIT = 256;
export const REASON_LIMIT = 1024;

export const OPEN_STATES = ["enqueued", "claimed", "released", "retry_scheduled"] as const;
export const TERMINAL_STATES = ["completed", "dead_lettered", "expired", "dismissed"] as const;

const encoder = new TextEncoder();

export function utf8Length(text: string): number {
  return encoder.encode(text).length;
}

/** The longest prefix of whole characters that is at most `limit` UTF-8 bytes. */
export function truncateUtf8(text: string, limit: number): string {
  if (utf8Length(text) <= limit) return text;
  let bytes = 0;
  let end = 0;
  for (const char of text) {
    const size = utf8Length(char);
    if (bytes + size > limit) break;
    bytes += size;
    end += char.length;
  }
  return text.slice(0, end);
}

/**
 * Compact JSON, no HTML or `\u` escaping of non-ASCII: `JSON.stringify` without
 * an indent already writes exactly the queue's defined measure.
 */
export function serialize(value: unknown): string {
  return JSON.stringify(value);
}

export function formatRank(rank: number): string {
  return String(rank).padStart(9, "0");
}

export function iso(ms: number): string {
  return new Date(ms).toISOString();
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** JSON structural equality: object keys in any order, arrays in order. */
export function structurallyEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    return a.every((item, i) => structurallyEqual(item, b[i]));
  }
  if (isPlainObject(a) && isPlainObject(b)) {
    const keys = Object.keys(a);
    if (keys.length !== Object.keys(b).length) return false;
    return keys.every((key) => key in b && structurallyEqual(a[key], b[key]));
  }
  return false;
}

/** The queue's view, `queue_<name>`; the design's "The view definition". */
export function queueViewDefinition(name: string): ViewDefinition {
  const item = `queue.${name}.item.`;
  return {
    source: { prefixes: [item] },
    key: "{payload.lane}:{payload.rank}:{entity_id}",
    ops: [
      {
        on: item,
        status: {
          field: "status",
          from: "suffix",
          initial: ["enqueued"],
          on_reject: "skip_event",
          transitions: {
            enqueued: ["claimed", "expired", "dismissed"],
            claimed: [
              "released",
              "completed",
              "retry_scheduled",
              "dead_lettered",
              "expired",
              "dismissed",
            ],
            released: ["claimed", "expired", "dismissed"],
            retry_scheduled: ["claimed", "expired", "dismissed"],
          },
        },
      },
      { on: item, set: { seq: "payload.seq", updated_at: "timestamp" } },
      {
        on: `${item}enqueued`,
        set: {
          lane: "payload.lane",
          rank: "payload.rank",
          ref: "payload.ref",
          enqueued_at: "timestamp",
          expires_at: "payload.expires_at",
          attempts: { literal: 0 },
        },
      },
      {
        on: `${item}claimed`,
        set: {
          worker: "payload.worker",
          lease_until: "payload.lease_until",
          attempts: "payload.attempt",
        },
      },
      { on: `${item}released`, unset: ["worker", "lease_until"] },
      {
        on: `${item}retry_scheduled`,
        set: { not_before: "payload.not_before", last_error: "payload.reason" },
      },
      { on: `${item}retry_scheduled`, unset: ["worker", "lease_until"] },
      { on: `${item}completed`, delete: true },
      { on: `${item}dead_lettered`, delete: true },
      { on: `${item}expired`, delete: true },
      { on: `${item}dismissed`, delete: true },
    ],
  };
}

/**
 * `Retry-After` for queue use: integer seconds, or an HTTP date taken relative
 * to the clock seam; capped at 60 s; anything else is ignored.
 */
export function queueRetryAfter(value: string | null, nowMs: number): number | undefined {
  if (value === null) return undefined;
  const text = value.trim();
  if (/^\d+$/.test(text)) return Math.min(Number(text) * 1000, 60_000);
  if (!/[a-z]/i.test(text)) return undefined;
  const date = Date.parse(text);
  if (Number.isNaN(date)) return undefined;
  return Math.min(Math.max(0, date - nowMs), 60_000);
}

/** Full-jitter backoff for the n-th consecutive failure, n from 0. */
export function backoffMs(n: number, random: () => number): number {
  return Math.floor(random() * Math.min(20_000, 250 * 2 ** n));
}

function randomBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  globalThis.crypto.getRandomValues(bytes);
  return bytes;
}

/** A float in `[0, 1)` with 53 random bits. */
export function secureRandom(): number {
  const words = new Uint32Array(2);
  globalThis.crypto.getRandomValues(words);
  return ((words[0] ?? 0) * 2 ** 21 + ((words[1] ?? 0) >>> 11)) / 2 ** 53;
}

const CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const RANDOM_MAX = (1n << 80n) - 1n;

/**
 * Monotonic ULIDs: within one millisecond (or when the clock steps back) the
 * random part is the previous one plus one, so ids from one process sort in
 * creation order.
 */
export function monotonicUlid(clock: () => Date): () => string {
  let lastMs = -1;
  let lastRandom = 0n;
  return () => {
    let ms = clock().getTime();
    if (ms <= lastMs) {
      if (lastRandom === RANDOM_MAX) throw new Error("ULID random part overflowed");
      ms = lastMs;
      lastRandom += 1n;
    } else {
      lastRandom = randomBytes(10).reduce((acc, byte) => (acc << 8n) | BigInt(byte), 0n);
      lastMs = ms;
    }
    let value = (BigInt(ms) << 80n) | lastRandom;
    let out = "";
    for (let i = 0; i < 26; i++) {
      out = CROCKFORD[Number(value & 31n)] + out;
      value >>= 5n;
    }
    return out;
  };
}
