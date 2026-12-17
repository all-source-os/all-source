/**
 * Core spends a client assertion on its first signing write (ADR-026
 * invariant 7), so two signing writes inside the assertion cache window must
 * carry two different assertions, while reads keep the cached one.
 */

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { AllSourceClient, Es256AssertionProvider } from "../src";

const KEY = readFileSync(
  join(import.meta.dir, "..", "..", "rust", "tests", "fixtures", "es256_interop_test_key.pem"),
  "utf8"
);

const REQUEST = {
  request_id: "r1",
  state: "pending",
  key_alias: "k",
  key_id: "id",
  purpose: "p",
  subject: "s",
  payload_digest: "d",
  payload_size: 1,
  client_request_id: null,
  requester: { client_id: "c", thumbprint: "t" },
  on_behalf_of: { subject: "u", kind: "agent" },
  expires_at: "2026-12-19T12:00:00Z",
  requested_at: "2026-12-16T12:00:00Z",
  history: [],
};

function jti(authorization: string): string {
  const payload = authorization.replace("Bearer ", "").split(".")[1]!;
  return JSON.parse(Buffer.from(payload, "base64url").toString()).jti;
}

test("every signing write carries a fresh assertion and reads reuse one", async () => {
  const seen: string[] = [];
  const fetch = ((_input: string | URL | Request, init?: RequestInit) => {
    seen.push((init?.headers as Record<string, string>).Authorization!);
    return Promise.resolve(new Response(JSON.stringify(REQUEST), { status: 201 }));
  }) as typeof globalThis.fetch;
  const credentials = await Es256AssertionProvider.fromPkcs8Pem(KEY, {
    clientId: "longhand-control-plane",
    tenant: "asserted-tenant",
    kid: "kid-1",
    audience: "https://api.all-source.xyz",
  });
  const client = new AllSourceClient({ baseUrl: "https://api.example.com", credentials, fetch });

  const params = {
    keyAlias: "k",
    payloadDigest: "d",
    payloadSize: 1,
    purpose: "p",
    subject: "s",
    onBehalfOf: { subject: "u", kind: "agent" as const },
  };
  await client.fileSignatureRequest(params);
  await client.fileSignatureRequest(params);
  await client.cancelSignatureRequest("r1");
  await client.approveSignatureRequest("r1", {
    payloadDigest: "d",
    payload: new Uint8Array([120]),
    approver: { subject: "a", display: "a", sessionKind: "human" },
  });
  await client.getSignatureRequest("r1");
  await client.getSignatureRequest("r1");

  const jtis = seen.map(jti);
  expect(jtis).toHaveLength(6);
  expect(new Set(jtis.slice(0, 4)).size).toBe(4);
  expect(jtis[4]).toBe(jtis[5]!);
  expect(jtis.slice(0, 4)).not.toContain(jtis[4]);
});
