import { CredentialError } from "./credentials";

/** Lifetime of each assertion. The gateway refuses anything longer than 60s. */
export const ASSERTION_LIFETIME_SECS = 60;
/** A cached assertion is replaced this long before it expires. */
export const ASSERTION_REFRESH_SECS = 15;

/** Identity a registered client key asserts. */
export interface Es256AssertionOptions {
  /** The registration's `client_id`; becomes `iss`. */
  clientId: string;
  /** The tenant the key is registered on; becomes `sub`. */
  tenant: string;
  /** The registered key's RFC 7638 thumbprint, as returned on registration. */
  kid: string;
  /** Must equal the gateway's `ALLSOURCE_ASSERTION_AUDIENCE` (default `https://api.all-source.xyz`). */
  audience: string;
  /**
   * WebCrypto implementation. Defaults to `globalThis.crypto` (Node 19+, Bun,
   * browsers). On Node 18 pass `require("node:crypto").webcrypto`.
   */
  crypto?: Crypto;
}

interface Minted {
  token: string;
  exp: number;
}

const encoder = new TextEncoder();

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(copy).set(bytes);
  return copy;
}

function base64url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function base64urlJson(value: unknown): string {
  return base64url(encoder.encode(JSON.stringify(value)));
}

function pkcs8Der(pem: string): ArrayBuffer {
  const lines = pem.trim().split(/\r?\n/);
  const begin = lines[0]?.trim();
  const end = lines[lines.length - 1]?.trim();
  if (begin === "-----BEGIN EC PRIVATE KEY-----") {
    throw new CredentialError(
      "client signing key is a SEC1 EC key; convert it with `openssl pkcs8 -topk8 -nocrypt`"
    );
  }
  if (begin !== "-----BEGIN PRIVATE KEY-----" || end !== "-----END PRIVATE KEY-----") {
    throw new CredentialError("client signing key is not a P-256 PKCS#8 PEM");
  }
  const body = lines.slice(1, -1).join("").replace(/\s+/g, "");
  let binary: string;
  try {
    binary = atob(body);
  } catch (error) {
    throw new CredentialError("client signing key is not a P-256 PKCS#8 PEM", error);
  }
  const der = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) der[i] = binary.charCodeAt(i);
  return toArrayBuffer(der);
}

function nowSecs(): number {
  return Math.floor(Date.now() / 1000);
}

/**
 * Mints a 60-second ES256 assertion signed with a P-256 private key and
 * reuses it until 15 seconds before it expires. Concurrent callers share one
 * mint. Pass it as the client's `credentials`.
 *
 * Uses WebCrypto only. Build it with `fromPkcs8Pem`, which refuses an unusable
 * key or an empty field up front rather than on the first request.
 */
export class Es256AssertionProvider {
  private cached: Minted | undefined;
  private inflight: Promise<Minted> | undefined;

  private constructor(
    private readonly key: CryptoKey,
    private readonly subtle: SubtleCrypto,
    private readonly randomUUID: () => string,
    private readonly clientId: string,
    readonly tenant: string,
    /** The registered key's kid. */
    readonly kid: string,
    private readonly audience: string
  ) {}

  static async fromPkcs8Pem(
    pem: string,
    options: Es256AssertionOptions
  ): Promise<Es256AssertionProvider> {
    const { clientId, tenant, kid, audience } = options;
    if (!clientId || !tenant || !kid || !audience) {
      throw new CredentialError("clientId, tenant, kid and audience are all required");
    }
    const crypto = options.crypto ?? globalThis.crypto;
    if (!crypto?.subtle || typeof crypto.randomUUID !== "function") {
      throw new CredentialError(
        "WebCrypto is unavailable; pass `crypto` (Node 18: require('node:crypto').webcrypto)"
      );
    }
    let key: CryptoKey;
    try {
      key = await crypto.subtle.importKey(
        "pkcs8",
        pkcs8Der(pem),
        { name: "ECDSA", namedCurve: "P-256" },
        false,
        ["sign"]
      );
    } catch (error) {
      if (error instanceof CredentialError) throw error;
      const detail = error instanceof Error ? error.message : String(error);
      throw new CredentialError(`client signing key is not a P-256 PKCS#8 PEM: ${detail}`, error);
    }
    const provider = new Es256AssertionProvider(
      key,
      crypto.subtle,
      () => crypto.randomUUID(),
      clientId,
      tenant,
      kid,
      audience
    );
    provider.cached = await provider.mint(nowSecs());
    return provider;
  }

