package usecases

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

type countingCore struct {
	*prepaidTestCore
	calls []string
}

func (c *countingCore) ChangeEgress(ctx context.Context, tenant string, command map[string]any) error {
	c.calls = append(c.calls, fmt.Sprint(command["payment_id"]))
	return c.prepaidTestCore.ChangeEgress(ctx, tenant, command)
}

type stripeTenants struct{ byID map[string]*entities.Tenant }

func (s *stripeTenants) FindByID(id string) (*entities.Tenant, error) {
	tenant, ok := s.byID[id]
	if !ok {
		return nil, errors.New("tenant not found")
	}
	return tenant, nil
}

type stripePackFake struct {
	amounts map[string]int64 // by lowercase currency; "" is the price's default
	created []clients.StripeOneTimeCheckoutRequest
	session clients.StripeCheckoutDetails
}

func (f *stripePackFake) OneTimePrice(_ context.Context, _, currency string) (int64, error) {
	amount, ok := f.amounts[strings.ToLower(currency)]
	if !ok {
		return 0, fmt.Errorf("no %s amount", currency)
	}
	return amount, nil
}

func (f *stripePackFake) CreateCheckout(_ context.Context, r clients.StripeOneTimeCheckoutRequest) (*clients.StripeCheckoutSession, error) {
	f.created = append(f.created, r)
	return &clients.StripeCheckoutSession{ID: "cs_pack_1", URL: "https://checkout.stripe.test/pack"}, nil
}

func (f *stripePackFake) CheckoutSession(context.Context, string) (*clients.StripeCheckoutDetails, error) {
	session := f.session
	return &session, nil
}

func (f *stripePackFake) CheckoutSessionByPaymentIntent(context.Context, string) (*clients.StripeCheckoutDetails, error) {
	session := f.session
	return &session, nil
}

// Tax is added on top of the subtotal, so amount_total exceeds the verified price.
func paidStripePackSession(nonce string) clients.StripeCheckoutDetails {
	details := clients.StripeCheckoutDetails{
		ID: "cs_pack_1", Mode: "payment", PaymentStatus: "paid", Currency: "gbp", AmountSubtotal: 1000, AmountTotal: 1200,
		Metadata: map[string]string{"tenant_id": "owner-tenant", "egress_pack": "100gb", "egress_checkout": nonce},
	}
	details.LineItems.Data = append(details.LineItems.Data, struct {
		Quantity int64 `json:"quantity"`
		Price    struct {
			ID string `json:"id"`
		} `json:"price"`
	}{Quantity: 1})
	details.LineItems.Data[0].Price.ID = "price_gbp_100gb"
	return details
}

type stripeFixture struct {
	service *EgressPrepaid
	core    *countingCore
	ls      *prepaidTestProvider
	stripe  *stripePackFake
	tenants *stripeTenants
}

func newStripeFixture(t *testing.T, tenant *entities.Tenant, newTenantsOnStripe bool) stripeFixture {
	t.Helper()
	core := &countingCore{prepaidTestCore: &prepaidTestCore{values: map[string]any{}, credited: map[string]uint64{}, refunded: map[string]bool{}}}
	ls := &prepaidTestProvider{price: 1000}
	ls.order.StoreID = 5
	service, err := NewEgressPrepaid(core, ls, `{"100gb":"123"}`)
	if err != nil {
		t.Fatal(err)
	}
	stripe := &stripePackFake{amounts: map[string]int64{"": 1000, "gbp": 1000, "usd": 1299}}
	tenants := &stripeTenants{byID: map[string]*entities.Tenant{}}
	if tenant != nil {
		tenants.byID["owner-tenant"] = tenant
	}
	service, err = service.WithStripe(StripePackConfig{
		Tenants: tenants, Provider: stripe, PricesJSON: `{"100gb":"price_gbp_100gb","1tb":"price_gbp_1tb"}`,
		NewTenantsOnStripe: newTenantsOnStripe, SuccessURL: "https://app.test/success", CancelURL: "https://app.test/cancel",
	})
	if err != nil {
		t.Fatal(err)
	}
	return stripeFixture{service: service, core: core, ls: ls, stripe: stripe, tenants: tenants}
}

