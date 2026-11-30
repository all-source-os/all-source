# Stripe billing migration

Lemon Squeezy stops processing transactions, including renewals, on 31 March 2027. Its [migration hub](https://docs.lemonsqueezy.com/migration) is scheduled to open on 2 December 2026. Stripe Managed Payments retains a merchant-of-record model, subject to Stripe's eligibility review. The migration is not complete until checkout, subscription updates, webhooks and reconciliation work against the selected Stripe account.

## Current state

- The live Lemon Squeezy All Source store uses GBP. Its six plan prices matched the approved GBP prices when checked on 28 November 2026.
- The live store listed an active `BUILDPUBLIC50` promotion on 30 November 2026, labelled “50% off Indie for 6 months”. Preserve this offer in Stripe, including its eligibility, duration and redemption restrictions; verify the current Lemon Squeezy settings before configuring and testing the equivalent Stripe promotion.
- Its live subscriptions page showed no subscriptions on 29 November 2026. Recheck immediately before migration; this is not a guarantee that none will exist later.
- The production control plane has Lemon Squeezy credentials configured. A read of its secret names on 29 November 2026 showed no Stripe credentials.
- The pending three-store Lemon Squeezy implementation is not a launch path: new stores are unavailable and the service is closing.
- Stripe price catalogs, checkout, subscription synchronization and signed webhook handling are implemented behind configuration. Checkout remains disabled until `STRIPE_CHECKOUT_ENABLED=true` and must not be enabled before the migration gates pass.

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
3. In the provider-created sandbox, map products and configure all approved prices. Preserve the customer and subscription mappings produced by the migration hub. Set `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, and `STRIPE_PRICE_MAP` with six `tier:monthly` / `tier:annual` price IDs. Each price must support GBP, EUR and USD through its default currency and currency options. Configure the Stripe webhook to send subscription lifecycle events to `/api/v1/webhooks/stripe`. The Stripe subscription metadata must contain the owning `tenant_id`; migrated subscriptions without this mapping cannot yet be synchronized.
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
4. Register the control-plane webhook at `https://api.all-source.xyz/api/v1/webhooks/stripe` for live mode; use the corresponding sandbox URL and signing secret for sandbox testing. Subscribe to `customer.subscription.created`, `customer.subscription.updated`, `customer.subscription.deleted`, `customer.subscription.paused`, and `customer.subscription.resumed`. Confirm signed delivery and retry behavior in Stripe's endpoint logs.
5. For each migrated subscription, reconcile the hub's customer and subscription mapping to the correct tenant. Its Stripe subscription must have `metadata.tenant_id`, exactly one subscription item, and a price ID present in `STRIPE_PRICE_MAP`; otherwise synchronization returns an error. Preserve existing terms and discounts. If the hub produces different price IDs, multiple items or missing mappings, stop and resolve compatibility before moving that subscription; do not change a customer's billing terms to fit the map without review.
6. In sandbox, test GBP, EUR and USD for every plan and interval. Complete checkout and confirm tenant entitlements, then exercise renewal, payment failure, recovery, plan change, cancellation, duplicate and delayed webhook delivery, customer self-service, invoice visibility and reconciliation. Test `BUILDPUBLIC50` against the original offer's eligibility and six-month duration, including an eligible Indie purchase and an ineligible purchase. Confirm existing Lemon Squeezy subscribers retain access and their original billing terms. Record failures and resolve them before live activation.
7. Configure the live account separately, compare all 18 amounts and six intervals against the table, and confirm the live webhook and tenant mapping. Coordinate both switches, verify public pricing and hosted checkout amounts for each region, and make a controlled live purchase. Verify its payment, webhook, tenant entitlement and invoice before directing customers to Stripe.

## Rollback and monitoring

- Before the first Stripe purchase, disable both switches to return new checkout and public prices to Lemon Squeezy. Check the live catalog and checkout after rollout changes.
- Once Stripe subscriptions exist, turning off Stripe checkout does not move those subscriptions back to Lemon Squeezy. Keep Stripe credentials, webhook and subscription handling active; reconcile every affected customer before changing provider routing. Verify existing subscribers' plan changes and catalog display during any rollback. Do not remove the Stripe configuration or reverse provider-side migration without a separate customer migration plan.
- Watch Stripe webhook delivery failures and control-plane synchronization errors. A failed sync returns HTTP 503 for retry; verify the subscription's tenant, item count and price ID before replaying it.
- Revenue estimates in the admin dashboard are suppressed for Stripe because fixed USD estimates cannot represent multi-currency revenue. Use Stripe reporting until a reconciled reporting path exists.

Stripe's [Managed Payments eligibility requirements](https://docs.stripe.com/payments/managed-payments/eligibility) and [local currency pricing guidance](https://docs.stripe.com/payments/checkout/localize-prices) describe the provider constraints. Existing dashboard revenue calculations use fixed USD tier estimates; do not treat them as actual multi-currency revenue.
