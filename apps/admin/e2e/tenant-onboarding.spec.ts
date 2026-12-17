import { expect, type Page, test } from "@playwright/test";

/**
 * Operator onboarding of a service tenant with no owner account: create the
 * tenant, then point the Control Plane at the service's JWKS URL. The Control
 * Plane is mocked; apps/control-plane/client_key_source_admin_test.go covers
 * the routes against a real Core.
 */

const TENANT_ID = "ready-play-days";
const JWKS_URI = "https://readyplaydays.com/api/.well-known/jwks.json";
const CLIENT_ID = "ready-play-days-api";
const SCOPES = ["events:read", "events:write", "projections:read", "projections:write"];

async function mockAuth(page: Page) {
  const b64 = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
  const token = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ sub: "admin-1", role: "admin", exp: Math.floor(Date.now() / 1000) + 3600 })}.test-only`;
  // proxy.ts redirects to /login unless an admin_token cookie decodes to role "admin".
  await page.context().addCookies([
    {
      name: "admin_token",
      value: token,
      domain: "localhost",
      path: "/",
      httpOnly: true,
      sameSite: "Lax",
    },
  ]);
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        data: { user: { id: "admin-1", email: "admin@allsource.co", role: "admin" } },
      }),
    })
  );
}

function json(body: unknown, status = 200) {
  return { status, contentType: "application/json", body: JSON.stringify(body) };
}

const tenant = {
  id: TENANT_ID,
  name: "Ready Play Days",
  plan: null,
  status: "active",
  created_at: "2026-12-17T09:00:00Z",
  quotas: { event_limit: 100_000, query_limit: 10_000, storage_limit_mb: 1_000 },
  members: [],
};

async function mockTenantDetail(page: Page) {
  await page.route(`**/api/v1/admin/tenants/${TENANT_ID}`, (route) => route.fulfill(json(tenant)));
  await page.route(`**/api/v1/admin/tenants/${TENANT_ID}/usage`, (route) =>
    route.fulfill(json({ event_count: 0, query_count: 0, storage_bytes: 0, daily_usage: [] }))
  );
  await page.route(`**/api/v1/admin/tenants/${TENANT_ID}/client-keys`, (route) =>
    route.fulfill(json({ tenant_id: TENANT_ID, client_keys: [], event_count: 0 }))
  );
}

test.describe("Tenant onboarding", () => {
  test.beforeEach(async ({ page }) => {
    await mockAuth(page);
  });

  test("create tenant: refuses a bad id, shows a conflict, then opens the new tenant", async ({
    page,
  }) => {
    await page.route("**/api/v1/admin/tenants?*", (route) =>
      route.fulfill(json({ tenants: [], total: 0, page: 1, per_page: 10 }))
    );
    const posts: unknown[] = [];
    await page.route("**/api/v1/admin/tenants", async (route) => {
      const body = route.request().postDataJSON();
      posts.push(body);
      if (posts.length === 1) {
        return route.fulfill(json({ error: "tenant already exists" }, 409));
      }
      return route.fulfill(json({ ...tenant, _links: {} }, 201));
    });
    await mockTenantDetail(page);
    await page.route(`**/api/v1/admin/tenants/${TENANT_ID}/client-key-source`, (route) =>
      route.fulfill(json({ tenant_id: TENANT_ID, source: null, status: null }))
    );

    await page.goto("/tenants");
    await page.getByTestId("create-tenant-btn").click();
    await expect(page.getByTestId("create-tenant-dialog")).toBeVisible();

    await page.getByTestId("create-tenant-id").fill("ready play days");
    await page.getByTestId("create-tenant-name").fill("Ready Play Days");
    await expect(page.getByTestId("create-tenant-id-problem")).toContainText("letters, digits");
    await expect(page.getByTestId("create-tenant-submit-btn")).toBeDisabled();

    await page.getByTestId("create-tenant-id").fill(TENANT_ID);
    await page.getByTestId("create-tenant-submit-btn").click();
    await expect(page.getByTestId("create-tenant-error")).toContainText(
      `a tenant with id ${TENANT_ID} already exists`
    );

    await page.getByTestId("create-tenant-submit-btn").click();
    await expect(page).toHaveURL(new RegExp(`/tenants/${TENANT_ID}$`));
    expect(posts[1]).toEqual({ id: TENANT_ID, name: "Ready Play Days" });
    await expect(page.getByTestId("client-key-source-empty")).toBeVisible();
  });

  test("JWKS source: set, sync now, show a refusal, stop", async ({ page }) => {
    await mockTenantDetail(page);
    let source: Record<string, unknown> | null = null;
    let status: Record<string, unknown> | null = null;
    const puts: unknown[] = [];
    await page.route(`**/api/v1/admin/tenants/${TENANT_ID}/client-key-source`, async (route) => {
      const method = route.request().method();
      if (method === "PUT") {
        const body = route.request().postDataJSON();
        puts.push(body);
        if (String(body.jwks_uri).startsWith("http:")) {
          return route.fulfill(
            json({ error: "invalid_source", message: "jwks_uri must use https" }, 400)
          );
        }
        source = {
          version: 1,
          ...body,
          updated_by: "operator:admin-1",
          updated_at: "2026-12-17T09:05:00Z",
        };
        status = { version: 1, next_due_at: "2026-12-17T09:05:00Z" };
        return route.fulfill(json({ tenant_id: TENANT_ID, source }));
      }
      if (method === "DELETE") {
        source = null;
        status = null;
        return route.fulfill(json({ tenant_id: TENANT_ID, deleted: true }));
      }
      return route.fulfill(json({ tenant_id: TENANT_ID, source, status }));
    });
    let syncs = 0;
    await page.route(`**/api/v1/admin/tenants/${TENANT_ID}/client-key-source/sync`, (route) => {
      syncs += 1;
      if (syncs > 1) {
        return route.fulfill(
          json({ error: "sync_too_soon", message: "sync at most once a minute" }, 429)
        );
      }
      const last = {
        at: "2026-12-17T09:06:00Z",
        outcome: "ok",
        kids: ["kid-1"],
        registered: ["kid-1"],
      };
      status = { version: 1, next_due_at: "2026-12-17T09:11:00Z", last };
      return route.fulfill(json({ tenant_id: TENANT_ID, status }));
    });

    await page.goto(`/tenants/${TENANT_ID}`);
    await expect(page.getByTestId("client-key-source-empty")).toBeVisible();

    await page.getByTestId("client-key-source-uri").fill("http://readyplaydays.com/jwks");
    await page.getByTestId("client-key-source-client-id").fill(CLIENT_ID);
    await page.getByTestId("client-key-source-save-btn").click();
    await expect(page.getByTestId("client-key-source-action-error")).toContainText(
      "jwks_uri must use https"
    );

    await page.getByTestId("client-key-source-uri").fill(JWKS_URI);
    for (const scope of SCOPES.slice(1)) {
      await page.getByTestId(`client-key-source-scope-${scope}`).click();
    }
    await page.getByTestId("client-key-source-revoke-missing").check();
    await page.getByTestId("client-key-source-save-btn").click();
    await expect(page.getByTestId("client-key-source-current")).toContainText(JWKS_URI);
    await expect(page.getByTestId("client-key-source-current")).toContainText("operator:admin-1");
    await expect(page.getByTestId("client-key-source-never-synced")).toBeVisible();
    expect(puts[1]).toEqual({
      jwks_uri: JWKS_URI,
      client_id: CLIENT_ID,
      scopes: SCOPES,
      revoke_missing: true,
    });

    await page.getByTestId("client-key-source-sync-btn").click();
    await expect(page.getByTestId("client-key-source-last-sync")).toContainText("1 registered");
    await expect(page.getByTestId("client-key-source-notice")).toContainText("Synced");

    await page.getByTestId("client-key-source-sync-btn").click();
    await expect(page.getByTestId("client-key-source-action-error")).toContainText(
      "sync at most once a minute"
    );

    await page.getByTestId("client-key-source-stop-btn").click();
    await expect(page.getByTestId("client-key-source-empty")).toBeVisible();
    await expect(page.getByTestId("client-key-source-notice")).toContainText("stay active");
  });

  test("JWKS source: an unavailable authority shows the error with a retry", async ({ page }) => {
    await mockTenantDetail(page);
    await page.route(`**/api/v1/admin/tenants/${TENANT_ID}/client-key-source`, (route) =>
      route.fulfill(
        json(
          {
            error: "authority_unavailable",
            message: "client key authority is unavailable; retry shortly",
          },
          503
        )
      )
    );
    await page.goto(`/tenants/${TENANT_ID}`);
    await expect(page.getByTestId("client-key-source-error")).toContainText("retry shortly");
    await expect(page.getByTestId("client-key-source-retry-btn")).toBeVisible();
  });
});