func stripeBilledTenant() *entities.Tenant {
	return &entities.Tenant{ID: "owner-tenant", Metadata: map[string]interface{}{"subscription": &entities.SubscriptionMetadata{SubscriptionID: "sub_1", PaymentProvider: "stripe"}}}
}

func lemonSqueezyBilledTenant() *entities.Tenant {
	return &entities.Tenant{ID: "owner-tenant", Metadata: map[string]interface{}{"subscription": &entities.SubscriptionMetadata{SubscriptionID: "sub_ls", PaymentProvider: "lemonsqueezy"}}}
}

func TestEgressPrepaidPackCheckoutRoutesByBillingProvider(t *testing.T) {
	for _, test := range []struct {
		name       string
		tenant     *entities.Tenant
		newStripe  bool
		wantStripe bool
	}{
		{"stripe-billed", stripeBilledTenant(), false, true},
		{"lemonsqueezy-billed", lemonSqueezyBilledTenant(), true, false},
		{"legacy-lemonsqueezy-billed", &entities.Tenant{ID: "owner-tenant", Metadata: map[string]interface{}{"subscription": &entities.SubscriptionMetadata{SubscriptionID: "sub_ls"}}}, true, false},
		{"unbilled-stripe-checkout-on", &entities.Tenant{ID: "owner-tenant"}, true, true},
		{"unbilled-stripe-checkout-off", &entities.Tenant{ID: "owner-tenant"}, false, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newStripeFixture(t, test.tenant, test.newStripe)
			result, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb")
			if err != nil {
				t.Fatal(err)
			}
			if test.wantStripe {
				if len(f.stripe.created) != 1 || f.ls.custom != nil || result.URL != "https://checkout.stripe.test/pack" {
					t.Fatalf("stripe=%d ls=%v url=%s", len(f.stripe.created), f.ls.custom, result.URL)
				}
				request := f.stripe.created[0]
				if request.PriceID != "price_gbp_100gb" || request.TenantID != "owner-tenant" || request.Pack != "100gb" || request.IdempotencyKey != request.Nonce {
					t.Fatalf("request=%+v", request)
				}
				return
			}
			if len(f.stripe.created) != 0 || f.ls.custom["tenant_id"] != "owner-tenant" {
				t.Fatalf("stripe=%d ls=%v", len(f.stripe.created), f.ls.custom)
			}
		})
	}
}

func TestEgressPrepaidStripeCreditsPaidSessionOnce(t *testing.T) {
	f := newStripeFixture(t, stripeBilledTenant(), false)
	if _, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err != nil {
		t.Fatal(err)
	}
	f.stripe.session = paidStripePackSession(f.stripe.created[0].Nonce)
	for range 2 {
		if err := f.service.ProcessStripeCheckout(context.Background(), "cs_pack_1"); err != nil {
			t.Fatal(err)
		}
	}
	if f.core.tenant != "owner-tenant" || len(f.core.calls) != 2 || f.core.calls[0] != "stripe:cs_pack_1" || f.core.calls[1] != "stripe:cs_pack_1" {
		t.Fatalf("tenant=%s calls=%v", f.core.tenant, f.core.calls)
	}
	if f.core.credited["stripe:cs_pack_1"] != 100_000_000_000 {
		t.Fatalf("credited=%v", f.core.credited)
	}
}

func TestEgressPrepaidStripeCreditsPackPaidInPriceCurrencyOption(t *testing.T) {
	f := newStripeFixture(t, stripeBilledTenant(), false)
	if _, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err != nil {
		t.Fatal(err)
	}
	f.stripe.session = paidStripePackSession(f.stripe.created[0].Nonce)
	f.stripe.session.Currency, f.stripe.session.AmountSubtotal = "usd", 1299
	if err := f.service.ProcessStripeCheckout(context.Background(), "cs_pack_1"); err != nil {
		t.Fatal(err)
	}
	if len(f.core.calls) != 1 {
		t.Fatalf("ledger calls = %v, want one credit", f.core.calls)
	}
}

