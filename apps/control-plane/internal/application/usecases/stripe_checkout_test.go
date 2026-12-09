package usecases

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

const testCheckoutAttempt = "attempt-0000000001"

type stripeCheckoutStub struct {
	request          clients.StripeCheckoutRequest
	verifiedCurrency string
}

func (s *stripeCheckoutStub) Price(_ context.Context, _, currency, _ string) (int64, error) {
	s.verifiedCurrency = currency
	return 2299, nil
}
func (s *stripeCheckoutStub) Create(_ context.Context, req clients.StripeCheckoutRequest) (*clients.StripeCheckoutSession, error) {
	s.request = req
	return &clients.StripeCheckoutSession{ID: "cs_1", URL: "https://checkout.stripe.com/c/test"}, nil
}

func TestStripeCheckoutUsesVerifiedPriceAndBlocksActiveSubscription(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	tenant := &entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}
	if err := repo.Save(tenant); err != nil {
		t.Fatal(err)
	}
	provider := &stripeCheckoutStub{}
	uc := NewStripeCheckoutUseCase(repo, provider, clients.VariantMap{"indie:monthly": "price_1"}, "https://example.com/success", "https://example.com/cancel")
	result, err := uc.Execute(context.Background(), CheckoutRequest{TenantID: "tenant", Tier: "indie", Currency: "EUR"}, testCheckoutAttempt)
	if err != nil || result.Provider != "stripe" || provider.request.PriceID != "price_1" || provider.verifiedCurrency != "EUR" {
		t.Fatalf("result=%+v request=%+v err=%v", result, provider.request, err)
	}
	tenant.Metadata = map[string]interface{}{"subscription": &entities.SubscriptionMetadata{Status: "active", SubscriptionID: "sub_1"}}
	if err := repo.Update(tenant); err != nil {
		t.Fatal(err)
	}
	if _, err := uc.Execute(context.Background(), CheckoutRequest{TenantID: "tenant", Tier: "indie", Currency: "EUR"}, testCheckoutAttempt); !errors.Is(err, ErrActiveSubscription) {
		t.Fatalf("active subscription err=%v, want ErrActiveSubscription", err)
	}
}

// Asserts that retries of one checkout attempt reuse the provider key and a new attempt gets a fresh key.
func TestStripeCheckoutIdempotencyKeyScopedToAttempt(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatal(err)
	}
	provider := &stripeCheckoutStub{}
	prices := clients.VariantMap{"indie:monthly": "price_1"}
	uc := NewStripeCheckoutUseCase(repo, provider, prices, "https://example.com/success", "https://example.com/cancel")
	req := CheckoutRequest{TenantID: "tenant", Tier: "indie", Currency: "EUR", Email: "owner@example.com"}

	if _, err := uc.Execute(context.Background(), req, testCheckoutAttempt); err != nil {
		t.Fatal(err)
	}
	first := provider.request.IdempotencyKey
	if _, err := uc.Execute(context.Background(), req, testCheckoutAttempt); err != nil {
		t.Fatal(err)
	}
	if provider.request.IdempotencyKey != first {
		t.Fatal("retry of the same attempt produced a new idempotency key")
	}
	if _, err := uc.Execute(context.Background(), req, "attempt-0000000002"); err != nil {
		t.Fatal(err)
	}
	if provider.request.IdempotencyKey == first {
		t.Fatal("new attempt reused the idempotency key")
	}
}
