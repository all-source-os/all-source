package usecases

import (
	"context"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type stripePlanStub struct {
	sub             *clients.StripeSubscription
	currency, price string
}

func (s *stripePlanStub) Subscription(context.Context, string) (*clients.StripeSubscription, error) {
	return s.sub, nil
}
func (s *stripePlanStub) Price(_ context.Context, _, currency, _ string) (int64, error) {
	s.currency = currency
	return 9499, nil
}
func (s *stripePlanStub) ChangeSubscriptionPrice(_ context.Context, _, _, price string) error {
	s.price = price
	return nil
}

func TestStripePlanChangeKeepsSubscriptionCurrency(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	tenant := &entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now(), Metadata: map[string]interface{}{"subscription": &entities.SubscriptionMetadata{Status: "active", SubscriptionID: "sub_1", PaymentProvider: "stripe"}}}
	if err := repo.Save(tenant); err != nil {
		t.Fatal(err)
	}
	sub := &clients.StripeSubscription{ID: "sub_1", Currency: "eur", Metadata: map[string]string{"tenant_id": "tenant"}}
	sub.Items.Data = append(sub.Items.Data, struct {
		ID    string `json:"id"`
		Price struct {
			ID string `json:"id"`
		} `json:"price"`
	}{ID: "si_1"})
	provider := &stripePlanStub{sub: sub}
	uc := NewChangePlanUseCase(repo, nil, nil).WithStripe(provider, clients.VariantMap{"studio:monthly": "price_studio"})
	result, err := uc.Execute(context.Background(), ChangePlanRequest{TenantID: "tenant", Tier: "studio", BillingPeriod: "monthly"})
	if err != nil || result.Tier != "studio" || provider.currency != "eur" || provider.price != "price_studio" {
		t.Fatalf("result=%+v provider=%+v err=%v", result, provider, err)
	}
	sub.Metadata["tenant_id"] = "other"
	if _, err := uc.Execute(context.Background(), ChangePlanRequest{TenantID: "tenant", Tier: "studio"}); err == nil {
		t.Fatal("accepted another tenant's subscription")
	}
}