func TestEgressPrepaidStripeRejectsUnverifiedSessions(t *testing.T) {
	for _, test := range []struct {
		name   string
		mutate func(*clients.StripeCheckoutDetails)
	}{
		{"unpaid", func(d *clients.StripeCheckoutDetails) { d.PaymentStatus = "unpaid" }},
		{"subscription-mode", func(d *clients.StripeCheckoutDetails) { d.Mode = "subscription" }},
		{"underpaid", func(d *clients.StripeCheckoutDetails) { d.AmountSubtotal = 999 }},
		{"wrong-currency", func(d *clients.StripeCheckoutDetails) { d.Currency = "eur" }},
		{"gbp-amount-in-usd", func(d *clients.StripeCheckoutDetails) { d.Currency = "usd" }},
		{"other-price", func(d *clients.StripeCheckoutDetails) { d.LineItems.Data[0].Price.ID = "price_gbp_1tb" }},
		{"two-units", func(d *clients.StripeCheckoutDetails) { d.LineItems.Data[0].Quantity = 2 }},
		{"forged-tenant", func(d *clients.StripeCheckoutDetails) { d.Metadata["tenant_id"] = "forged-tenant" }},
		{"other-pack", func(d *clients.StripeCheckoutDetails) { d.Metadata["egress_pack"] = "1tb" }},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newStripeFixture(t, stripeBilledTenant(), false)
			if _, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err != nil {
				t.Fatal(err)
			}
			f.stripe.session = paidStripePackSession(f.stripe.created[0].Nonce)
			test.mutate(&f.stripe.session)
			if err := f.service.ProcessStripeCheckout(context.Background(), "cs_pack_1"); err == nil {
				t.Fatal("unverified session credited")
			}
			if len(f.core.calls) != 0 {
				t.Fatalf("rejected session reached ledger: %v", f.core.calls)
			}
		})
	}
}

func TestEgressPrepaidStripeIgnoresSessionsWithoutPackBinding(t *testing.T) {
	f := newStripeFixture(t, stripeBilledTenant(), false)
	f.stripe.session = clients.StripeCheckoutDetails{ID: "cs_sub_1", Mode: "subscription", PaymentStatus: "paid", Metadata: map[string]string{"tenant_id": "owner-tenant"}}
	if err := f.service.ProcessStripeCheckout(context.Background(), "cs_sub_1"); !errors.Is(err, ErrNotEgressCheckout) {
		t.Fatalf("subscription session err=%v", err)
	}
	if len(f.core.calls) != 0 {
		t.Fatal("subscription session reached ledger")
	}
}

func TestEgressPrepaidStripeRejectsLemonSqueezyBinding(t *testing.T) {
	f := newStripeFixture(t, &entities.Tenant{ID: "owner-tenant"}, false)
	if _, err := f.service.Checkout(context.Background(), "owner-tenant", "100gb", ""); err != nil {
		t.Fatal(err)
	}
	f.stripe.session = paidStripePackSession(f.ls.custom["egress_checkout"])
	if err := f.service.ProcessStripeCheckout(context.Background(), "cs_pack_1"); err == nil {
		t.Fatal("Lemon Squeezy binding credited through Stripe")
	}
	if len(f.core.calls) != 0 {
		t.Fatal("cross-provider binding reached ledger")
	}
}

// paidPackFixture credits the 100gb pack (100 GB) on the Stripe session, ready for charge events.
func paidPackFixture(t *testing.T) stripeFixture {
	t.Helper()
	f := newStripeFixture(t, stripeBilledTenant(), false)
	if _, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err != nil {
		t.Fatal(err)
	}
	f.stripe.session = paidStripePackSession(f.stripe.created[0].Nonce)
	if err := f.service.ProcessStripeCheckout(context.Background(), "cs_pack_1"); err != nil {
		t.Fatal(err)
	}
	if got := f.core.available(); got != 100_000_000_000 {
		t.Fatalf("credited available = %d, want 100 GB", got)
	}
	return f
}

