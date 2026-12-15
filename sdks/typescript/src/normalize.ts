const isUpper = (c: string | undefined) => c !== undefined && c !== c.toLowerCase();
const isLower = (c: string | undefined) => c !== undefined && c !== c.toUpperCase();

/**
 * An event type in AllSource's `lowercase.dot.separated` form:
 * `VerificationCreated`, `verificationCreated`, `verification_created`,
 * `VERIFICATION_CREATED` and `verification-created` all become
 * `verification.created`; `APIKeyCreated` becomes `api.key.created`. A type
 * that already has a dot is only lowercased. `ingestEvent` and `ingestBatch`
 * apply it to every event.
 */
export function normalizeEventType(eventType: string): string {
  if (eventType.includes(".")) return eventType.toLowerCase();
  if (eventType.includes("_") || eventType.includes("-")) {
    return eventType.replace(/[-_]/g, ".").toLowerCase();
  }
  const chars = Array.from(eventType);
  let out = "";
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i] as string;
    if (i > 0 && isUpper(c)) {
      const prev = chars[i - 1];
      if (isLower(prev) || (isUpper(prev) && isLower(chars[i + 1]))) out += ".";
    }
    out += c.toLowerCase();
  }
  return out;
}
