package usecases

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

var stripeTestPrices = clients.VariantMap{
	"indie:month":  "price_indie_month",
	"studio:month": "price_studio_month",
}

// stubStripeReader serves subscriptions from memory; unknown ids and err fail the read.
type stubStripeReader struct {
	subs map[string]*clients.StripeSubscription
	err  error
}

func (s *stubStripeReader) Subscription(_ context.Context, id string) (*clients.StripeSubscription, error) {
	if s.err != nil {
		return nil, s.err
	}
	sub, ok := s.subs[id]
	if !ok {
		return nil, fmt.Errorf("Stripe subscription returned status 404")
	}
	return sub, nil
}

// stubStripeWriter mirrors Stripe: a metadata write is visible to the next read.
type stubStripeWriter struct {
	reader *stubStripeReader
	calls  int
	err    error
}

func (w *stubStripeWriter) SetSubscriptionTenant(_ context.Context, subID, tenantID string) error {
	w.calls++
	if w.err != nil {
		return w.err
	}
	w.reader.subs[subID].Metadata["tenant_id"] = tenantID
	return nil
}

func stripeTestSub(t *testing.T, id, status, tenantID, priceID string) *clients.StripeSubscription {
	t.Helper()
	meta := map[string]string{}
	if tenantID != "" {
		meta["tenant_id"] = tenantID
	}
	raw, err := json.Marshal(map[string]any{
		"id":       id,
		"status":   status,
		"customer": "cus_" + id,
		"metadata": meta,
		"items": map[string]any{"data": []any{
			map[string]any{"id": "si_" + id, "price": map[string]any{"id": priceID}},
		}},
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

func seedBareTenant(t *testing.T, repo *persistence.MemoryTenantRepository, id string) {
	t.Helper()
	if err := repo.Save(&entities.Tenant{ID: id, Name: id, Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatalf("seed tenant: %v", err)
	}
}

func storedStripeTier(t *testing.T, repo *persistence.MemoryTenantRepository, tenantID string) string {
	t.Helper()
	tenant, err := repo.FindByID(tenantID)
	if err != nil {
		t.Fatal(err)
	}
	sub, ok := tenant.Metadata["subscription"].(*entities.SubscriptionMetadata)
	if !ok {
		t.Fatalf("tenant %s has no subscription metadata: %+v", tenantID, tenant.Metadata)
	}
	return sub.Tier
}

func TestStripeSyncEffectiveTierPerStatus(t *testing.T) {
	cases := []struct {
		status   string
		wantTier string
	}{
		{"active", "indie"},
		{"trialing", "indie"},
		{"past_due", "indie"},
		{"unpaid", "free"},
		{"incomplete", "free"},
		{"incomplete_expired", "free"},
		{"canceled", "free"},
		{"paused", "free"},
	}
	for _, tc := range cases {
		t.Run(tc.status, func(t *testing.T) {
			repo := persistence.NewMemoryTenantRepository()
			seedBareTenant(t, repo, "tenant-s")
			reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
				"sub_s": stripeTestSub(t, "sub_s", tc.status, "tenant-s", "price_indie_month"),
			}}
			uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository()), stripeTestPrices)
			if err := uc.Sync(context.Background(), "sub_s"); err != nil {
				t.Fatalf("Sync: %v", err)
			}
			if got := storedStripeTier(t, repo, "tenant-s"); got != tc.wantTier {
				t.Fatalf("tier = %q, want %q", got, tc.wantTier)
			}
		})
	}
}

func TestStripeSyncRejectsUnmappedSubscriptionWithoutWrite(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-u")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_u": stripeTestSub(t, "sub_u", "active", "", "price_indie_month"),
	}}
	uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository()), stripeTestPrices)
	err := uc.Sync(context.Background(), "sub_u")
	if !errors.Is(err, ErrStripeSubscriptionUnmapped) {
		t.Fatalf("err = %v, want ErrStripeSubscriptionUnmapped", err)
	}
	if _, ok := mustTenant(t, repo, "tenant-u").Metadata["subscription"]; ok {
		t.Fatal("unmapped subscription wrote tenant metadata")
	}
}

func TestStripeSyncRejectsUnconfiguredPriceWithoutWrite(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-p")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_p": stripeTestSub(t, "sub_p", "active", "tenant-p", "price_retired"),
	}}
	uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository()), stripeTestPrices)
	if err := uc.Sync(context.Background(), "sub_p"); err == nil {
		t.Fatal("Sync accepted an unconfigured price")
	}
	if _, ok := mustTenant(t, repo, "tenant-p").Metadata["subscription"]; ok {
		t.Fatal("unconfigured price wrote tenant metadata")
	}
}

