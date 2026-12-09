package usecases

import (
	"context"
	"errors"
	"testing"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

func TestSyncSubscriptionsStripeErrorDoesNotAbortLSDrift(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	updateSubUC := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	seedTenant(t, repo, "tenant-mixed", map[string]entities.SubscriptionRef{
		"sub-stripe": {Tier: "indie", Status: "active", PaymentProvider: "stripe"},
		"sub-ls":     {Tier: "indie", Status: "active", PaymentProvider: providerLemonSqueezy},
	})
	stripe := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub-stripe": stripeTestSub(t, "sub-stripe", "active", "", "price_indie_month"),
	}}
	ls := &mockLSClient{subs: map[string]*clients.SubscriptionResponse{
		"sub-ls": {ID: "sub-ls", Status: "active", VariantID: 9001},
	}}
	uc := NewSyncSubscriptionsUseCase(repo, ls, updateSubUC, VariantTierMap{"9001": "studio"}).
		WithStripe(NewStripeSubscriptionUseCase(stripe, updateSubUC, stripeTestPrices))

	res, err := uc.Execute(context.Background(), "tenant-mixed")
	if !errors.Is(err, ErrStripeSubscriptionUnmapped) {
		t.Fatalf("err = %v, want ErrStripeSubscriptionUnmapped", err)
	}
	if res == nil || !errors.Is(res.Error, ErrStripeSubscriptionUnmapped) {
		t.Fatalf("result error = %+v, want unmapped", res)
	}
	if !res.Changed {
		t.Fatalf("LS drift not reported as changed: %+v", res)
	}
	tenant := mustTenant(t, repo, "tenant-mixed")
	if got := extractSubscriptionsMap(tenant.Metadata)["sub-ls"].Tier; got != "studio" {
		t.Fatalf("LS sub tier = %q, want studio", got)
	}
}

func TestSyncSubscriptionsStripeDriftIsReportedOnce(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	updateSubUC := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	seedTenant(t, repo, "tenant-drift", map[string]entities.SubscriptionRef{
		"sub-drift": {Tier: "indie", Status: "active", PaymentProvider: "stripe"},
	})
	stripe := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub-drift": stripeTestSub(t, "sub-drift", "canceled", "tenant-drift", "price_indie_month"),
	}}
	uc := NewSyncSubscriptionsUseCase(repo, nil, updateSubUC, nil).
		WithStripe(NewStripeSubscriptionUseCase(stripe, updateSubUC, stripeTestPrices))
	ctx := context.Background()

	first := uc.ExecuteAll(ctx)
	if len(first) != 1 || !first[0].Changed || first[0].TenantID != "tenant-drift" {
		t.Fatalf("first ExecuteAll = %+v, want one changed result for tenant-drift", first)
	}
	if second := uc.ExecuteAll(ctx); len(second) != 0 {
		t.Fatalf("second ExecuteAll = %+v, want no changes", second)
	}
}
