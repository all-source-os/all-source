package usecases

import (
	"bytes"
	"context"
	"errors"
	"log"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type fakeStripeOverage struct {
	addedSub, addedPrice string
	addErr               error
	addCalls             int
	removedItem          string
	removeErr            error
	removeCalls          int
}

func (f *fakeStripeOverage) AddSubscriptionItem(_ context.Context, subID, priceID string) (string, error) {
	f.addCalls++
	f.addedSub, f.addedPrice = subID, priceID
	if f.addErr != nil {
		return "", f.addErr
	}
	return "si_metered", nil
}

func (f *fakeStripeOverage) RemoveSubscriptionItem(_ context.Context, itemID string) error {
	f.removeCalls++
	f.removedItem = itemID
	return f.removeErr
}

func seedOverageTenant(t *testing.T, repo *persistence.MemoryTenantRepository, provider string, overage entities.OverageMetadata) {
	t.Helper()
	sub := &entities.SubscriptionMetadata{Status: "active", Tier: "indie", SubscriptionID: "sub_1", CustomerID: "cus_1", PaymentProvider: provider}
	if err := repo.Save(&entities.Tenant{
		ID: "tenant-o", Name: "tenant-o", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now(),
		Metadata: map[string]interface{}{"subscription": sub, "overage": &overage},
	}); err != nil {
		t.Fatalf("seed tenant: %v", err)
	}
}

func overageStored(t *testing.T, repo *persistence.MemoryTenantRepository) entities.OverageMetadata {
	t.Helper()
	return extractOverage(mustTenant(t, repo, "tenant-o").Metadata)
}

func TestSetOverageEnableAddsStripeMeteredItem(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerStripe, entities.OverageMetadata{})
	stripe := &fakeStripeOverage{}
	uc := NewSetOverageEnabledUseCase(repo, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "price_overage")

	if _, err := uc.Execute(context.Background(), "tenant-o", true); err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if stripe.addedSub != "sub_1" || stripe.addedPrice != "price_overage" {
		t.Fatalf("added item for sub=%q price=%q, want sub_1 price_overage", stripe.addedSub, stripe.addedPrice)
	}
	got := overageStored(t, repo)
	if !got.Enabled || got.StripeMeteredItemID != "si_metered" {
		t.Fatalf("stored overage = %+v, want enabled with si_metered", got)
	}
}

func TestSetOverageEnableStripeFailureLeavesOverageOff(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerStripe, entities.OverageMetadata{})
	stripe := &fakeStripeOverage{addErr: errors.New("stripe down")}
	uc := NewSetOverageEnabledUseCase(repo, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "price_overage")

	if _, err := uc.Execute(context.Background(), "tenant-o", true); err == nil {
		t.Fatal("enable succeeded though the metered item was not added")
	}
	if got := overageStored(t, repo); got.Enabled || got.StripeMeteredItemID != "" {
		t.Fatalf("stored overage = %+v, want unchanged", got)
	}
}

func TestSetOverageEnableStripeWithoutOveragePriceRefused(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerStripe, entities.OverageMetadata{})
	stripe := &fakeStripeOverage{}
	uc := NewSetOverageEnabledUseCase(repo, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "")

	if _, err := uc.Execute(context.Background(), "tenant-o", true); err == nil {
		t.Fatal("enable accepted a Stripe tenant with no overage price configured")
	}
	if stripe.addCalls != 0 || overageStored(t, repo).Enabled {
		t.Fatal("refused enable still called Stripe or flipped the flag")
	}
}

func TestSetOverageDisableRemovesStripeMeteredItem(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerStripe, entities.OverageMetadata{Enabled: true, StripeMeteredItemID: "si_metered"})
	stripe := &fakeStripeOverage{}
	uc := NewSetOverageEnabledUseCase(repo, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "price_overage")

	if _, err := uc.Execute(context.Background(), "tenant-o", false); err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if stripe.removedItem != "si_metered" {
		t.Fatalf("removed item = %q, want si_metered", stripe.removedItem)
	}
	if got := overageStored(t, repo); got.Enabled || got.StripeMeteredItemID != "" {
		t.Fatalf("stored overage = %+v, want disabled with no item id", got)
	}
}