func TestStripeReconcileWritesOnlyOnChange(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	auditRepo := persistence.NewMemoryAuditRepository()
	seedBareTenant(t, repo, "tenant-r")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_r": stripeTestSub(t, "sub_r", "active", "tenant-r", "price_indie_month"),
	}}
	uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, auditRepo), stripeTestPrices)
	ctx := context.Background()

	tier, changed, err := uc.Reconcile(ctx, "sub_r", "tenant-r")
	if err != nil || !changed || tier != "indie" {
		t.Fatalf("first reconcile: tier=%q changed=%v err=%v, want indie changed", tier, changed, err)
	}
	auditAfterFirst := mustAudit(t, auditRepo, "tenant-r")
	if auditAfterFirst == 0 {
		t.Fatal("first reconcile wrote no audit row")
	}

	tier, changed, err = uc.Reconcile(ctx, "sub_r", "tenant-r")
	if err != nil || changed || tier != "indie" {
		t.Fatalf("unchanged reconcile: tier=%q changed=%v err=%v, want indie unchanged", tier, changed, err)
	}
	if got := mustAudit(t, auditRepo, "tenant-r"); got != auditAfterFirst {
		t.Fatalf("unchanged reconcile wrote audit rows: %d -> %d", auditAfterFirst, got)
	}

	reader.subs["sub_r"] = stripeTestSub(t, "sub_r", "canceled", "tenant-r", "price_indie_month")
	tier, changed, err = uc.Reconcile(ctx, "sub_r", "tenant-r")
	if err != nil || !changed || tier != "free" {
		t.Fatalf("cancel reconcile: tier=%q changed=%v err=%v, want free changed", tier, changed, err)
	}
}

// Asserts that a subscription whose metadata names another tenant is not written into the tenant being reconciled.
func TestStripeReconcileRefusesTenantMismatch(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	auditRepo := persistence.NewMemoryAuditRepository()
	seedBareTenant(t, repo, "tenant-m")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_m": stripeTestSub(t, "sub_m", "active", "tenant-other", "price_indie_month"),
	}}
	uc := NewStripeSubscriptionUseCase(reader, NewUpdateSubscriptionMetadataUseCase(repo, auditRepo), stripeTestPrices)
	_, changed, err := uc.Reconcile(context.Background(), "sub_m", "tenant-m")
	if !errors.Is(err, ErrStripeTenantMismatch) || changed {
		t.Fatalf("err=%v changed=%v, want ErrStripeTenantMismatch unchanged", err, changed)
	}
	if _, ok := mustTenant(t, repo, "tenant-m").Metadata["subscription"]; ok {
		t.Fatal("mismatched subscription wrote into the expected tenant")
	}
}

func TestStripeReconcilePropagatesReadError(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-e")
	boom := errors.New("stripe unavailable")
	uc := NewStripeSubscriptionUseCase(&stubStripeReader{err: boom}, NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository()), stripeTestPrices)
	if _, _, err := uc.Reconcile(context.Background(), "sub_e", "tenant-e"); !errors.Is(err, boom) {
		t.Fatalf("err = %v, want %v", err, boom)
	}
	if _, ok := mustTenant(t, repo, "tenant-e").Metadata["subscription"]; ok {
		t.Fatal("read failure wrote tenant metadata")
	}
}

func TestStripeSubscriptionLinkAttachesUnmappedSubscription(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-l")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_l": stripeTestSub(t, "sub_l", "active", "", "price_studio_month"),
	}}
	writer := &stubStripeWriter{reader: reader}
	update := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	sync := NewStripeSubscriptionUseCase(reader, update, stripeTestPrices)
	link := NewStripeSubscriptionLinkUseCase(reader, writer, repo, sync, persistence.NewMemoryAuditRepository())

	if err := link.Execute(context.Background(), "sub_l", "tenant-l", "admin-1"); err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if writer.calls != 1 {
		t.Fatalf("metadata writes = %d, want 1", writer.calls)
	}
	if got := storedStripeTier(t, repo, "tenant-l"); got != "studio" {
		t.Fatalf("tier after link = %q, want studio", got)
	}
}

// stripeReadOnceThenFail serves the first read, then fails every later read, so the link's sync fails after the write.
type stripeReadOnceThenFail struct {
	*stubStripeReader
	reads int
}

