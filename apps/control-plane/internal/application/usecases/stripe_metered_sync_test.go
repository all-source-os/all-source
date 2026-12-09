package usecases

import (
	"context"
	"testing"

	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

const testStripeOveragePrice = "price_overage"

func TestStripeSyncAcceptsMeteredOverageItem(t *testing.T) {
	orders := map[string][]string{
		"licensed-first": {"price_indie_month", testStripeOveragePrice},
		"metered-first":  {testStripeOveragePrice, "price_indie_month"},
	}
	for name, prices := range orders {
		t.Run(name, func(t *testing.T) {
			repo := persistence.NewMemoryTenantRepository()
			seedBareTenant(t, repo, "tenant-o")
			reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
				"sub_o": stripeTestSubWithPrices(t, "sub_o", "active", "tenant-o", prices...),
			}}
			uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository()), stripeTestPrices).WithOveragePrice(testStripeOveragePrice)
			if err := uc.Sync(context.Background(), "sub_o"); err != nil {
				t.Fatalf("Sync: %v", err)
			}
			if got := storedStripeTier(t, repo, "tenant-o"); got != "indie" {
				t.Fatalf("tier = %q, want indie", got)
			}
		})
	}
}

func TestStripeSyncRejectsUnknownExtraItemWithoutWrite(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-x")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_x": stripeTestSubWithPrices(t, "sub_x", "active", "tenant-x", "price_indie_month", "price_unknown"),
	}}
	uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository()), stripeTestPrices).WithOveragePrice(testStripeOveragePrice)
	if err := uc.Sync(context.Background(), "sub_x"); err == nil {
		t.Fatal("Sync accepted an unknown extra item")
	}
	if _, ok := mustTenant(t, repo, "tenant-x").Metadata["subscription"]; ok {
		t.Fatal("unknown extra item wrote tenant metadata")
	}
}