  /** The current assertion, minting a new one when the cached one is within 15s of `exp`. */
  async bearer(): Promise<string> {
    const now = nowSecs();
    if (this.cached && now + ASSERTION_REFRESH_SECS < this.cached.exp) {
      return this.cached.token;
    }
    if (!this.inflight) {
      this.inflight = this.mint(now)
        .then((minted) => {
          this.cached = minted;
          return minted;
        })
        .finally(() => {
          this.inflight = undefined;
        });
    }
    return (await this.inflight).token;
  }

  /** A fresh assertion that is never cached, so no later call reuses its `jti`. */
  async singleUseBearer(): Promise<string> {
    return (await this.mint(nowSecs())).token;
  }

  /** Mints an uncached assertion issued at `iat` (Unix seconds), for fixtures that pin the clock. */
  async mintAt(iat: number): Promise<string> {
    return (await this.mint(iat)).token;
  }

  /**
   * The body of a key-authenticated rotation, `{jwk, parent_proof,
   * successor_proof}`: one claim set signed once by this key and once by
   * `successor`. `scopes` must be a non-empty subset of this key's; with
   * `revokeSelf` the gateway revokes this key in the same write. Each call
   * mints a new `jti`, so mint a fresh body for every attempt.
   */
  async rotationBody(
    successor: SuccessorKey,
    scopes: readonly string[],
    revokeSelf: boolean
  ): Promise<RotationBody> {
    return this.rotationBodyAt(successor, scopes, revokeSelf, this.randomUUID(), nowSecs());
  }

  /** `rotationBody` with a pinned `jti` and issue time, for fixtures. */
  async rotationBodyAt(
    successor: SuccessorKey,
    scopes: readonly string[],
    revokeSelf: boolean,
    jti: string,
    iat: number
  ): Promise<RotationBody> {
    if (scopes.length === 0) {
      throw new CredentialError("a successor needs at least one scope");
    }
    const claims = {
      iss: this.clientId,
      sub: this.tenant,
      aud: `${this.audience}/client-keys/rotate`,
      parent_kid: this.kid,
      successor_kid: successor.kid,
      scopes: [...scopes],
      revoke_self: revokeSelf,
      jti,
      iat,
      exp: iat + ASSERTION_LIFETIME_SECS,
    };
    return {
      jwk: successor.publicJwk(),
      parent_proof: await sign(this.subtle, this.key, this.kid, claims),
      successor_proof: await successor.sign(claims),
    };
  }

  /** The `AllSource-Key-Proof` value for revoking this key with its own credential. */
  async revokeProof(): Promise<string> {
    return this.revokeProofAt(this.randomUUID(), nowSecs());
  }

  /** `revokeProof` with a pinned `jti` and issue time, for fixtures. */
  async revokeProofAt(jti: string, iat: number): Promise<string> {
    return sign(this.subtle, this.key, this.kid, {
      iss: this.clientId,
      sub: this.tenant,
      aud: `${this.audience}/client-keys/revoke`,
      kid: this.kid,
      jti,
      iat,
      exp: iat + ASSERTION_LIFETIME_SECS,
    });
  }

  private async mint(iat: number): Promise<Minted> {
    const exp = iat + ASSERTION_LIFETIME_SECS;
    const claims = {
      iss: this.clientId,
      sub: this.tenant,
      aud: this.audience,
      iat,
      exp,
      jti: this.randomUUID(),
    };
    return { token: await sign(this.subtle, this.key, this.kid, claims), exp };
  }
}

/** The header that carries a self-revocation proof. */
export const KEY_PROOF_HEADER = "AllSource-Key-Proof";

