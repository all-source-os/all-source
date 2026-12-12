# Stripe billing migration

Lemon Squeezy stops processing transactions, including renewals, on 31 March 2027. Its [migration hub](https://docs.lemonsqueezy.com/migration) is scheduled to open on 2 December 2026. Stripe Managed Payments retains a merchant-of-record model, subject to Stripe's eligibility review. The migration is not complete until checkout, subscription updates, webhooks and reconciliation work against the selected Stripe account.

## Current state

- The live Lemon Squeezy All Source store uses GBP. Its six plan prices matched the approved GBP prices when checked on 28 November 2026.
- The live store listed an active `BUILDPUBLIC50` promotion on 30 November 2026, labelled “50% off Indie for 6 months”. Preserve this offer in Stripe, including its eligibility, duration and redemption restrictions; verify the current Lemon Squeezy settings before configuring and testing the equivalent Stripe promotion.
- Its live subscriptions page showed no subscriptions on 29 November 2026. Recheck immediately before migration; this is not a guarantee that none will exist later.
- The production control plane has Lemon Squeezy credentials configured. A read of its secret names on 29 November 2026 showed no Stripe credentials.
- The pending three-store Lemon Squeezy implementation is not a launch path: new stores are unavailable and the service is closing.
- Stripe price catalogs, checkout, subscription synchronization and signed webhook handling are implemented behind configuration. Checkout remains disabled until `STRIPE_CHECKOUT_ENABLED=true` and must not be enabled before the migration gates pass.
- On 11 December 2026 the control plane (release v140), web (v40) and admin (v6) ran the Stripe code in production with both cutover switches off. The live Lemon Squeezy store still had no subscriptions.

## Stripe live account (12 December 2026)

Live sales use account `acct_1U0JXSLKmF2tPQXl` (WOLVEN TECH, GB, GBP settlement). The account also sells other products, so AllSource objects carry `allsource_*` metadata.

- Six plan products (`txcd_10103001`) with the approved amounts as their default prices: USD default, GBP and EUR options, tax-inclusive, lookup keys `indie_monthly` … `scale_annual`. All 18 amounts were read back from the live API and match the table below.
- Two egress pack products (`txcd_10103001`) with one-time, tax-inclusive prices: 100 GB £10.00 / $12.99 / €11.99 (`price_1UldYfLKmF2tPQXlrCHhIyxD`) and 1 TB £75.00 / $97.99 / €89.99 (`price_1UldYgLKmF2tPQXlxxRri7g1`). The control plane verifies a paid pack against the price's amount in the session currency, so the Stripe price is the source of truth for pack amounts.
- Webhook endpoint `we_1UlcK4LKmF2tPQXly1ZoRXdI` at `https://api.all-source.xyz/api/v1/webhooks/stripe`, the ten events below, API version `2025-03-31.basil`.
- Billing Portal configuration `bpc_1UlcJ9LKmF2tPQXlI9TjJkcq` is the account default (portal sessions use the default). It allows switching between the six plan prices with immediate invoiced proration, cancels at period end, and returns to `https://all-source.xyz/dashboard/billing`. Any other product on the account that opens a portal session without a configuration gets this one.
- `BUILDPUBLIC50` must be created by the owner in the dashboard: 50% off for six months, restricted to the Indie Monthly product `prod_VnCh1LtoaBwBl4`.
- The secret key (full access except money movement), webhook signing secret, plan price map and pack price map are in the 1Password item "Stripe - All Source". The production control plane holds `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `STRIPE_PRICE_MAP` and `STRIPE_EGRESS_PACK_PRICE_MAP` from that item since release v147; `STRIPE_CHECKOUT_ENABLED` is still unset.

Live `STRIPE_PRICE_MAP`:

```json
{"indie:annual":"price_1UlcI5LKmF2tPQXlhPZmyh5u","indie:monthly":"price_1UlcI5LKmF2tPQXlK0QP2So7","scale:annual":"price_1UlcI9LKmF2tPQXlKtJB0s52","scale:monthly":"price_1UlcI8LKmF2tPQXl7XjgplGa","studio:annual":"price_1UlcI7LKmF2tPQXlxhc9ZS4X","studio:monthly":"price_1UlcI6LKmF2tPQXlPfmdYCTZ"}
```

Load secrets with a guard that refuses empty values: when the 1Password CLI times out, `op` prints nothing and `fly secrets import` sets empty secrets.

## Stripe sandbox (11 December 2026)

The migration hub copied the store into the Stripe sandbox of account `acct_1UkqKQDG16Atpfcq` (All Source, WOLVEN TECH), and the Lemon Squeezy Migration Toolkit app is installed on the live account.

- The hub copied six products with single-currency USD prices converted from GBP (for example $24.50 instead of $24.99). These stay active but are no longer the default price, because the hub's subscription mapping may refer to them.
- Six new prices carry the approved amounts: USD default with GBP and EUR currency options, tax-inclusive. Each is its product's default price.
- All six products use tax code `txcd_10103001` (SaaS, business use) and are eligible for Managed Payments.
- `BUILDPUBLIC50` was copied as a 50% coupon for six months, restricted to Indie Monthly, with no expiry or redemption limit, matching the Lemon Squeezy discount.
- Webhook endpoint `we_1UlUAgDG16AtpfcqZHnfIMkA` points at the sandbox control plane with the ten events listed below, API version `2025-03-31.basil`. It was created through the API: the dashboard does not offer that version.
- The Billing Portal allows switching between the six new prices, applies changes immediately, prorates and invoices immediately, and redirects to the sandbox `/dashboard/billing`.

Sandbox `STRIPE_PRICE_MAP`:

```json
{"indie:monthly":"price_1UlSAWDG16Atpfcq4ce3ObbP","indie:annual":"price_1UlSC0DG16AtpfcqQZly6UA4","studio:monthly":"price_1UlSDRDG16AtpfcqG6G353Ie","studio:annual":"price_1UlSEODG16AtpfcqZ9Zu6she","scale:monthly":"price_1UlSFGDG16AtpfcqZ6eUjSkc","scale:annual":"price_1UlSG8DG16Atpfcqn6I0XL5N"}
```

The sandbox runs on its own Fly apps, `allsource-core-sandbox` and `allsource-control-plane-sandbox`, configured in `deploy/fly-sandbox/`. They hold test tenants only and run the images production uses. The sandbox secret key, webhook signing secret, shared JWT secret (`JWT_SECRET` on the control plane, `ALLSOURCE_JWT_SECRET` on Core; they must match or sign-up fails with "workspace provisioning unavailable") and the test user's credentials are in the 1Password item "Stripe Sandbox – All Source". Load them into Fly with `op read`, never by pasting.

The sandbox Core machine is kept stopped between test rounds (about $6/month while running). The sandbox control plane starts on request, but it reaches Core over `.internal`, which does not wake a stopped machine. Before a test round run `fly machine start 683d3d94a39618 -a allsource-core-sandbox` and wait for `/health`; stop it again afterwards. Its volume keeps the test tenants while it is stopped.

Checkout through the API needs an `Idempotency-Key` header of 16 to 128 characters.

### Sandbox results

| Case | Result |
| --- | --- |
| GBP Indie monthly checkout | Hosted page £18.99 per month, VAT 20% inclusive £3.17. Test card payment redirected to `/dashboard/billing?checkout=success`; two webhooks answered 200; the tenant's subscription became `indie`, `active`, provider `stripe`, monthly, currency GBP; the Billing Portal opened. |
| Price matrix (3 tiers × 2 periods × 3 currencies) | All 18 Checkout Sessions created through `/api/v1/billing/checkout` carried the approved amount, currency, price ID, inclusive tax behavior and interval. |
| USD Indie monthly with `BUILDPUBLIC50` | Hosted page $12.49 per month "until coupon expires", 50% off for 6 months. First invoice paid: subtotal $24.99, discount $12.50, total $12.49. |
| EUR Indie monthly checkout | Hosted page €22.99, VAT 20% inclusive €3.83. Paid; tenant subscription `indie`, `active`, provider `stripe`, currency EUR. |
| Plan change Indie → Studio monthly (`/api/v1/billing/change-plan`) | Stripe item and tenant tier switch to Studio at once, and the prorated difference is invoiced and charged immediately (EUR: −€22.99, +€94.99, invoice €72.00 paid, no pending items), matching the Billing Portal. |
| Cancellation (subscription deleted in Stripe) | Webhook answered 200; tenant subscription became tier `free`, status `canceled`; `subscription-currency` reports no subscription. The canceled primary keeps `payment_provider` `stripe` (replayed `customer.subscription.deleted` against `79793e5a`), so prepaid egress checkout still routes to Stripe. |

The sandbox control plane has no `AUTH_SERVICE_URL`, so password login takes the legacy Core path and signs a token for the email-derived tenant (`tenant-<email>`) rather than the `ws-` workspace created at registration. Use the token returned by registration for sandbox API tests.

Not yet exercised in the sandbox: renewal, failed payment and recovery, duplicate and delayed webhook delivery, egress packs, refunds and disputes, overage metering.

## Approved list prices

| Plan | GBP monthly | GBP annual | EUR monthly | EUR annual | USD monthly | USD annual |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Indie | £18.99 | £181.99 | €22.99 | €219.99 | $24.99 | $239.99 |
| Studio | £78.99 | £757.99 | €94.99 | €909.99 | $104.99 | $1,007.99 |
| Scale | £298.99 | £2,869.99 | €359.99 | €3,455.99 | $399.99 | $3,839.99 |

Use fixed currency prices for the approved amounts. GB uses GBP, EU member countries use EUR, and other or unknown locations use USD. Verify the amount, currency and billing interval on the Stripe-hosted checkout before accepting payment.

## Migration gates

1. Open the migration hub when available and connect the intended Stripe account. Confirm Managed Payments eligibility, product tax codes, merchant-of-record status and supported customer countries before enabling live sales.
2. Export relevant Lemon Squeezy records and review all live subscriptions, discounts and payment methods. PayPal subscriptions require customer action; card migration and notice are handled through the provider's migration flow. Do not assume customer or subscription identifiers remain unchanged.
3. In the provider-created sandbox, map products and configure all approved prices. Preserve the customer and subscription mappings produced by the migration hub. Set `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, and `STRIPE_PRICE_MAP` with six `tier:monthly` / `tier:annual` price IDs. Each price must support GBP, EUR and USD through its default currency and currency options. Configure the Stripe webhook endpoint at `/api/v1/webhooks/stripe` to send `customer.subscription.created`, `customer.subscription.updated`, `customer.subscription.deleted`, `customer.subscription.paused` and `customer.subscription.resumed`. Also enable `checkout.session.completed`, `checkout.session.async_payment_succeeded`, `charge.refunded`, `charge.dispute.created` and `charge.dispute.closed`. Subscription checkouts are acknowledged with 200 and take no action, because activation comes from `customer.subscription.created`. Egress pack payments are credited from the checkout events. A refund takes back its pro-rata share of the pack (`amount_refunded / amount_captured`, cumulative across partial refunds). A dispute takes back the rest of the pack while open, and a dispute closed as `won` restores what it took. The Stripe subscription metadata must contain the owning `tenant_id`; migrated subscriptions without this mapping cannot yet be synchronized.
4. Verify Stripe Checkout, webhook processing, subscription lifecycle and plan changes, customer self-service, invoices and reconciliation in the target account. Stripe invoices link to the Stripe dashboard for refund handling. Keep Lemon Squeezy handling active for subscriptions that remain there until their migration is verified.
5. Exercise all three currencies, monthly and annual checkout, activation, renewal, failed payments, plan changes and cancellation in sandbox. Verify idempotent webhook handling and existing tenant access throughout.
6. Compare live provider prices with the stakeholder page, verify production configuration and perform controlled live checks before directing customers to Stripe. Coordinate `BILLING_REGIONAL_PRICING_ENABLED=true` on web with `STRIPE_CHECKOUT_ENABLED=true` on the control plane. Keep the existing provider path available while it remains supported.

## Deployment and hub checklist

1. Review and merge the billing PR, then deploy its control-plane, web and admin images using the existing deployment procedures. Confirm each deployment created a new release. Leave both cutover switches disabled. Open `https://admin.all-source.xyz/regional-pricing` as a signed-in admin and confirm a signed-out visitor is redirected to login. The admin Fly machine can stop while idle and should start on request.
2. Open the [migration hub](https://app.lemonsqueezy.com/migration), connect or create the intended Stripe account, and confirm Managed Payments eligibility. Export customers, orders and subscriptions from Lemon Squeezy; recheck active subscriptions, discounts and payment methods. Review customers requiring action and provider notices before confirming any migration.
3. In the hub's sandbox, configure the six recurring prices, each with the three approved currency amounts in the table above. Provision an isolated test control plane and test tenants, then configure it with its own `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET` and `STRIPE_PRICE_MAP`; never use live credentials or webhooks in the sandbox. The map is a JSON object with exactly these six keys:

   ```json
   {"indie:monthly":"price_...","indie:annual":"price_...","studio:monthly":"price_...","studio:annual":"price_...","scale:monthly":"price_...","scale:annual":"price_..."}
   ```

   Replace every placeholder with a distinct real price ID from the selected account. Verify active status, recurring interval, and all three currency options against Stripe and the stakeholder page. A successful configuration parse alone does not verify provider prices.
4. Register the control-plane webhook at `https://api.all-source.xyz/api/v1/webhooks/stripe` for live mode; use the corresponding sandbox URL and signing secret for sandbox testing. Subscribe to `customer.subscription.created`, `customer.subscription.updated`, `customer.subscription.deleted`, `customer.subscription.paused`, `customer.subscription.resumed`, `checkout.session.completed`, `checkout.session.async_payment_succeeded`, `charge.refunded`, `charge.dispute.created` and `charge.dispute.closed`. Confirm signed delivery and retry behavior in Stripe's endpoint logs. Confirm the one-time Checkout Session create and `payment_intent` lookup are accepted with `Stripe-Version: 2025-03-31.basil` (the docs require "2025-03-31.basil or later").
5. For each migrated subscription, reconcile the hub's customer and subscription mapping to the correct tenant. Its Stripe subscription must have `metadata.tenant_id`, one licensed item whose price ID is present in `STRIPE_PRICE_MAP`, and optionally one metered item whose price is `STRIPE_OVERAGE_PRICE_ID`; any other item makes synchronization return an error. Preserve existing terms and discounts. If the hub produces different price IDs, multiple items or missing mappings, stop and resolve compatibility before moving that subscription; do not change a customer's billing terms to fit the map without review.
6. In sandbox, test GBP, EUR and USD for every plan and interval. Complete checkout and confirm tenant entitlements, then exercise renewal, payment failure, recovery, plan change, cancellation, duplicate and delayed webhook delivery, customer self-service, invoice visibility and reconciliation. Test `BUILDPUBLIC50` against the original offer's eligibility and six-month duration, including an eligible Indie purchase and an ineligible purchase. Confirm existing Lemon Squeezy subscribers retain access and their original billing terms. Record failures and resolve them before live activation.
7. Configure the live account separately, compare all 18 amounts and six intervals against the table, and confirm the live webhook and tenant mapping. Coordinate both switches, verify public pricing and hosted checkout amounts for each region, and make a controlled live purchase. Verify its payment, webhook, tenant entitlement and invoice before directing customers to Stripe.

## Rollback and monitoring

- Before the first Stripe purchase, disable both switches to return new checkout and public prices to Lemon Squeezy. Check the live catalog and checkout after rollout changes.
- Once Stripe subscriptions exist, turning off Stripe checkout does not move those subscriptions back to Lemon Squeezy. Keep Stripe credentials, webhook and subscription handling active; reconcile every affected customer before changing provider routing. Verify existing subscribers' plan changes and catalog display during any rollback. Do not remove the Stripe configuration or reverse provider-side migration without a separate customer migration plan.
- Watch Stripe webhook delivery failures and control-plane synchronization errors. A failed sync returns HTTP 503 for retry; verify the subscription's tenant, item count and price ID before replaying it.
- Admin MRR/ARR are USD list-price estimates per provider (`by_provider`), not billed amounts. Use Stripe reporting for billed revenue.

## Owner steps for the Stripe billing surfaces

These steps are not done by code. Complete them in the Stripe sandbox first, then in live mode, before setting `STRIPE_CHECKOUT_ENABLED=true`.

### Billing Portal configuration

The dashboard's Manage Subscription button opens a Stripe Billing Portal session. If the tenant has no Stripe customer id, or the session call fails, the control plane returns the Stripe Onelink fallback `https://link.com` instead (see [Stripe Managed Payments](https://docs.stripe.com/payments/managed-payments/how-it-works)).

In the Dashboard under Settings > Billing > Customer portal ([docs](https://docs.stripe.com/customer-management/configure-portal)):

- Enable **Switch plan** and add the six `STRIPE_PRICE_MAP` prices as the selectable products. Enable **Prorate subscription updates** and set it to invoice immediately, matching the dashboard FAQ ("the new plan applies immediately and the difference is prorated").
- Leave **Manage downgrades** at its default (update immediately) so a downgrade matches the FAQ.
- Enable **Cancel subscription** and **Payment methods**. Enable **Invoice history visible**.
- Set the default redirect link to `FRONTEND_URL` + `/dashboard/billing`, the return URL the control plane sends.

### Overage metered usage

Overage for Stripe tenants is reported as billing meter events (`POST /v1/billing/meter_events`, [docs](https://docs.stripe.com/api/billing/meter-event/create)). The scheduled overage reporter sends the change since the last report, once per metric (events, queries) per billing period. Each event's identifier is `<tenant>:<metric>:<period start>:<cumulative overage>`; Stripe dedupes an identifier only within a rolling 24-hour window.

Enabling overage for a Stripe tenant calls `POST /v1/subscription_items` ([docs](https://docs.stripe.com/api/subscription_items/create)) to add the `STRIPE_OVERAGE_PRICE_ID` item to the tenant's subscription, and stores the item id. The flag is stored only if Stripe accepts the item. Disabling calls `DELETE /v1/subscription_items/{id}` ([docs](https://docs.stripe.com/api/subscription_items/delete)); the subscription stays active. The delete call does not set `clear_usage`, so usage already reported is kept. Whether Stripe bills usage that was reported before the item was removed is a sandbox check (step 4).

Owner steps:

1. Create a Billing Meter in the Dashboard (Billing > Meters). Its event name is the value of `STRIPE_OVERAGE_METER_EVENT_NAME`. Its payload keys must be the defaults `stripe_customer_id` and `value`.
2. Create a metered recurring price for overage units in each billing currency. Its id is `STRIPE_OVERAGE_PRICE_ID`, and it must use this meter. No subscription needs the item added by hand: enabling overage adds it.
3. Verify in sandbox that a reported meter event appears in the meter's summary. Stripe processes meter events asynchronously, so an upcoming invoice can lag the report ([recording usage](https://docs.stripe.com/billing/subscriptions/usage-based/recording-usage)).
4. Sandbox checks, first, before enabling overage for any live tenant. Managed Payments support for metered prices is not documented either way ([Managed Payments](https://docs.stripe.com/payments/managed-payments/how-it-works)): confirm that a Managed Payments subscription accepts a second, metered item and that the invoice includes the metered charge. Confirm the meter events are accepted with `Stripe-Version: 2025-03-31.basil`; the reference examples show a newer version. Confirm that removing the metered item keeps already-reported usage on the invoice.
### Egress pack prices

Prepaid egress packs are one-time purchases. Create one Stripe one-time price per pack and currency (GBP, EUR, USD), then set `STRIPE_EGRESS_PACK_PRICE_MAP` to the JSON map from pack id to `price_...` id. Confirm the pack ids against the code before setting the variable; a missing pack id means that pack cannot be bought.

### Environment variables

| Variable | Purpose | Verified at boot |
| --- | --- | --- |
| `STRIPE_SECRET_KEY` | Stripe API key for checkout, portal and price lookups | Presence |
| `STRIPE_WEBHOOK_SECRET` | Signature check on `/api/v1/webhooks/stripe` | Presence |
| `STRIPE_PRICE_MAP` | Six `tier:monthly` / `tier:annual` price ids | Presence, JSON, all six entries, `price_` prefix |
| `STRIPE_CHECKOUT_ENABLED` | Switches new checkouts and the default public catalog to Stripe. Plan changes follow each subscription's payment provider | No |
| `STRIPE_OVERAGE_METER_EVENT_NAME` | Billing Meter event name for overage usage. Unset disables Stripe overage reporting | Set together with the price id; requires `STRIPE_SECRET_KEY`; startup fails otherwise |
| `STRIPE_OVERAGE_PRICE_ID` | Metered overage price id, added to a subscription when its overage is enabled | Set together with the meter event name; requires `STRIPE_SECRET_KEY`; startup fails otherwise |
| `STRIPE_EGRESS_PACK_PRICE_MAP` | Egress pack id to one-time price id | No |

The boot self-check (`/billing/config-check`) reads the first three without calling Stripe. Its manual list reminds the owner of the Billing Portal and the event list.

### Discounts

LemonSqueezy coupons do not carry over to Stripe. Before sending a launch discount, create a Stripe promotion code with the same value and send that code instead. Subscriptions that carry a LemonSqueezy discount are not migrated with it.

Stripe's [Managed Payments eligibility requirements](https://docs.stripe.com/payments/managed-payments/eligibility) and [local currency pricing guidance](https://docs.stripe.com/payments/checkout/localize-prices) describe the provider constraints. Dashboard MRR and ARR are list-price estimates in USD, valued from the approved list prices per provider. They are not billed amounts and not per-currency revenue.
