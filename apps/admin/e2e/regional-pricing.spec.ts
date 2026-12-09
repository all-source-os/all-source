import { createServer, type Server } from "node:http";
import { expect, test } from "@playwright/test";

test.describe.configure({ mode: "serial" });
let auth: Server | undefined;

test.beforeAll(async () => {
  if (process.env.CONTROL_PLANE_INTERNAL_URL !== "http://127.0.0.1:3987") return;
  const server = createServer((req, res) => {
    if (req.url !== "/api/v1/auth/session" || !req.headers.authorization?.startsWith("Bearer ")) {
      res.writeHead(401).end();
      return;
    }
    res
      .writeHead(200, { "Content-Type": "application/json" })
      .end(JSON.stringify({ user: { id: "admin", email: "admin@example.com" } }));
  });
  auth = server;
  await new Promise<void>((resolve) => server.listen(3987, "127.0.0.1", resolve));
});

test.afterAll(async () => {
  if (auth)
    await new Promise<void>((resolve, reject) =>
      auth?.close((err) => (err ? reject(err) : resolve()))
    );
});

test("requires admin sign-in", async ({ page }) => {
  await page.goto("/regional-pricing");
  await expect(page).toHaveURL(/\/login\?redirect=/);
});

test("shows approved prices and provider verification to admins", async ({ page }) => {
  test.skip(
    process.env.CONTROL_PLANE_INTERNAL_URL !== "http://127.0.0.1:3987",
    "Run with test:e2e:regional"
  );
  const b64 = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
  const token = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ sub: "admin", role: "admin", exp: Math.floor(Date.now() / 1000) + 3600 })}.test`;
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
      json: { data: { user: { id: "admin", email: "admin@example.com", role: "admin" } } },
    })
  );
  await page.route("**/api/v1/admin/billing/stripe-catalog?currency=*", (route) => {
    const currency = new URL(route.request().url()).searchParams.get("currency");
    const amounts =
      currency === "GBP"
        ? [
            [1899, 18199],
            [7899, 75799],
            [29899, 286999],
          ]
        : currency === "EUR"
          ? [
              [2299, 21999],
              [9499, 90999],
              [35999, 345599],
            ]
          : [
              [2499, 23999],
              [10499, 100799],
              [39999, 383999],
            ];
    const tiers = ["indie", "studio", "scale"].map((tier, index) => ({
      tier,
      monthly: { cents: amounts[index]?.[0] },
      annual: { cents: amounts[index]?.[1] },
    }));
    return route.fulfill({ json: { currency, tiers, fetched_at: new Date().toISOString() } });
  });
  await page.goto("/regional-pricing");
  await expect(page.getByRole("heading", { name: "Regional pricing" })).toBeVisible();
  await expect(page.getByText("Matches approved prices")).toHaveCount(3);
  await expect(page.getByText("€22.99 / month")).toBeVisible();
  await expect(page.getByText("$3,839.99 / year")).toBeVisible();
});

test("shows Stripe invoice totals and follows provider cursors", async ({ page }) => {
  test.skip(
    process.env.CONTROL_PLANE_INTERNAL_URL !== "http://127.0.0.1:3987",
    "Run with test:e2e:regional"
  );
  const b64 = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
  const token = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ sub: "admin", role: "admin", exp: Math.floor(Date.now() / 1000) + 3600 })}.test`;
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
      json: { data: { user: { id: "admin", email: "admin@example.com", role: "admin" } } },
    })
  );
  await page.route("**/api/v1/admin/billing/revenue*", (route) =>
    route.fulfill({ json: { mrr: 0, arr: 0, growth_rate: 0, churn_rate: 0, trend: [] } })
  );
  await page.route("**/api/v1/admin/billing/invoices*", (route) =>
    route.fulfill({ json: { invoices: [], total: 0, page: 1, total_pages: 1 } })
  );
  await page.route("**/api/v1/admin/billing/dunning", (route) =>
    route.fulfill({ json: { entries: [] } })
  );
  await page.route("**/api/v1/admin/billing/stripe-invoices**", (route) => {
    const next = new URL(route.request().url()).searchParams.has("starting_after");
    return route.fulfill({
      json: {
        has_more: !next,
        data: [
          {
            id: next ? "in_2" : "in_1",
            number: next ? "INV-2" : "INV-1",
            customer_name: "Example",
            status: "paid",
            currency: "eur",
            total: next ? 9499 : 2299,
            created: 1800000000,
          },
        ],
      },
    });
  });
  await page.goto("/billing");
  const section = page
    .getByRole("heading", { name: "Stripe invoices", exact: true })
    .locator("../..");
  await expect(section.getByText("€22.99")).toBeVisible();
  await section.getByRole("button", { name: "Next" }).click();
  await expect(section.getByText("€94.99")).toBeVisible();
  await section.getByRole("button", { name: "Previous" }).click();
  await expect(section.getByText("€22.99")).toBeVisible();
});
