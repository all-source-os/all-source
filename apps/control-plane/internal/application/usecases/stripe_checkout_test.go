package usecases

import (
	"context"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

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
	result, err := uc.Execute(context.Background(), CheckoutRequest{TenantID: "tenant", Tier: "indie", Currency: "EUR"}, "test-attempt-0001")
	if err != nil || result.Provider != "stripe" || provider.request.PriceID != "price_1" || provider.verifiedCurrency != "EUR" {
		t.Fatalf("result=%+v request=%+v err=%v", result, provider.request, err)
	}
	tenant.Metadata = map[string]interface{}{"subscription": &entities.SubscriptionMetadata{Status: "active", SubscriptionID: "sub_1"}}
	if err := repo.Update(tenant); err != nil {
		t.Fatal(err)
	}
	if _, err := uc.Execute(context.Background(), CheckoutRequest{TenantID: "tenant", Tier: "indie", Currency: "EUR"}, "test-attempt-0002"); err == nil {
		t.Fatal("active subscription accepted")
	}
}