func (r *stripeReadOnceThenFail) Subscription(ctx context.Context, id string) (*clients.StripeSubscription, error) {
	r.reads++
	if r.reads > 1 {
		return nil, errors.New("stripe unavailable")
	}
	return r.stubStripeReader.Subscription(ctx, id)
}

// Asserts that a link whose sync fails after the Stripe write is tracked on the tenant so reconciliation finds it.
func TestStripeSubscriptionLinkTracksSubscriptionWhenSyncFails(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-t")
	base := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_t": stripeTestSub(t, "sub_t", "past_due", "", "price_studio_month"),
	}}
	reader := &stripeReadOnceThenFail{stubStripeReader: base}
	writer := &stubStripeWriter{reader: base}
	update := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	link := NewStripeSubscriptionLinkUseCase(reader, writer, repo, NewStripeSubscriptionUseCase(reader, update, stripeTestPrices), persistence.NewMemoryAuditRepository())

	err := link.Execute(context.Background(), "sub_t", "tenant-t", "admin-1")
	if !errors.Is(err, ErrStripeLinkWrittenSyncPending) || errors.Is(err, ErrStripeLinkWrittenUntracked) {
		t.Fatalf("err=%v, want ErrStripeLinkWrittenSyncPending", err)
	}
	if writer.calls != 1 {
		t.Fatalf("metadata writes = %d, want 1", writer.calls)
	}
	ref, ok := extractSubscriptionsMap(mustTenant(t, repo, "tenant-t").Metadata)["sub_t"]
	if !ok {
		t.Fatal("linked subscription not tracked on the tenant; reconcile cannot find it")
	}
	if ref.PaymentProvider != providerStripe || ref.Status != "past_due" || ref.Tier != "studio" || ref.BillingPeriod != "month" {
		t.Fatalf("tracked ref = %+v", ref)
	}
}

// Asserts that a link whose price has no tier mapping reports untracked rather than pending, since reconcile cannot recover it.
func TestStripeSubscriptionLinkReportsUntrackedWhenPriceUnmapped(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-u")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_u": stripeTestSub(t, "sub_u", "active", "", "price_unknown"),
	}}
	writer := &stubStripeWriter{reader: reader}
	update := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	link := NewStripeSubscriptionLinkUseCase(reader, writer, repo, NewStripeSubscriptionUseCase(reader, update, stripeTestPrices), persistence.NewMemoryAuditRepository())

	err := link.Execute(context.Background(), "sub_u", "tenant-u", "admin-1")
	if !errors.Is(err, ErrStripeLinkWrittenUntracked) {
		t.Fatalf("err=%v, want ErrStripeLinkWrittenUntracked", err)
	}
	if len(extractSubscriptionsMap(mustTenant(t, repo, "tenant-u").Metadata)) != 0 {
		t.Fatal("unmapped subscription tracked on the tenant")
	}
}

func TestStripeSubscriptionLinkRefusesOtherTenantAndMissingTenant(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedBareTenant(t, repo, "tenant-m")
	reader := &stubStripeReader{subs: map[string]*clients.StripeSubscription{
		"sub_m": stripeTestSub(t, "sub_m", "active", "tenant-other", "price_indie_month"),
	}}
	writer := &stubStripeWriter{reader: reader}
	update := NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	link := NewStripeSubscriptionLinkUseCase(reader, writer, repo, NewStripeSubscriptionUseCase(reader, update, stripeTestPrices), persistence.NewMemoryAuditRepository())

	if err := link.Execute(context.Background(), "sub_m", "tenant-m", "admin-1"); !errors.Is(err, ErrStripeSubscriptionLinkConflict) {
		t.Fatalf("conflict err = %v, want ErrStripeSubscriptionLinkConflict", err)
	}
	if err := link.Execute(context.Background(), "sub_m", "tenant-missing", "admin-1"); err == nil {
		t.Fatal("linked to a tenant that does not exist")
	}
	if writer.calls != 0 {
		t.Fatalf("metadata writes = %d, want 0", writer.calls)
	}
}

func mustTenant(t *testing.T, repo *persistence.MemoryTenantRepository, id string) *entities.Tenant {
	t.Helper()
	tenant, err := repo.FindByID(id)
	if err != nil {
		t.Fatal(err)
	}
	return tenant
}

func mustAudit(t *testing.T, repo *persistence.MemoryAuditRepository, tenantID string) int {
	t.Helper()
	events, err := repo.FindByTenant(tenantID, 1000)
	if err != nil {
		t.Fatal(err)
	}
	return len(events)
}
