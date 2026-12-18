package usecases

import (
	"context"
	"errors"
	"fmt"

	"github.com/allsource/control-plane/internal/application/dto"
	"github.com/allsource/control-plane/internal/domain"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
)

// MaxConfiguredEgressBytes is the largest allowance Core's egress ledger accepts
// in a configure command.
const MaxConfiguredEgressBytes uint64 = 100_000_000_000_000

// ErrEgressLedgerUnavailable means the plan was written but no Core egress
// ledger was wired to configure the allowance.
var ErrEgressLedgerUnavailable = errors.New("core egress ledger unavailable")

// TenantPlanLedger is the Core egress surface the plan route configures.
type TenantPlanLedger interface {
	ChangeEgress(context.Context, string, map[string]any) error
}

var operatorPlanTiers = map[string]bool{
	string(entities.TierFree):       true,
	string(entities.TierIndie):      true,
	string(entities.TierStudio):     true,
	string(entities.TierScale):      true,
	string(entities.TierEnterprise): true,
}

const (
	planStatusActive   = "active"
	planStatusTrialing = "trialing"
)

var operatorPlanStatuses = map[string]bool{
	planStatusActive: true, planStatusTrialing: true, statusPastDue: true, "canceled": true, "expired": true,
}

// corePlanGB mirrors Core's included_egress_bytes (apps/core/src/domain/entities/egress.rs).
var corePlanGB = map[string]uint64{
	string(entities.TierFree): 1, TrialTierName: 1,
	string(entities.TierIndie): 25, string(entities.TierPro): 25, "professional": 25,
	string(entities.TierStarter): 25, "developer": 25,
	string(entities.TierStudio): 150, string(entities.TierGrowth): 150, string(entities.TierTeam): 150,
	string(entities.TierScale): 750,
}

// corePlanEgressBytes mirrors Core's included_egress_bytes(plan_tier(subscription)).
// Zero means Core grants the tenant no egress from its plan, so every billable
// read is refused.
func corePlanEgressBytes(tier, status string) uint64 {
	switch status {
	case planStatusTrialing:
		tier = TrialTierName
	case planStatusActive:
	default:
		if tier != string(entities.TierFree) {
			return 0
		}
	}
	return corePlanGB[tier] * 1_000_000_000
}

// SetTenantPlanRequest is the operator's plan assignment for one tenant.
type SetTenantPlanRequest struct {
	Tier                string
	Status              string
	EgressIncludedBytes *uint64
	Actor               string
}

// SetTenantPlanResult reports each step: the subscription write, then the
// egress configure. EgressError is set when the subscription landed but the
// configure did not.
type SetTenantPlanResult struct {
	Tenant              *dto.TenantResponse
	Tier                string
	Status              string
	EgressConfigured    bool
	EgressIncludedBytes uint64
	EgressError         error
}

// SetTenantPlanUseCase lets a platform operator assign a plan to a tenant that
// has no billing-provider subscription, such as one created through the
// operator create route. The subscription goes through the canonical
// billing-metadata path so quotas follow QuotasForTier.
type SetTenantPlanUseCase struct {
	tenantRepo repositories.TenantRepository
	auditRepo  repositories.AuditRepository
	updateSub  *UpdateSubscriptionMetadataUseCase
	ledger     TenantPlanLedger
}

// NewSetTenantPlanUseCase creates a SetTenantPlanUseCase. ledger may be nil;
// a request that needs an egress configure then reports ErrEgressLedgerUnavailable.
func NewSetTenantPlanUseCase(
	tenantRepo repositories.TenantRepository,
	auditRepo repositories.AuditRepository,
	updateSub *UpdateSubscriptionMetadataUseCase,
	ledger TenantPlanLedger,
) *SetTenantPlanUseCase {
	return &SetTenantPlanUseCase{tenantRepo: tenantRepo, auditRepo: auditRepo, updateSub: updateSub, ledger: ledger}
}

// Validate checks a request without touching any store. Errors wrap
// domain.ErrInvalidInput.
func (uc *SetTenantPlanUseCase) Validate(req SetTenantPlanRequest) error {
	if !operatorPlanTiers[req.Tier] {
		return fmt.Errorf("%w: tier must be one of free, indie, studio, scale, enterprise", domain.ErrInvalidInput)
	}
	if !operatorPlanStatuses[req.Status] {
		return fmt.Errorf("%w: status must be one of active, trialing, past_due, canceled, expired", domain.ErrInvalidInput)
	}
	if req.EgressIncludedBytes != nil {
		if *req.EgressIncludedBytes > MaxConfiguredEgressBytes {
			return fmt.Errorf("%w: egress_included_bytes must be at most %d", domain.ErrInvalidInput, MaxConfiguredEgressBytes)
		}
		return nil
	}
	if corePlanEgressBytes(req.Tier, req.Status) == 0 {
		return fmt.Errorf("%w: Core grants no egress for tier %q with status %q; set egress_included_bytes or the tenant cannot read", domain.ErrInvalidInput, req.Tier, req.Status)
	}
	return nil
}

// Execute writes the subscription, then configures Core's egress allowance
// when the request names one. A configure failure after a successful
// subscription write is reported in the result, not as an error.
func (uc *SetTenantPlanUseCase) Execute(ctx context.Context, tenantID string, req SetTenantPlanRequest) (*SetTenantPlanResult, error) {
	if err := uc.Validate(req); err != nil {
		return nil, err
	}
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return nil, err
	}
	sub := extractSubscriptionForHealth(tenant.Metadata)
	sub.Tier = req.Tier
	sub.Status = req.Status
	if sub.PaymentProvider == "" {
		sub.PaymentProvider = "comp"
	}
	resp, err := uc.updateSub.Execute(tenantID, &entities.TenantBillingMetadata{Subscription: &sub})
	if err != nil {
		return nil, err
	}
	result := &SetTenantPlanResult{Tenant: resp, Tier: req.Tier, Status: req.Status}

	if req.EgressIncludedBytes != nil {
		result.EgressIncludedBytes = *req.EgressIncludedBytes
		if uc.ledger == nil {
			result.EgressError = ErrEgressLedgerUnavailable
		} else if err := uc.ledger.ChangeEgress(ctx, tenantID, map[string]any{
			"operation": "configure", "included_bytes": *req.EgressIncludedBytes,
		}); err != nil {
			result.EgressError = err
		} else {
			result.EgressConfigured = true
		}
	}

	auditEvent, _ := entities.NewAuditEvent("tenant.plan_set", "update", "PUT", "/admin/tenants/"+tenantID+"/plan") //nolint:errcheck
	auditEvent.WithResource("tenant", tenantID).WithTenant(tenantID)
	auditEvent.AddMetadata("updated_by", req.Actor)
	auditEvent.AddMetadata("tier", req.Tier)
	auditEvent.AddMetadata("status", req.Status)
	if req.EgressIncludedBytes != nil {
		auditEvent.AddMetadata("egress_included_bytes", *req.EgressIncludedBytes)
		auditEvent.AddMetadata("egress_configured", result.EgressConfigured)
	}
	_ = uc.auditRepo.Log(auditEvent) //nolint:errcheck

	return result, nil
}