/** A P-256 public key as the gateway registers it. */
export interface PublicJwk {
  kty: "EC";
  crv: "P-256";
  x: string;
  y: string;
}

/** The body `rotateClientKey` sends. */
export interface RotationBody {
  jwk: PublicJwk;
  parent_proof: string;
  successor_proof: string;
}

/** The gateway's answer to a key-authenticated rotation. */
export interface RotatedClientKey {
  /** The successor's kid. */
  kid: string;
  tenant_id: string;
  /** Inherited from the parent. */
  client_id: string;
  alg?: string;
  role?: string;
  scopes?: string[];
  /** `key` for a rotation. */
  source?: string;
  /** The parent's kid when the request asked for `revoke_self`. */
  revoked_kid?: string;
}

/** The gateway's answer to a self-revocation. */
export interface RevokedClientKey {
  kid: string;
  revoked_at?: string;
  already_revoked?: boolean;
  /** Always empty for a self-revocation, which never cascades. */
  cascaded?: string[];
}

async function sign(
  subtle: SubtleCrypto,
  key: CryptoKey,
  kid: string,
  claims: Record<string, unknown>
): Promise<string> {
  const header = { typ: "JWT", alg: "ES256", kid };
  const signingInput = `${base64urlJson(header)}.${base64urlJson(claims)}`;
  let signature: ArrayBuffer;
  try {
    // WebCrypto's ECDSA output is raw r||s (IEEE P1363), which is the JWS ES256 encoding.
    signature = await subtle.sign(
      { name: "ECDSA", hash: "SHA-256" },
      key,
      toArrayBuffer(encoder.encode(signingInput))
    );
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new CredentialError(`client assertion signing failed: ${detail}`, error);
  }
  return `${signingInput}.${base64url(new Uint8Array(signature))}`;
}

/**
 * The key a client rotates to: a P-256 private key whose public half the
 * rotation registers. Its kid is the RFC 7638 thumbprint, computed here,
 * because the gateway refuses any other.
 */
export class SuccessorKey {
  private constructor(
    private readonly key: CryptoKey,
    private readonly subtle: SubtleCrypto,
    /** The RFC 7638 thumbprint the successor's assertions must carry as `kid`. */
    readonly kid: string,
    private readonly x: string,
    private readonly y: string
  ) {}

  static async fromPkcs8Pem(pem: string, options: { crypto?: Crypto } = {}): Promise<SuccessorKey> {
    const crypto = options.crypto ?? globalThis.crypto;
    if (!crypto?.subtle) {
      throw new CredentialError(
        "WebCrypto is unavailable; pass `crypto` (Node 18: require('node:crypto').webcrypto)"
      );
    }
    const der = pkcs8Der(pem);
    let key: CryptoKey;
    let jwk: JsonWebKey;
    try {
      const exportable = await crypto.subtle.importKey(
        "pkcs8",
        der,
        { name: "ECDSA", namedCurve: "P-256" },
        true,
        ["sign"]
      );
      jwk = await crypto.subtle.exportKey("jwk", exportable);
      key = await crypto.subtle.importKey(
        "pkcs8",
        der,
        { name: "ECDSA", namedCurve: "P-256" },
        false,
        ["sign"]
      );
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      throw new CredentialError(`successor key is not a P-256 PKCS#8 PEM: ${detail}`, error);
    }
    if (!jwk.x || !jwk.y) throw new CredentialError("successor key has no P-256 public half");
    const canonical = `{"crv":"P-256","kty":"EC","x":"${jwk.x}","y":"${jwk.y}"}`;
    const digest = await crypto.subtle.digest("SHA-256", toArrayBuffer(encoder.encode(canonical)));
    return new SuccessorKey(key, crypto.subtle, base64url(new Uint8Array(digest)), jwk.x, jwk.y);
  }

  /** The public JWK the rotation registers: `kty`, `crv`, `x`, `y` only. */
  publicJwk(): PublicJwk {
    return { kty: "EC", crv: "P-256", x: this.x, y: this.y };
  }

  /** @internal */
  sign(claims: Record<string, unknown>): Promise<string> {
    return sign(this.subtle, this.key, this.kid, claims);
  }
}
