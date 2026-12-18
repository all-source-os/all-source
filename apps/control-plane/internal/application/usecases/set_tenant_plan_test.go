package usecases

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type recordingPlanLedger struct {
	commands []map[string]any
	err      error
}

func (l *recordingPlanLedger) ChangeEgress(_ context.Context, _ string, command map[string]any) error {
	l.commands = append(l.commands, command)
	return l.err
}

func planSetup(t *testing.T, ledger TenantPlanLedger) (*SetTenantPlanUseCase, *persistence.MemoryTenantRepository) {
	t.Helper()
	repo := persistence.NewMemoryTenantRepository()
	audit := persistence.NewMemoryAuditRepository()
	if err := repo.Save(&entities.Tenant{ID: "rpd", Name: "rpd", Status: entities.TenantStatusActive,
		CreatedAt: time.Now(), UpdatedAt: time.Now(), Metadata: map[string]any{}}); err != nil {
		t.Fatal(err)
	}
	return NewSetTenantPlanUseCase(repo, audit, NewUpdateSubscriptionMetadataUseCase(repo, audit), ledger), repo
}

func bytesPtr(n uint64) *uint64 { return &n }

func TestSetTenantPlanRefusesWhatCoreCannotFund(t *testing.T) {
	uc, _ := planSetup(t, &recordingPlanLedger{})
	for name, req := range map[string]SetTenantPlanRequest{
		"unknown tier":                {Tier: "gold", Status: "active"},
		"retired tier":                {Tier: "pro", Status: "active"},
		"unknown status":              {Tier: "indie", Status: "paused"},
		"enterprise without bytes":    {Tier: "enterprise", Status: "active"},
		"canceled paid without bytes": {Tier: "studio", Status: "canceled"},
		"over Core's limit":           {Tier: "enterprise", Status: "active", EgressIncludedBytes: bytesPtr(MaxConfiguredEgressBytes + 1)},
	} {
		if _, err := uc.Execute(t.Context(), "rpd", req); !errors.Is(err, domain.ErrInvalidInput) {
			t.Errorf("%s: err = %v, want ErrInvalidInput", name, err)
		}
	}
	if _, err := uc.Execute(t.Context(), "missing", SetTenantPlanRequest{Tier: "free", Status: "active"}); !errors.Is(err, domain.ErrTenantNotFound) {
		t.Errorf("missing tenant: err = %v", err)
	}
}

func TestSetTenantPlanWritesSubscriptionThenConfiguresEgress(t *testing.T) {
	ledger := &recordingPlanLedger{}
	uc, repo := planSetup(t, ledger)
	result, err := uc.Execute(t.Context(), "rpd", SetTenantPlanRequest{
		Tier: "enterprise", Status: "active", EgressIncludedBytes: bytesPtr(100_000_000_000), Actor: "operator:op-1",
	})
	if err != nil || !result.EgressConfigured || result.EgressError != nil {
		t.Fatalf("result %+v err %v", result, err)
	}
	if len(ledger.commands) != 1 || ledger.commands[0]["operation"] != "configure" || ledger.commands[0]["included_bytes"] != uint64(100_000_000_000) {
		t.Fatalf("ledger commands %v", ledger.commands)
	}
	tenant, err := repo.FindByID("rpd")
	if err != nil {
		t.Fatal(err)
	}
	sub := extractSubscriptionForHealth(tenant.Metadata)
	if sub.Tier != "enterprise" || sub.Status != "active" || sub.PaymentProvider != "comp" {
		t.Fatalf("subscription %+v", sub)
	}
	quotas := extractQuotas(tenant.Metadata)
	if quotas.EventsQuota != entities.QuotasForTier("enterprise").EventsQuota {
		t.Fatalf("quotas did not follow the tier: %+v", quotas)
	}
}

func TestSetTenantPlanReportsEgressFailureAfterSubscription(t *testing.T) {
	uc, repo := planSetup(t, &recordingPlanLedger{err: errors.New("core 403")})
	result, err := uc.Execute(t.Context(), "rpd", SetTenantPlanRequest{Tier: "enterprise", Status: "active", EgressIncludedBytes: bytesPtr(1)})
	if err != nil || result.EgressConfigured || result.EgressError == nil {
		t.Fatalf("result %+v err %v", result, err)
	}
	tenant, _ := repo.FindByID("rpd") //nolint:errcheck
	if extractSubscriptionForHealth(tenant.Metadata).Tier != "enterprise" {
		t.Fatal("subscription should be written before the configure")
	}

	noLedger, _ := planSetup(t, nil)
	result, err = noLedger.Execute(t.Context(), "rpd", SetTenantPlanRequest{Tier: "enterprise", Status: "active", EgressIncludedBytes: bytesPtr(1)})
	if err != nil || !errors.Is(result.EgressError, ErrEgressLedgerUnavailable) {
		t.Fatalf("nil ledger: result %+v err %v", result, err)
	}
}

func TestSetTenantPlanFundedTierNeedsNoConfigure(t *testing.T) {
	ledger := &recordingPlanLedger{}
	uc, _ := planSetup(t, ledger)
	result, err := uc.Execute(t.Context(), "rpd", SetTenantPlanRequest{Tier: "studio", Status: "active"})
	if err != nil || result.EgressConfigured || len(ledger.commands) != 0 {
		t.Fatalf("result %+v err %v commands %v", result, err, ledger.commands)
	}
}
