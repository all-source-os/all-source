import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SWRConfig } from "swr";
import { afterEach, expect, it, vi } from "vitest";
import { ClientKeysManager } from "@/components/client-keys/client-keys-manager";
import { errorMessage, parsePublicJwk, parseSourceState, syncOutcomeText } from "@/lib/client-keys";

const A = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const B = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
const C = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
const X = "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU";
const Y = "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0";

const key = (kid: string, extra = {}) => ({
  kid,
  active: true,
  revoked: false,
  invalid: false,
  client_id: "billing-worker",
  scopes: ["events:read"],
  source: "owner",
  created_at: "2026-12-11T10:00:00Z",
  descendants: [],
  ...extra,
});

type Route = (url: string, init?: RequestInit) => Response | undefined;
function stub(route: Route) {
  const fetcher = vi.fn(async (url: string, init?: RequestInit) => {
    const answer = route(url, init);
    if (answer) return answer;
    if (url === "/api/client-keys/source")
      return Response.json({ error: { code: "source_missing" } }, { status: 404 });
    throw new Error(`unexpected ${init?.method ?? "GET"} ${url}`);
  });
  vi.stubGlobal("fetch", fetcher);
  return fetcher;
}
function renderManager() {
  return render(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0 }}>
      <ClientKeysManager />
    </SWRConfig>
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("shows the owner explanation without a retry for a non-owner session", async () => {
  stub((url) =>
    url === "/api/client-keys"
      ? Response.json({ error: { code: "owner_required", message: "x" } }, { status: 403 })
      : undefined
  );
  renderManager();
  await screen.findByText("Client keys are managed by the workspace owner");
  expect(
    screen.getByText(/platform operator can send you an owner invitation/)
  ).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Try again/ })).not.toBeInTheDocument();
});

it("offers a retry when the service is unreachable, and never shows upstream text", async () => {
  stub((url) =>
    url === "/api/client-keys"
      ? Response.json(
          { error: { code: "authority_unavailable", message: "core internals" } },
          { status: 503 }
        )
      : undefined
  );
  renderManager();
  await screen.findByText("Client keys could not be loaded");
  expect(screen.getByRole("button", { name: /Try again/ })).toBeInTheDocument();
  expect(screen.queryByText(/core internals/)).not.toBeInTheDocument();
});

it("shows the empty state and the history budget", async () => {
  stub((url) =>
    url === "/api/client-keys"
      ? Response.json({ tenant_id: "acme", event_count: 0, client_keys: [] })
      : undefined
  );
  renderManager();
  await screen.findByText("No client keys registered");
  expect(screen.getByTestId("client-key-budget")).toHaveTextContent("0 of 900 entries used");
});

it("previews descendants before revoking and sends cascade=true", async () => {
  const fetcher = stub((url, init) => {
    if (url === "/api/client-keys")
      return Response.json({
        event_count: 5,
        client_keys: [
          key(A, { descendants: [B] }),
          key(B, { source: "key", registered_by_kid: A, client_id: "billing-worker" }),
        ],
      });
    if (url === `/api/client-keys/${A}?cascade=true` && init?.method === "DELETE")
      return Response.json({ kid: A, revoked_at: "2026-12-11T11:00:00Z", cascaded: [B] });
    return undefined;
  });
  renderManager();
  await screen.findByTestId(`client-key-row-${A}`);
  expect(screen.getByTestId("client-key-budget")).toHaveTextContent("5 of 900 entries used");
  fireEvent.click(
    within(screen.getByTestId(`client-key-row-${A}`)).getByRole("button", { name: /Revoke/ })
  );
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByTestId("revoke-descendants")).toHaveTextContent(B);
  fireEvent.click(within(dialog).getByRole("button", { name: "Revoke key" }));
  await screen.findByText(/Also revoked 1 successor/);
  expect(fetcher).toHaveBeenCalledWith(
    `/api/client-keys/${A}?cascade=true`,
    expect.objectContaining({ method: "DELETE" })
  );
});

