/**
 * Rotation and self-revocation proofs (ADR-022 section 2) match the shared
 * fixture the Rust, Python and Go suites and the gateway's interop test read.
 */

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  AllSourceClient,
  AllSourceError,
  CredentialError,
  Es256AssertionProvider,
  KEY_PROOF_HEADER,
  SuccessorKey,
} from "../src";

const FIXTURE_DIR = join(import.meta.dir, "..", "..", "rust", "tests", "fixtures");
const fixture = JSON.parse(readFileSync(join(FIXTURE_DIR, "client_key_proofs.json"), "utf8"));
const parentPem = readFileSync(join(FIXTURE_DIR, fixture.parent.key), "utf8");
const successorPem = readFileSync(join(FIXTURE_DIR, fixture.successor.key), "utf8");

const subtle = globalThis.crypto.subtle;
const encoder = new TextEncoder();

function fromBase64url(text: string): Uint8Array {
  const standard = text.replace(/-/g, "+").replace(/_/g, "/");
  const binary = atob(standard.padEnd(Math.ceil(standard.length / 4) * 4, "="));
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function segment(token: string, index: number): Record<string, unknown> {
  const part = token.split(".")[index];
  if (part === undefined) throw new Error("token has fewer than three segments");
  return JSON.parse(new TextDecoder().decode(fromBase64url(part)));
}

async function verifies(token: string, jwk: Record<string, string>): Promise<boolean> {
  const verifier = await subtle.importKey(
    "jwk",
    { kty: "EC", crv: "P-256", x: jwk.x, y: jwk.y },
    { name: "ECDSA", namedCurve: "P-256" },
    false,
    ["verify"]
  );
  const [header, claims, signature] = token.split(".");
  if (header === undefined || claims === undefined || signature === undefined) return false;
  return subtle.verify(
    { name: "ECDSA", hash: "SHA-256" },
    verifier,
    fromBase64url(signature),
    encoder.encode(`${header}.${claims}`)
  );
}

function parent(): Promise<Es256AssertionProvider> {
  return Es256AssertionProvider.fromPkcs8Pem(parentPem, {
    clientId: fixture.client_id,
    tenant: fixture.tenant,
    kid: fixture.parent.kid,
    audience: fixture.audience,
  });
}

describe("client key proof fixture", () => {
  test("the committed proofs verify with the named public keys", async () => {
    const { rotation, revoke } = fixture;
    const body = rotation.request.body;
    expect(await verifies(body.parent_proof, fixture.parent.jwk)).toBe(true);
    expect(await verifies(body.successor_proof, fixture.successor.jwk)).toBe(true);
    expect(segment(body.parent_proof, 1)).toEqual(rotation.claims);
    expect(segment(body.successor_proof, 1)).toEqual(rotation.claims);
    const proof = revoke.request.headers[KEY_PROOF_HEADER];
    expect(await verifies(proof, fixture.parent.jwk)).toBe(true);
    expect(segment(proof, 1)).toEqual(revoke.claims);
  });

  test("the SDK derives both kids and the successor JWK from the PEMs", async () => {
    const successor = await SuccessorKey.fromPkcs8Pem(successorPem);
    expect(successor.kid).toBe(fixture.successor.kid);
    expect(successor.publicJwk()).toEqual(fixture.successor.jwk);
    expect((await SuccessorKey.fromPkcs8Pem(parentPem)).kid).toBe(fixture.parent.kid);
  });

  test("the SDK mints the committed headers and claims at the pinned jti and iat", async () => {
    const { rotation, revoke } = fixture;
    const provider = await parent();
    const successor = await SuccessorKey.fromPkcs8Pem(successorPem);

    const body = await provider.rotationBodyAt(
      successor,
      rotation.scopes,
      rotation.revoke_self,
      rotation.jti,
      fixture.iat
    );
    expect(body.jwk).toEqual(rotation.request.body.jwk);
    expect(segment(body.parent_proof, 0)).toEqual(rotation.header_parent);
    expect(segment(body.successor_proof, 0)).toEqual(rotation.header_successor);
    expect(segment(body.parent_proof, 1)).toEqual(rotation.claims);
    expect(segment(body.successor_proof, 1)).toEqual(rotation.claims);
    expect(await verifies(body.successor_proof, fixture.successor.jwk)).toBe(true);

    const proof = await provider.revokeProofAt(revoke.jti, fixture.iat);
    expect(segment(proof, 0)).toEqual(revoke.header);
    expect(segment(proof, 1)).toEqual(revoke.claims);
  });

  test("a rotation needs a scope", async () => {
    const successor = await SuccessorKey.fromPkcs8Pem(successorPem);
    await expect((await parent()).rotationBody(successor, [], false)).rejects.toBeInstanceOf(
      CredentialError
    );
  });
});

interface Seen {
  method: string;
  url: string;
  headers: Record<string, string>;
  body: unknown;
}

function recordingFetch(answers: Array<{ status: number; body: unknown }>) {
  const seen: Seen[] = [];
  const fetchImpl = (async (url: string, init: RequestInit) => {
    seen.push({
      method: String(init.method),
      url,
      headers: init.headers as Record<string, string>,
      body: init.body ? JSON.parse(String(init.body)) : undefined,
    });
    const answer = answers[Math.min(seen.length - 1, answers.length - 1)];
    return new Response(JSON.stringify(answer?.body), { status: answer?.status ?? 500 });
  }) as unknown as typeof fetch;
  return { seen, fetchImpl };
}

function bearerKid(headers: Record<string, string>): unknown {
  const token = headers.Authorization?.replace(/^Bearer /, "") ?? "";
  return segment(token, 0).kid;
}

describe("rotateClientKey and revokeOwnClientKey", () => {
  test("rotation sends the fixture's request shape and mints new proofs per attempt", async () => {
    const successor = await SuccessorKey.fromPkcs8Pem(successorPem);
    const { seen, fetchImpl } = recordingFetch([
      { status: 503, body: { error: "authority_unavailable", message: "retry" } },
      {
        status: 201,
        body: {
          kid: successor.kid,
          tenant_id: fixture.tenant,
          client_id: fixture.client_id,
          source: "key",
          revoked_kid: fixture.parent.kid,
        },
      },
    ]);
    const client = new AllSourceClient({
      baseUrl: "http://gateway.test",
      apiKey: "static-key-not-used",
      fetch: fetchImpl,
      retry: { maxRetries: 2, baseDelay: 1, maxDelay: 1 },
    });

    const rotated = await client.rotateClientKey(
      await parent(),
      successor,
      fixture.rotation.scopes,
      true
    );
    expect(rotated.kid).toBe(successor.kid);
    expect(rotated.revoked_kid).toBe(fixture.parent.kid);

    expect(seen).toHaveLength(2);
    const jtis = new Set<unknown>();
    for (const request of seen) {
      expect(request.method).toBe(fixture.rotation.request.method);
      expect(new URL(request.url).pathname).toBe(fixture.rotation.request.path);
      expect(bearerKid(request.headers)).toBe(fixture.parent.kid);
      expect(request.headers["X-API-Key"]).toBeUndefined();
      const body = request.body as Record<string, string>;
      expect(Object.keys(body).sort()).toEqual(["jwk", "parent_proof", "successor_proof"]);
      expect(body.jwk).toEqual(fixture.rotation.request.body.jwk);
      const claims = segment(body.parent_proof ?? "", 1);
      expect(claims.revoke_self).toBe(true);
      expect(claims.scopes).toEqual(fixture.rotation.scopes);
      jtis.add(claims.jti);
    }
    expect(jtis.size).toBe(2);
  });

  test("self-revocation sends the key proof header under the key's own bearer", async () => {
    const { seen, fetchImpl } = recordingFetch([
      { status: 200, body: { kid: fixture.parent.kid, cascaded: [] } },
    ]);
    const client = new AllSourceClient({
      baseUrl: "http://gateway.test",
      apiKey: "static-key-not-used",
      fetch: fetchImpl,
    });

    const revoked = await client.revokeOwnClientKey(await parent());
    expect(revoked.kid).toBe(fixture.parent.kid);

    const [request] = seen;
    expect(request?.method).toBe("DELETE");
    expect(new URL(request?.url ?? "").pathname).toBe(fixture.revoke.request.path);
    expect(bearerKid(request?.headers ?? {})).toBe(fixture.parent.kid);
    const proof = request?.headers[KEY_PROOF_HEADER] ?? "";
    const claims = segment(proof, 1);
    const { jti: _a, iat: _b, exp: _c, ...stable } = claims;
    const { jti: _d, iat: _e, exp: _f, ...expected } = fixture.revoke.claims;
    expect(stable).toEqual(expected);
  });

  test("a refusal surfaces the gateway's code", async () => {
    const { fetchImpl } = recordingFetch([
      { status: 409, body: { error: "successor_exists", message: "already has a successor" } },
    ]);
    const client = new AllSourceClient({
      baseUrl: "http://gateway.test",
      apiKey: "k",
      fetch: fetchImpl,
    });
    const successor = await SuccessorKey.fromPkcs8Pem(successorPem);
    const error = await client
      .rotateClientKey(await parent(), successor, ["events:read"])
      .catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AllSourceError);
    expect((error as AllSourceError).status).toBe(409);
    expect((error as AllSourceError).body).toMatchObject({ error: "successor_exists" });
  });
});
