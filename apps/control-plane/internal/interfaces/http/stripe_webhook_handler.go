package http

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/prometheus/client_golang/prometheus"
	"github.com/prometheus/client_golang/prometheus/promauto"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// stripeUnmappedSubscriptions counts subscription events acknowledged without a
// sync because the subscription has no tenant_id. Each one needs an admin link.
var stripeUnmappedSubscriptions = promauto.NewCounter(prometheus.CounterOpts{
	Name: "control_plane_stripe_unmapped_subscription_events_total",
	Help: "Stripe subscription events acknowledged without sync because the subscription has no tenant_id metadata.",
})

// StripeWebhookHandler authenticates events before fetching current subscription state.
type StripeWebhookHandler struct {
	secret        string
	subscriptions *usecases.StripeSubscriptionUseCase
	egress        *usecases.EgressPrepaid
}

// NewStripeWebhookHandler requires the provider's endpoint signing secret.
func NewStripeWebhookHandler(secret string, subscriptions *usecases.StripeSubscriptionUseCase) *StripeWebhookHandler {
	return &StripeWebhookHandler{secret: secret, subscriptions: subscriptions}
}

// Handle returns a retryable response when entitlement synchronization fails.
func (h *StripeWebhookHandler) Handle(c *gin.Context) {
	body, err := io.ReadAll(http.MaxBytesReader(c.Writer, c.Request.Body, 1<<20))
	if err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid webhook body"})
		return
	}
	if err := clients.VerifyStripeWebhook(body, c.GetHeader("Stripe-Signature"), h.secret, time.Now()); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid webhook signature"})
		return
	}
	var event struct {
		ID   string `json:"id"`
		Type string `json:"type"`
		Data struct {
			Object struct {
				ID string `json:"id"`
			} `json:"object"`
		} `json:"data"`
	}
	if err := json.Unmarshal(body, &event); err != nil || event.ID == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid webhook event"})
		return
	}
	switch event.Type {
	case "customer.subscription.created", "customer.subscription.updated", "customer.subscription.deleted", "customer.subscription.paused", "customer.subscription.resumed":
		if !h.syncSubscription(c.Request.Context(), event.ID, event.Type, event.Data.Object.ID) {
			c.JSON(http.StatusServiceUnavailable, gin.H{"error": "subscription synchronization unavailable"})
			return
		}
	case "charge.refunded", "charge.dispute.created", "charge.dispute.closed":
		if h.clawbackEgressCharge(c.Request.Context(), event.Type, body) != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"error": "egress refund synchronization unavailable"})
			return
		}
	case "checkout.session.completed", "checkout.session.async_payment_succeeded":
		if h.creditEgressCheckout(c.Request.Context(), event.Data.Object.ID) != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"error": "egress checkout synchronization unavailable"})
			return
		}
	}
	c.Status(http.StatusOK)
}

// syncSubscription reports false when the event must be retried. Unmapped
// subscriptions are acknowledged: a Stripe retry cannot add tenant_id. So are
// events on a deployment without subscription sync, which no retry can fix.
func (h *StripeWebhookHandler) syncSubscription(ctx context.Context, eventID, eventType, subscriptionID string) bool {
	if h.subscriptions == nil {
		log.Printf("stripe webhook %s %s: subscription %s not synced; subscription sync is not configured (STRIPE_PRICE_MAP unset)", eventID, eventType, subscriptionID)
		return true
	}
	err := h.subscriptions.Sync(ctx, subscriptionID)
	switch {
	case err == nil:
		return true
	case errors.Is(err, usecases.ErrStripeSubscriptionUnmapped):
		stripeUnmappedSubscriptions.Inc()
		log.Printf("stripe webhook %s %s: subscription %s has no tenant_id metadata; link it via POST /api/v1/admin/billing/stripe-subscriptions/link", eventID, eventType, subscriptionID)
		return true
	default:
		log.Printf("stripe webhook %s %s: sync subscription %s: %v", eventID, eventType, subscriptionID, err)
		return false
	}
}
