package usecases

import (
	"context"
	"encoding/json"
	"fmt"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type stripeItemStub struct {
	stripePlanStub
	itemID string
}

func (s *stripeItemStub) ChangeSubscriptionPrice(_ context.Context, _, itemID, price string) error {
	s.itemID = itemID
	s.price = price
	return nil
}

// Item IDs are si_<id>_<index>; the assertions depend on that naming.
func stripeTestSubWithPrices(t *testing.T, id, status, tenantID string, prices ...string) *clients.StripeSubscription {
	t.Helper()
	data := make([]any, 0, len(prices))
	for i, p := range prices {
		data = append(data, map[string]any{"id": fmt.Sprintf("si_%s_%d", id, i), "price": map[string]any{"id": p}})
	}
	raw, err := json.Marshal(map[string]any{
		"id":       id,
		"status":   status,
		"customer": "cus_" + id,
		"currency": "eur",
		"metadata": map[string]string{"tenant_id": tenantID},
		"items":    map[string]any{"data": data},
	})
	if err != nil {
		t.Fatal(err)
	}
	var sub clients.StripeSubscription
	if err := json.Unmarshal(raw, &sub); err != nil {
		t.Fatal(err)
	}
	return &sub
}

func TestStripePlanChangeSwapsLicensedItemNotFirstItem(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	tenant := &entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now(), Metadata: map[string]interface{}{"subscription": &entities.SubscriptionMetadata{Status: "active", SubscriptionID: "sub_1", Tier: "indie", PaymentProvider: "stripe"}}}
	if err := repo.Save(tenant); err != nil {
		t.Fatal(err)
	}
	sub := stripeTestSubWithPrices(t, "sub_1", "active", "tenant", "price_overage", "price_indie_month")
	provider := &stripeItemStub{stripePlanStub: stripePlanStub{sub: sub}}
	update := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	uc := NewChangePlanUseCase(repo, nil, update).WithStripe(provider, clients.VariantMap{"indie:monthly": "price_indie_month", "studio:monthly": "price_studio"})

	if _, err := uc.Execute(context.Background(), ChangePlanRequest{TenantID: "tenant", Tier: "studio", BillingPeriod: "monthly"}); err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if provider.itemID != "si_sub_1_1" {
		t.Fatalf("swapped item = %q, want the licensed item si_sub_1_1", provider.itemID)
	}
	if provider.price != "price_studio" {
		t.Fatalf("price = %q, want price_studio", provider.price)
	}
}
