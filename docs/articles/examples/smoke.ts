// End-to-end check for either notes MVP. Both expose the same HTTP API, so
// one script proves both:
//
//   bun docs/articles/examples/smoke.ts http://localhost:8787
//
// Exits non-zero on the first failed expectation.

const base = (process.argv[2] ?? "http://localhost:8787").replace(/\/+$/, "");
const user = `smoke-${Date.now()}`;

async function call(method: string, path: string, body?: unknown) {
  const res = await fetch(`${base}${path}`, {
    method,
    headers: body ? { "content-type": "application/json" } : undefined,
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`${method} ${path} -> ${res.status}: ${text}`);
  return JSON.parse(text);
}

function expect(cond: unknown, msg: string) {
  if (!cond) {
    console.error(`FAIL: ${msg}`);
    process.exit(1);
  }
  console.log(`ok   ${msg}`);
}

const notes = [
  "Customer Acme wants invoices sent on the first business day of the month",
  "Deploy freeze starts December 20 and lasts until January 3",
  "Maria prefers async updates in Slack over meetings",
];

const first = await call("POST", `/users/${user}/notes`, { text: notes[0], tags: ["billing"] });
expect(first.id, "first note stored");
const cutoff = new Date().toISOString();
await new Promise((r) => setTimeout(r, 50));
for (const text of notes.slice(1)) await call("POST", `/users/${user}/notes`, { text });

const listed = await call("GET", `/users/${user}/notes`);
expect(listed.length === 3, `list returns 3 notes (got ${listed.length})`);

const stats = await call("GET", `/users/${user}`);
expect(stats.notes === 3, `stats count 3 notes (got ${stats.notes})`);

const past = await call("GET", `/users/${user}/notes?as_of=${encodeURIComponent(cutoff)}`);
expect(past.length === 1, `as_of before notes 2-3 returns 1 note (got ${past.length})`);

// Both engines index asynchronously: Vectorize applies mutations in batches,
// Core's search index catches up on a 2 s loop. Poll until all three notes
// are searchable, for SMOKE_SEARCH_WAIT_S seconds (a fresh Vectorize index
// took minutes, not seconds).
const searchStart = Date.now();
const deadline = searchStart + Number(process.env.SMOKE_SEARCH_WAIT_S ?? 60) * 1000;
let top: { text: string } | undefined;
while (Date.now() < deadline) {
  try {
    const hits = await call("GET", `/users/${user}/search?q=${encodeURIComponent("when is the code freeze")}`);
    top = hits[0];
    if (hits.length >= 3) break;
  } catch (e) {
    console.log(`..   search not ready: ${(e as Error).message}`);
  }
  await new Promise((r) => setTimeout(r, 2000));
}
console.log(`..   all notes searchable after ${((Date.now() - searchStart) / 1000).toFixed(1)} s`);
expect(top?.text === notes[1], `search ranks the deploy-freeze note first (got ${JSON.stringify(top?.text)})`);

const other = await call("GET", `/users/someone-else-${Date.now()}/search?q=freeze`);
expect(other.length === 0, "another user's search sees none of these notes");

console.log("PASS");
