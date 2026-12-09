package billing

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type meterCall struct {
	eventName, customerID, identifier string
	value                             int64
}

type fakeMeter struct {
	calls  []meterCall
	failAt int // 1-based call number that fails; 0 never fails
	n      int
}

func (f *fakeMeter) ReportMeterEvent(_ context.Context, eventName, customerID, identifier string, value int64) error {
	f.n++
	if f.failAt == f.n {
		return errors.New("stripe unavailable")
	}
	f.calls = append(f.calls, meterCall{eventName, customerID, identifier, value})
	return nil
}

// seedStripeOverageTenant: quotas reset 2026-12-01, so the current period starts 2026-11-01.
func seedStripeOverageTenant(t *testing.T, repo *persistence.MemoryTenantRepository, overage entities.OverageMetadata) {
	t.Helper()
	if err := repo.Save(&entities.Tenant{
		ID:     "t1",
		Name:   "test-tenant",
		Status: entities.TenantStatusActive,
		Metadata: map[string]interface{}{
			"overage":      &overage,
			"quotas":       &entities.QuotaMetadata{EventsQuota: 10000, QueriesQuota: 5000, EventsUsed: 12000, QueriesUsed: 7000, ResetDate: "2026-12-01"},
			"subscription": &entities.SubscriptionMetadata{Tier: "indie", Status: "active", PaymentProvider: "stripe", CustomerID: "cus_1", SubscriptionID: "sub_1"},
		},
	}); err != nil {
		t.Fatalf("save tenant: %v", err)
	}
}

func newStripeReportUsage(repo *persistence.MemoryTenantRepository, meter *fakeMeter) *ReportUsageUseCase {
	return NewReportUsageUseCase(repo, persistence.NewMemoryAuditRepository(), nil, NewCalculateOverageUseCase(repo)).
		WithStripeMeter(meter, "overage_units")
}

func TestReportUsageStripeReportsEventsAndQueries(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedStripeOverageTenant(t, repo, entities.OverageMetadata{Enabled: true, StripeMeteredItemID: "si_metered"})
	meter := &fakeMeter{}

	result, err := newStripeReportUsage(repo, meter).Execute(context.Background(), "t1")
	if err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if result.EventsReported != 2000 || result.QueriesReported != 2000 {
		t.Fatalf("reported events=%d queries=%d, want 2000 and 2000", result.EventsReported, result.QueriesReported)
	}
	if len(meter.calls) != 2 {
		t.Fatalf("meter calls = %d, want 2", len(meter.calls))
	}
	for _, c := range meter.calls {
		if c.eventName != "overage_units" || c.customerID != "cus_1" || c.value != 2000 {
			t.Fatalf("meter call = %+v, want overage_units cus_1 value 2000", c)
		}
		if !strings.Contains(c.identifier, "2026-11-01") || !strings.Contains(c.identifier, "t1") {
			t.Fatalf("identifier %q does not carry tenant and period", c.identifier)
		}
	}
	if meter.calls[0].identifier == meter.calls[1].identifier {
		t.Fatal("events and queries share an identifier; Stripe would dedupe one away")
	}
	stored := extractOverage(mustStripeTenant(t, repo).Metadata)
	if stored.LastReportedEvents != 12000-10000 || stored.LastReportedQueries != 7000-5000 {
		t.Fatalf("stored last reported = %+v", stored)
	}
}

func TestReportUsageStripeRetryNeverReportsEventsTwice(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedStripeOverageTenant(t, repo, entities.OverageMetadata{Enabled: true, StripeMeteredItemID: "si_metered"})
	meter := &fakeMeter{failAt: 2}
	uc := newStripeReportUsage(repo, meter)

	if _, err := uc.Execute(context.Background(), "t1"); err == nil {
		t.Fatal("queries failure was not returned")
	}
	meter.failAt = 0
	if _, err := uc.Execute(context.Background(), "t1"); err != nil {
		t.Fatalf("retry: %v", err)
	}
	if len(meter.calls) != 2 {
		t.Fatalf("delivered meter calls = %d, want events once and queries once", len(meter.calls))
	}
	if meter.calls[0].value != 2000 || meter.calls[1].value != 2000 {
		t.Fatalf("values = %+v", meter.calls)
	}
	if !strings.Contains(meter.calls[1].identifier, "queries") {
		t.Fatalf("second delivered call is %q, want the queries metric", meter.calls[1].identifier)
	}
}

func TestReportUsageStripeNewPeriodStartsFromZero(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedStripeOverageTenant(t, repo, entities.OverageMetadata{
		Enabled:             true,
		StripeMeteredItemID: "si_metered",
		LastReportedEvents:  9000,
		LastReportedPeriod:  "2026-10-01T00:00:00Z",
	})
	meter := &fakeMeter{}

	result, err := newStripeReportUsage(repo, meter).Execute(context.Background(), "t1")
	if err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if result.EventsReported != 2000 {
		t.Fatalf("events reported = %d, want the full 2000 for the new period", result.EventsReported)
	}
}

func TestReportUsageStripeSkipsWithoutMeteredItem(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedStripeOverageTenant(t, repo, entities.OverageMetadata{Enabled: true})
	meter := &fakeMeter{}

	result, err := newStripeReportUsage(repo, meter).Execute(context.Background(), "t1")
	if err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if !result.Skipped || len(meter.calls) != 0 {
		t.Fatalf("skipped=%v calls=%d, want skipped with no meter events", result.Skipped, len(meter.calls))
	}
}

func TestReportUsageStripeSkipsWhenNotConfigured(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedStripeOverageTenant(t, repo, entities.OverageMetadata{Enabled: true, StripeMeteredItemID: "si_metered"})
	uc := NewReportUsageUseCase(repo, persistence.NewMemoryAuditRepository(), nil, NewCalculateOverageUseCase(repo))

	result, err := uc.Execute(context.Background(), "t1")
	if err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if !result.Skipped {
		t.Fatal("Stripe tenant reported with no meter configured")
	}
}

func TestReportUsageLemonSqueezyNilClientSkips(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{
		ID:     "t1",
		Name:   "test-tenant",
		Status: entities.TenantStatusActive,
		Metadata: map[string]interface{}{
			"overage":      &entities.OverageMetadata{Enabled: true},
			"quotas":       &entities.QuotaMetadata{EventsQuota: 10000, QueriesQuota: 5000, EventsUsed: 15000, QueriesUsed: 3000},
			"subscription": &entities.SubscriptionMetadata{Tier: "pro", SubscriptionItemID: "si_1"},
		},
	}); err != nil {
		t.Fatalf("save tenant: %v", err)
	}
	uc := NewReportUsageUseCase(repo, persistence.NewMemoryAuditRepository(), nil, NewCalculateOverageUseCase(repo))

	result, err := uc.Execute(context.Background(), "t1")
	if err != nil || !result.Skipped {
		t.Fatalf("result=%+v err=%v, want skipped", result, err)
	}
}

func mustStripeTenant(t *testing.T, repo *persistence.MemoryTenantRepository) *entities.Tenant {
	t.Helper()
	tenant, err := repo.FindByID("t1")
	if err != nil {
		t.Fatal(err)
	}
	return tenant
}
