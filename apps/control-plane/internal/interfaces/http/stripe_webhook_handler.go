package http

import (
	"encoding/json"
	"io"
	"net/http"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// StripeWebhookHandler authenticates events before fetching current subscription state.
type StripeWebhookHandler struct {
	secret        string
	subscriptions *usecases.StripeSubscriptionUseCase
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
		if h.subscriptions == nil || h.subscriptions.Sync(c.Request.Context(), event.Data.Object.ID) != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"error": "subscription synchronization unavailable"})
			return
		}
	}
	c.Status(http.StatusOK)
}
