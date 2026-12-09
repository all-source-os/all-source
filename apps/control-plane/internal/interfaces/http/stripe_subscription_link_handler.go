package http

import (
	"errors"
	"net/http"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain"
)

// StripeSubscriptionLinkHandler serves POST /api/v1/admin/billing/stripe-subscriptions/link.
type StripeSubscriptionLinkHandler struct {
	link *usecases.StripeSubscriptionLinkUseCase
}

// NewStripeSubscriptionLinkHandler wraps the link use case; a nil use case answers 503.
func NewStripeSubscriptionLinkHandler(link *usecases.StripeSubscriptionLinkUseCase) *StripeSubscriptionLinkHandler {
	return &StripeSubscriptionLinkHandler{link: link}
}

type stripeSubscriptionLinkRequest struct {
	SubscriptionID string `json:"subscription_id" binding:"required"`
	TenantID       string `json:"tenant_id" binding:"required"`
}

// Link attaches a Stripe subscription to a tenant and syncs its tier.
func (h *StripeSubscriptionLinkHandler) Link(c *gin.Context) {
	var req stripeSubscriptionLinkRequest
	if err := c.ShouldBindJSON(&req); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": err.Error()})
		return
	}
	if h.link == nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "Stripe billing not configured"})
		return
	}
	adminUserID := ""
	if adminAuth, err := GetAdminAuthContext(c); err == nil {
		adminUserID = adminAuth.UserID
	}
	err := h.link.Execute(c.Request.Context(), req.SubscriptionID, req.TenantID, adminUserID)
	switch {
	case err == nil:
		c.JSON(http.StatusOK, gin.H{"subscription_id": req.SubscriptionID, "tenant_id": req.TenantID, "status": "linked"})
	case errors.Is(err, usecases.ErrStripeSubscriptionLinkConflict):
		c.JSON(http.StatusConflict, gin.H{"error": err.Error()})
	case errors.Is(err, domain.ErrTenantNotFound):
		c.JSON(http.StatusNotFound, gin.H{"error": err.Error()})
	case errors.Is(err, usecases.ErrStripeLinkWrittenSyncPending):
		c.JSON(http.StatusInternalServerError, gin.H{"error": "subscription linked to tenant in Stripe; entitlement sync failed and it is tracked for reconciliation", "detail": err.Error()})
	case errors.Is(err, usecases.ErrStripeLinkWrittenUntracked):
		c.JSON(http.StatusInternalServerError, gin.H{"error": "subscription linked to tenant in Stripe; entitlement sync failed and it is not tracked for reconciliation; fix the cause and re-run the link", "detail": err.Error()})
	default:
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": err.Error()})
	}
}