it("offers revoke-successors only on a revoked row with active descendants", async () => {
  stub((url) =>
    url === "/api/client-keys"
      ? Response.json({
          event_count: 4,
          client_keys: [
            key(A, { active: false, revoked: true, descendants: [B] }),
            key(B, { registered_by_kid: A, source: "key" }),
            key(C, { active: false, revoked: true }),
          ],
        })
      : undefined
  );
  renderManager();
  const revoked = await screen.findByTestId(`client-key-row-${A}`);
  expect(
    within(revoked).getByRole("button", { name: "Revoke successors (1)" })
  ).toBeInTheDocument();
  expect(within(screen.getByTestId(`client-key-row-${C}`)).queryByRole("button")).toBeNull();
  expect(
    within(screen.getByTestId(`client-key-row-${B}`)).getByText(/Rotated from/)
  ).toBeInTheDocument();
});

it("registers a public JWK and shows the returned kid; refuses a private JWK locally", async () => {
  const fetcher = stub((url, init) => {
    if (url === "/api/client-keys" && init?.method === "POST")
      return Response.json(
        { kid: A, tenant_id: "acme", client_id: "svc", source: "owner" },
        { status: 201 }
      );
    if (url === "/api/client-keys") return Response.json({ event_count: 0, client_keys: [] });
    return undefined;
  });
  renderManager();
  await screen.findByText("No client keys registered");
  fireEvent.change(screen.getByLabelText("Client id"), { target: { value: "svc" } });
  fireEvent.change(screen.getByLabelText("Public JWK (P-256)"), {
    target: { value: JSON.stringify({ kty: "EC", crv: "P-256", x: X, y: Y, d: "secret" }) },
  });
  fireEvent.click(screen.getByRole("button", { name: "Register key" }));
  await screen.findByText(/contains private key material/);
  expect(fetcher.mock.calls.some(([, init]) => init?.method === "POST")).toBe(false);

  fireEvent.change(screen.getByLabelText("Public JWK (P-256)"), {
    target: { value: JSON.stringify({ kty: "EC", crv: "P-256", x: X, y: Y }) },
  });
  fireEvent.click(screen.getByRole("button", { name: "Register key" }));
  await waitFor(() => expect(screen.getByTestId("registered-kid")).toHaveTextContent(A));
  const post = fetcher.mock.calls.find(([, init]) => init?.method === "POST");
  expect(JSON.parse(String(post?.[1]?.body))).toEqual({
    client_id: "svc",
    jwk: { kty: "EC", crv: "P-256", x: X, y: Y },
    scopes: ["events:read"],
  });
});

it("shows a configured JWKS source with its last sync in plain English", async () => {
  stub((url) => {
    if (url === "/api/client-keys") return Response.json({ event_count: 1, client_keys: [] });
    if (url === "/api/client-keys/source")
      return Response.json({
        source: {
          jwks_uri: "https://auth.example.com/jwks.json",
          client_id: "svc",
          scopes: ["events:read"],
          revoke_missing: false,
        },
        status: { last: { at: "2026-12-11T10:00:00Z", outcome: "ok", registered: [A], kids: [A] } },
      });
    return undefined;
  });
  renderManager();
  await waitFor(() =>
    expect(screen.getByLabelText("JWKS URL")).toHaveValue("https://auth.example.com/jwks.json")
  );
  expect(screen.getByTestId("jwks-sync-status")).toHaveTextContent("Synced");
  expect(screen.getByTestId("jwks-sync-status")).toHaveTextContent("1 added");
  expect(screen.getByRole("button", { name: /Sync now/ })).toBeInTheDocument();
});

it("keeps raw backend text out of user copy", () => {
  expect(errorMessage("brand_new_backend_code")).not.toContain("brand_new_backend_code");
  expect(syncOutcomeText("weird_outcome")).not.toContain("weird_outcome");
  expect(parsePublicJwk(JSON.stringify({ kty: "EC", crv: "P-256", x: X, y: Y, kid: A }))).toEqual({
    kty: "EC",
    crv: "P-256",
    x: X,
    y: Y,
    kid: A,
  });
  expect(
    parseSourceState({ jwks_uri: "https://a.example/j", client_id: "c", scopes: [] }).source
      ?.jwks_uri
  ).toBe("https://a.example/j");
  expect(parseSourceState(null)).toEqual({ source: null, status: null });
});
