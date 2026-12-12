package usecases

import (
	"context"
	"encoding/json"

	"github.com/allsource/control-plane/internal/application/dto"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// GetAdminTenantDetailUseCase retrieves full tenant detail for admin view,
// including plan, quotas, subscription metadata, and member count.
type GetAdminTenantDetailUseCase struct {
	tenantRepo repositories.TenantRepository
	coreClient clients.CoreClient
}

// NewGetAdminTenantDetailUseCase creates a new GetAdminTenantDetailUseCase.
func NewGetAdminTenantDetailUseCase(
	tenantRepo repositories.TenantRepository,
	coreClient clients.CoreClient,
) *GetAdminTenantDetailUseCase {
	return &GetAdminTenantDetailUseCase{
		tenantRepo: tenantRepo,
		coreClient: coreClient,
	}
}

// Execute retrieves a tenant by ID and enriches it with admin-level detail.
func (uc *GetAdminTenantDetailUseCase) Execute(ctx context.Context, id string) (*dto.AdminTenantDetailResponse, error) {
	tenant, err := uc.tenantRepo.FindByID(id)
	if err != nil {
		return nil, err
	}

	plan := extractPlanInfoFromTenant(tenant)
	quotas := extractQuotaInfoFromTenant(tenant)
	subscription := extractSubscriptionInfoFromTenant(tenant)

	// Source real per-tenant counts from Core for the detail view (single tenant
	// — one stats call + one config read, cheap). Fall back to the metadata
	// mirror on any miss so a count is always a guarded number.
	events := extractEventCount(tenant)
	members := extractMemberCount(tenant)
	list := []dto.AdminTenantMember{}
	if uc.coreClient != nil {
		if stats, statsErr := uc.coreClient.GetTenantStats(ctx, id); statsErr == nil && stats != nil {
			events = stats.EventCount
		}
		if raw, ok := membersFromCore(ctx, uc.coreClient, id); ok {
			members = len(raw)
			list = adminTenantMembers(raw)
		}
	}

	return &dto.AdminTenantDetailResponse{
		ID:           tenant.ID,
		Name:         tenant.Name,
		Description:  tenant.Description,
		Status:       string(tenant.Status),
		CreatedAt:    tenant.CreatedAt,
		UpdatedAt:    tenant.UpdatedAt,
		Metadata:     tenant.Metadata,
		Plan:         plan,
		Quotas:       quotas,
		Subscription: subscription,
		EventCount:   events,
		MemberCount:  members,
		Members:      list,
	}, nil
}

// adminTenantMembers maps stored team members (package main TeamMember) to the
// admin DTO. An entry that does not decode keeps its slot with empty fields so
// the list length still equals MemberCount.
func adminTenantMembers(raw []json.RawMessage) []dto.AdminTenantMember {
	list := make([]dto.AdminTenantMember, 0, len(raw))
	for _, entry := range raw {
		var member struct {
			UserID   string `json:"user_id"`
			Email    string `json:"email"`
			Name     string `json:"name"`
			Role     string `json:"role"`
			JoinedAt string `json:"joined_at"`
		}
		_ = json.Unmarshal(entry, &member) //nolint:errcheck // undecodable entry keeps an empty slot
		list = append(list, dto.AdminTenantMember{ID: member.UserID, Email: member.Email, Name: member.Name, Role: member.Role, JoinedAt: member.JoinedAt})
	}
	return list
}

// extractPlanInfoFromTenant pulls plan details from tenant metadata.
func extractPlanInfoFromTenant(t *entities.Tenant) dto.PlanInfo {
	plan := dto.PlanInfo{
		Name: defaultPlan,
		Tier: defaultPlan,
	}
	if t.Metadata == nil {
		return plan
	}
	// Check nested subscription map first (matches extractPlan pattern)
	if sub, ok := t.Metadata["subscription"]; ok {
		if subMap, ok := sub.(map[string]interface{}); ok {
			if tier, ok := subMap["tier"].(string); ok && tier != "" {
				plan.Tier = tier
				plan.Name = tier
			}
			if name, ok := subMap["plan_name"].(string); ok && name != "" {
				plan.Name = name
			}
		}
	}
	// Also check flat metadata keys
	if name, ok := t.Metadata["plan_name"].(string); ok {
		plan.Name = name
	}
	if tier, ok := t.Metadata["plan_tier"].(string); ok {
		plan.Tier = tier
	}
	return plan
}

// extractQuotaInfoFromTenant pulls quota limits from tenant metadata.
func extractQuotaInfoFromTenant(t *entities.Tenant) dto.TenantQuotasResponse {
	quotas := dto.TenantQuotasResponse{}
	if t.Metadata == nil {
		return quotas
	}
	if q, ok := t.Metadata["quotas"]; ok {
		if qMap, ok := q.(map[string]interface{}); ok {
			// Core persists ceilings as events_quota / queries_quota; accept the
			// older event_limit / query_limit aliases too. Reading only the *_limit
			// names left this panel (and the quota-edit dialog) showing 0.
			pick := func(keys ...string) int64 {
				for _, k := range keys {
					if v, ok := qMap[k]; ok {
						if n := toInt64Val(v); n != 0 {
							return n
						}
					}
				}
				return 0
			}
			quotas.EventLimit = pick("events_quota", "event_limit")
			quotas.QueryLimit = pick("queries_quota", "query_limit")
			quotas.StorageLimitMB = pick("storage_limit_mb", "storage_quota_mb")
		}
	}
	return quotas
}

// extractSubscriptionInfoFromTenant pulls subscription metadata from tenant metadata.
func extractSubscriptionInfoFromTenant(t *entities.Tenant) *dto.SubscriptionInfo {
	if t.Metadata == nil {
		return nil
	}
	sub, ok := t.Metadata["subscription"]
	if !ok {
		return nil
	}
	subMap, ok := sub.(map[string]interface{})
	if !ok {
		return nil
	}
	provider, _ := subMap["provider"].(string)      //nolint:errcheck // safe type assertion
	externalID, _ := subMap["external_id"].(string) //nolint:errcheck // safe type assertion
	if provider == "" && externalID == "" {
		return nil
	}
	status, _ := subMap["status"].(string)      //nolint:errcheck // safe type assertion
	planName, _ := subMap["plan_name"].(string) //nolint:errcheck // safe type assertion

	return &dto.SubscriptionInfo{
		Provider:   provider,
		ExternalID: externalID,
		Status:     status,
		PlanName:   planName,
	}
}

// toInt64Val converts an interface value to int64, handling common JSON number types.
func toInt64Val(v interface{}) int64 {
	switch n := v.(type) {
	case float64:
		return int64(n)
	case int64:
		return n
	case int:
		return int64(n)
	case float32:
		return int64(n)
	default:
		return 0
	}
}
