package main

import (
	"context"
	"net/http"
	"sort"
	"time"

	"github.com/gin-gonic/gin"
)

type ownerInvitationCandidate struct {
	TenantID   string    `json:"tenant_id"`
	Name       string    `json:"name"`
	CreatedAt  time.Time `json:"created_at"`
	EventsUsed int64     `json:"events_used"`
}

// ownerInvitationCandidates lists the tenants whose owner the legacy login gate
// refuses until an operator owner invitation is accepted: active email-slug
// tenants (the growth backfill's legacy class) with events and no team record.
// Read-only.
func (cp *ControlPlane) ownerInvitationCandidates(c *gin.Context) {
	c.Header("Cache-Control", "no-store")
	if cp.coreClient == nil {
		respondTeamError(c, errTeamUnavailable)
		return
	}
	ctx, cancel := context.WithTimeout(c.Request.Context(), 2*time.Minute)
	defer cancel()
	list, err := cp.coreClient.ListTenants(ctx)
	if err != nil {
		respondTeamError(c, errTeamUnavailable)
		return
	}
	candidates := []ownerInvitationCandidate{}
	for _, tenant := range list.Tenants {
		if class, _, _ := growthBackfillClass(tenant, ""); class != backfillClassLegacy || !tenant.Active {
			continue
		}
		if _, found, err := cp.teamStateIfPresent(ctx, tenant.ID); err != nil {
			respondTeamError(c, err)
			return
		} else if found {
			continue
		}
		events := tenantEventsUsed(tenant.Metadata)
		if stats, err := cp.coreClient.GetTenantStats(ctx, tenant.ID); err == nil && stats != nil {
			events = stats.EventCount
		}
		if events <= 0 {
			continue
		}
		candidates = append(candidates, ownerInvitationCandidate{TenantID: tenant.ID, Name: tenant.Name, CreatedAt: tenant.CreatedAt, EventsUsed: events})
	}
	sort.Slice(candidates, func(i, j int) bool { return candidates[i].EventsUsed > candidates[j].EventsUsed })
	c.JSON(http.StatusOK, gin.H{"tenants": candidates, "count": len(candidates), "scanned": len(list.Tenants)})
}

// tenantEventsUsed reads the quota mirror, the admin tenant list's fallback
// when live Core stats are unavailable.
func tenantEventsUsed(metadata map[string]any) int64 {
	quotas, _ := metadata["quotas"].(map[string]any) //nolint:errcheck // absent quotas mean no events counted
	used, _ := quotas["events_used"].(float64)       //nolint:errcheck // absent or non-numeric counts as zero
	return int64(used)
}