// Asserts that a full refund takes back the whole pack once, and a redelivered refund changes nothing.
func TestEgressPrepaidStripeFullRefundTakesWholePackOnce(t *testing.T) {
	f := paidPackFixture(t)
	for range 2 {
		if err := f.service.ProcessStripeCharge(context.Background(), "pi_1", 1000, 1000); err != nil {
			t.Fatal(err)
		}
	}
	if got := f.core.available(); got != 0 {
		t.Fatalf("available after full refund = %d, want 0", got)
	}
}

// Asserts that a partial refund takes back its share of the pack in proportion to amount_refunded / amount_captured.
func TestEgressPrepaidStripePartialRefundIsProRata(t *testing.T) {
	f := paidPackFixture(t)
	if err := f.service.ProcessStripeCharge(context.Background(), "pi_1", 1000, 400); err != nil {
		t.Fatal(err)
	}
	if got, want := f.core.available(), uint64(60_000_000_000); got != want {
		t.Fatalf("available after 40%% refund = %d, want %d", got, want)
	}
}

// Asserts that two partial refunds whose cumulative totals reach the captured amount take back the whole pack,
// and that redelivering either event does not subtract twice.
func TestEgressPrepaidStripeTwoPartialRefundsSumToFull(t *testing.T) {
	f := paidPackFixture(t)
	ctx := context.Background()
	if err := f.service.ProcessStripeCharge(ctx, "pi_1", 1000, 400); err != nil {
		t.Fatal(err)
	}
	if err := f.service.ProcessStripeCharge(ctx, "pi_1", 1000, 400); err != nil {
		t.Fatal(err)
	}
	if got, want := f.core.available(), uint64(60_000_000_000); got != want {
		t.Fatalf("redelivered first partial changed available: %d, want %d", got, want)
	}
	if err := f.service.ProcessStripeCharge(ctx, "pi_1", 1000, 1000); err != nil {
		t.Fatal(err)
	}
	if got := f.core.available(); got != 0 {
		t.Fatalf("available after cumulative 100%% refund = %d, want 0", got)
	}
}

// Asserts that a dispute takes back the rest of the pack while open, and a dispute won restores what it took:
// the share the customer kept after the earlier partial refund.
func TestEgressPrepaidStripeDisputeThenWonRestoresPack(t *testing.T) {
	f := paidPackFixture(t)
	ctx := context.Background()
	if err := f.service.ProcessStripeCharge(ctx, "pi_1", 1000, 400); err != nil {
		t.Fatal(err)
	}
	if err := f.service.ProcessStripeDisputeOpened(ctx, "pi_1", "dp_1"); err != nil {
		t.Fatal(err)
	}
	if got := f.core.available(); got != 0 {
		t.Fatalf("available while disputed = %d, want 0", got)
	}
	if err := f.service.ProcessStripeDisputeClosed(ctx, "pi_1", "dp_1", "won"); err != nil {
		t.Fatal(err)
	}
	if got, want := f.core.available(), uint64(60_000_000_000); got != want {
		t.Fatalf("available after dispute won = %d, want %d (the share kept after the partial refund)", got, want)
	}
}

// Asserts that a dispute lost keeps the whole pack taken back, and a closure redelivered after it is applied changes nothing.
func TestEgressPrepaidStripeDisputeLostKeepsPackTakenBack(t *testing.T) {
	f := paidPackFixture(t)
	ctx := context.Background()
	if err := f.service.ProcessStripeDisputeOpened(ctx, "pi_1", "dp_2"); err != nil {
		t.Fatal(err)
	}
	for range 2 {
		if err := f.service.ProcessStripeDisputeClosed(ctx, "pi_1", "dp_2", "lost"); err != nil {
			t.Fatal(err)
		}
	}
	if got := f.core.available(); got != 0 {
		t.Fatalf("available after dispute lost = %d, want 0", got)
	}
}

