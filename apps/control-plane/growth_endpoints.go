package main

import (
	"net/http"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// growthOutboxFromEnv is nil, a disabled outbox, when GROWTH_ID_SECRET or
// POSTHOG_PROJECT_TOKEN is unset.
func growthOutboxFromEnv(core clients.CoreClient) *usecases.GrowthOutbox {
	cfg, ok := usecases.GrowthConfigFromEnv()
	if !ok {
		return nil
	}
	return usecases.NewGrowthOutbox(core, cfg)
}

// GrowthAnalyticsIDHandler returns the caller's own analytics id. The tenant
// comes only from the authenticated identity, so no parameter can derive
// another tenant's id.
func (cp *ControlPlane) GrowthAnalyticsIDHandler(c *gin.Context) {
	tenant, ok := authTenantFromContext(c)
	if !ok {
		c.JSON(http.StatusUnauthorized, gin.H{"error": "authentication_required"})
		return
	}
	if !cp.growth.Enabled() {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "growth_disabled"})
		return
	}
	c.Header("Cache-Control", "no-store")
	// An erased workspace must not be re-identified in the browser, which
	// would recreate the deleted PostHog person. Unknown state refuses too.
	erased, err := cp.growth.IsErased(c.Request.Context(), tenant)
	if err != nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "growth_unavailable"})
		return
	}
	if erased {
		c.JSON(http.StatusGone, gin.H{"error": "growth_erased"})
		return
	}
	c.JSON(http.StatusOK, gin.H{"analytics_id": cp.growth.AID(tenant)})
}

// GrowthErasureHandler appends growth.erased for a tenant's analytics id. The
// sweep and the forwarder stop on it; the PostHog person is deleted by the
// erasure procedure in docs/runbooks/POSTHOG_ANALYTICS.md.
func (cp *ControlPlane) GrowthErasureHandler(c *gin.Context) {
	tenant := c.Param("id")
	if !cp.growth.Enabled() {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "growth_disabled"})
		return
	}
	result := cp.growth.Append(c.Request.Context(), tenant, growth.EventErased, map[string]any{
		"aid":         cp.growth.AID(tenant),
		"occurred_at": time.Now().UTC().Format(time.RFC3339),
	})
	if result == usecases.GrowthFailed {
		c.JSON(http.StatusBadGateway, gin.H{"error": "erasure_not_recorded"})
		return
	}
	c.JSON(http.StatusOK, gin.H{"result": string(result)})
}
