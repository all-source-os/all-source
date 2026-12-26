import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SWRConfig } from "swr";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ClientKeysManager } from "@/components/client-keys/client-keys-manager";
import { PRIVATE_JWK_MEMBERS, parseProposal, parsePublicJwk } from "@/lib/client-keys";

const fixtures = JSON.parse(
  readFileSync(
    resolve(__dirname, "../../../../docs/contracts/client-key-proposal/fixtures.json"),
    "utf8"
  )
) as { valid: { name: string; param: string; proposal: Record<string, unknown> }[] };

const X = "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU";
const Y = "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0";
const encode = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
const keyProposal = (extra: Record<string, unknown> = {}) => ({
  v: 1,
  kind: "client_key",
  client_id: "billing-worker",
  scopes: ["events:read"],
  jwk: { kty: "EC", crv: "P-256", x: X, y: Y },
  ...extra,
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("parsePublicJwk", () => {
  it.each(PRIVATE_JWK_MEMBERS)("refuses a JWK carrying %s", (member) => {
    const text = JSON.stringify({ kty: "EC", crv: "P-256", x: X, y: Y, [member]: "secret" });
    expect(() => parsePublicJwk(text)).toThrow(/private key material \(.*\)\. Nothing was sent/);
  });
});

describe("parseProposal", () => {
  it.each(fixtures.valid)("accepts the shared fixture: $name", ({ param, proposal }) => {
    const parsed = parseProposal(param);
    const { v: _v, ...fields } = proposal;
    expect(parsed).toEqual(fields);
  });

  it.each([
    ["not base64url", "not a link!"],
    ["not JSON", Buffer.from("hello").toString("base64url")],
    ["too long", "A".repeat(2049)],
    ["unknown version", encode(keyProposal({ v: 2 }))],
    ["unknown kind", encode(keyProposal({ kind: "api_key" }))],
    ["private d", encode(keyProposal({ jwk: { kty: "EC", crv: "P-256", x: X, y: Y, d: "s" } }))],
    ["wrong curve", encode(keyProposal({ jwk: { kty: "EC", crv: "P-384", x: X, y: Y } }))],
    ["bad scope", encode(keyProposal({ scopes: ["events:read", "admin"] }))],
    ["no scopes", encode(keyProposal({ scopes: [] }))],
    ["bad client id", encode(keyProposal({ client_id: "has space" }))],
    [
      "http jwks url",
      encode({
        v: 1,
        kind: "jwks_source",
        jwks_uri: "http://keys.example.com/jwks.json",
        client_id: "c",
        scopes: ["events:read"],
      }),
    ],
    [
      "jwks url with credentials",
      encode({
        v: 1,
        kind: "jwks_source",
        jwks_uri: "https://user:pw@keys.example.com/jwks.json",
        client_id: "c",
        scopes: ["events:read"],
      }),
    ],
  ])("refuses %s", (_name, param) => {
    expect(() => parseProposal(param)).toThrow();
  });
});

type Route = (url: string, init?: RequestInit) => Response | undefined;
function stub(route: Route) {
  const fetcher = vi.fn(async (url: string, init?: RequestInit) => {
    const answer = route(url, init);
    if (answer) return answer;
    if (url === "/api/client-keys") return Response.json({ event_count: 0, client_keys: [] });
    if (url === "/api/client-keys/source")
      return Response.json({ error: { code: "source_missing" } }, { status: 404 });
    throw new Error(`unexpected ${init?.method ?? "GET"} ${url}`);
  });
  vi.stubGlobal("fetch", fetcher);
  return fetcher;
}
function renderManager(proposal: string | null) {
  return render(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0 }}>
      <ClientKeysManager proposal={proposal} />
    </SWRConfig>
  );
}

describe("proposal on the page", () => {
  it("fills the register form, labels it as an agent's, and registers only on the owner's click", async () => {
    const fetcher = stub((url, init) =>
      url === "/api/client-keys" && init?.method === "POST"
        ? Response.json({ kid: "kid-1", client_id: "billing-worker" }, { status: 201 })
        : undefined
    );
    renderManager(fixtures.valid[0]?.param ?? "");
    const banner = await screen.findByTestId("agent-proposal");
    expect(banner).toHaveTextContent("Proposed by an agent");
    expect(screen.getByLabelText("Client id")).toHaveValue("billing-worker");
    expect(screen.getByLabelText("Public JWK (P-256)")).toHaveValue(
      JSON.stringify({ kty: "EC", crv: "P-256", x: X, y: Y })
    );
    expect(fetcher).not.toHaveBeenCalledWith(
      "/api/client-keys",
      expect.objectContaining({ method: "POST" })
    );

    fireEvent.click(screen.getByRole("button", { name: "Register key" }));
    await screen.findByTestId("registered-kid");
    const post = fetcher.mock.calls.find(([, init]) => init?.method === "POST");
    expect(JSON.parse(String(post?.[1]?.body))).toEqual({
      client_id: "billing-worker",
      jwk: { kty: "EC", crv: "P-256", x: X, y: Y },
      scopes: ["events:read", "events:write"],
    });
    expect(screen.queryByTestId("agent-proposal")).not.toBeInTheDocument();
  });

  it("discarding the proposal empties the form", async () => {
    stub(() => undefined);
    renderManager(fixtures.valid[0]?.param ?? "");
    const banner = await screen.findByTestId("agent-proposal");
    fireEvent.click(within(banner).getByRole("button", { name: "Discard" }));
    expect(screen.getByLabelText("Client id")).toHaveValue("");
    expect(screen.queryByTestId("agent-proposal")).not.toBeInTheDocument();
  });

  it("explains a refused link and fills nothing", async () => {
    stub(() => undefined);
    renderManager(encode(keyProposal({ jwk: { kty: "EC", crv: "P-256", x: X, y: Y, d: "s" } })));
    await screen.findByText("The link from your agent was not used");
    expect(screen.getByRole("alert")).toHaveTextContent(/private key material \(d\)/);
    expect(screen.queryByTestId("agent-proposal")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Client id")).toHaveValue("");
  });

  it("fills the JWKS source form and warns when it replaces a configured source", async () => {
    stub((url) =>
      url === "/api/client-keys/source"
        ? Response.json({
            source: {
              jwks_uri: "https://old.example.com/jwks.json",
              client_id: "old",
              scopes: ["events:read"],
              revoke_missing: false,
            },
            status: null,
          })
        : undefined
    );
    renderManager(fixtures.valid[1]?.param ?? "");
    await screen.findByTestId("proposal-replaces");
    await waitFor(() =>
      expect(screen.getByLabelText("JWKS URL")).toHaveValue(
        "https://keys.example.com/.well-known/jwks.json"
      )
    );
    expect(screen.getByTestId("proposal-replaces")).toHaveTextContent(
      "https://old.example.com/jwks.json"
    );
    expect(screen.getByRole("button", { name: "Save source" })).toBeEnabled();
  });

  it("shows the keypair guide with the public-only instruction", async () => {
    stub(() => undefined);
    renderManager(null);
    const guide = await screen.findByTestId("keypair-guide");
    expect(guide).toHaveTextContent("openssl ecparam -name prime256v1");
    expect(guide).toHaveTextContent("Paste only the public JWK");
  });
});