// Asserts that an unpaid completed session is not credited and is reported as pending, not as a failure.
func TestEgressPrepaidStripeUnpaidSessionIsPending(t *testing.T) {
	f := newStripeFixture(t, stripeBilledTenant(), false)
	if _, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err != nil {
		t.Fatal(err)
	}
	f.stripe.session = paidStripePackSession(f.stripe.created[0].Nonce)
	f.stripe.session.PaymentStatus = "unpaid"
	if err := f.service.ProcessStripeCheckout(context.Background(), "cs_pack_1"); !errors.Is(err, ErrPaymentPending) {
		t.Fatalf("unpaid session err=%v, want ErrPaymentPending", err)
	}
	if len(f.core.calls) != 0 {
		t.Fatal("unpaid session reached ledger")
	}
}

// Asserts that a failed tenant read refuses the purchase: the provider is unknown, so neither checkout may open.
func TestEgressPrepaidPackCheckoutFailsClosedWhenTenantReadFails(t *testing.T) {
	f := newStripeFixture(t, nil, true)
	result, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb")
	if err == nil {
		t.Fatalf("tenant read failure accepted checkout: %+v", result)
	}
	if f.ls.custom != nil || len(f.stripe.created) != 0 {
		t.Fatalf("tenant read failure opened checkout ls=%v stripe=%d", f.ls.custom, len(f.stripe.created))
	}
}

// Asserts that a Stripe-billed tenant is refused, not routed to Lemon Squeezy, when Stripe is not configured.
func TestEgressPrepaidStripeBilledTenantRefusedWithoutStripe(t *testing.T) {
	core := &countingCore{prepaidTestCore: &prepaidTestCore{values: map[string]any{}, credited: map[string]uint64{}, refunded: map[string]bool{}}}
	ls := &prepaidTestProvider{price: 1000}
	ls.order.StoreID = 5
	service, err := NewEgressPrepaid(core, ls, `{"100gb":"123"}`)
	if err != nil {
		t.Fatal(err)
	}
	service = service.WithTenantFinder(&stripeTenants{byID: map[string]*entities.Tenant{"owner-tenant": stripeBilledTenant()}})
	if _, err := service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err == nil {
		t.Fatal("Stripe-billed tenant checkout accepted without Stripe")
	}
	if ls.custom != nil {
		t.Fatalf("Stripe-billed tenant routed to Lemon Squeezy: %v", ls.custom)
	}
}

func TestEgressPrepaidStripeCheckoutRejectsUnverifiedPrice(t *testing.T) {
	f := newStripeFixture(t, stripeBilledTenant(), false)
	f.stripe.amounts = nil
	if _, err := f.service.PackCheckout(context.Background(), "owner-tenant", "100gb"); err == nil {
		t.Fatal("unverified Stripe price accepted")
	}
	if len(f.stripe.created) != 0 || len(f.core.values) != 0 {
		t.Fatal("rejected price created checkout or binding")
	}
}

func TestEgressPrepaidStripeConfigRejectsInvalidPriceMap(t *testing.T) {
	for _, raw := range []string{
		`{"100gb":"price_a","1tb":"price_a"}`,
		`{"10gb":"price_a"}`,
		`{"100gb":"not_a_price"}`,
		`not json`,
	} {
		service, err := NewEgressPrepaid(&countingCore{prepaidTestCore: &prepaidTestCore{}}, &prepaidTestProvider{}, "")
		if err != nil {
			t.Fatal(err)
		}
		if _, err := service.WithStripe(StripePackConfig{Tenants: &stripeTenants{}, Provider: &stripePackFake{}, PricesJSON: raw}); err == nil {
			t.Fatalf("accepted price map %s", raw)
		}
	}
}