// updateFailsOnce rejects the first tenant Update, as a transient store error would.
type updateFailsOnce struct {
	*persistence.MemoryTenantRepository
	failed bool
}

// FindByID hands out a copy so a failed Update cannot leak the in-place metadata edits made before it.
func (r *updateFailsOnce) FindByID(id string) (*entities.Tenant, error) {
	tenant, err := r.MemoryTenantRepository.FindByID(id)
	if err != nil {
		return nil, err
	}
	cp := *tenant
	cp.Metadata = make(map[string]interface{}, len(tenant.Metadata))
	for k, v := range tenant.Metadata {
		cp.Metadata[k] = v
	}
	return &cp, nil
}

func (r *updateFailsOnce) Update(tenant *entities.Tenant) error {
	if !r.failed {
		r.failed = true
		return errors.New("store unavailable")
	}
	return r.MemoryTenantRepository.Update(tenant)
}

// Asserts that a disable whose local Update failed can be retried: the retry reaches a Stripe item that is already gone
// and still clears the stored item id.
func TestSetOverageDisableRetryAfterFailedUpdate(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerStripe, entities.OverageMetadata{Enabled: true, StripeMeteredItemID: "si_metered"})
	stripe := &fakeStripeOverage{}
	store := &updateFailsOnce{MemoryTenantRepository: repo}
	uc := NewSetOverageEnabledUseCase(store, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "price_overage")

	if _, err := uc.Execute(context.Background(), "tenant-o", false); err == nil {
		t.Fatal("disable reported success though the update failed")
	}
	if got := overageStored(t, repo); !got.Enabled || got.StripeMeteredItemID != "si_metered" {
		t.Fatalf("stored overage after failed update = %+v, want unchanged", got)
	}
	if _, err := uc.Execute(context.Background(), "tenant-o", false); err != nil {
		t.Fatalf("retry: %v", err)
	}
	if stripe.removeCalls != 2 {
		t.Fatalf("remove calls = %d, want 2", stripe.removeCalls)
	}
	if got := overageStored(t, repo); got.Enabled || got.StripeMeteredItemID != "" {
		t.Fatalf("stored overage after retry = %+v, want disabled with no item id", got)
	}
}

// Asserts that a failed rollback of an added metered item is logged with the item id, not discarded.
func TestSetOverageEnableLogsFailedRollback(t *testing.T) {
	var logs bytes.Buffer
	log.SetOutput(&logs)
	defer log.SetOutput(os.Stderr)

	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerStripe, entities.OverageMetadata{})
	stripe := &fakeStripeOverage{removeErr: errors.New("stripe down")}
	store := &updateFailsOnce{MemoryTenantRepository: repo}
	uc := NewSetOverageEnabledUseCase(store, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "price_overage")

	if _, err := uc.Execute(context.Background(), "tenant-o", true); err == nil {
		t.Fatal("enable reported success though the update failed")
	}
	if stripe.removeCalls != 1 || stripe.removedItem != "si_metered" {
		t.Fatalf("rollback removed=%q calls=%d, want si_metered once", stripe.removedItem, stripe.removeCalls)
	}
	if !strings.Contains(logs.String(), "si_metered") || !strings.Contains(logs.String(), "rollback") {
		t.Fatalf("failed rollback not logged: %q", logs.String())
	}
}

func TestSetOverageEnableLemonSqueezyTenantSkipsStripe(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedOverageTenant(t, repo, providerLemonSqueezy, entities.OverageMetadata{})
	stripe := &fakeStripeOverage{}
	uc := NewSetOverageEnabledUseCase(repo, persistence.NewMemoryAuditRepository()).WithStripeOverage(stripe, "price_overage")

	if _, err := uc.Execute(context.Background(), "tenant-o", true); err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if stripe.addCalls != 0 || !overageStored(t, repo).Enabled {
		t.Fatal("lemonsqueezy enable called Stripe or did not set the flag")
	}
}
