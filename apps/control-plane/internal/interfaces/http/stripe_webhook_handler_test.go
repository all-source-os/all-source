package http

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type stripeSubscriptionStub struct{ sub *clients.StripeSubscription }

func (s *stripeSubscriptionStub) Subscription(_ context.Context, _ string) (*clients.StripeSubscription, error) {
	return s.sub, nil
}

// Asserts that a subscription event is acknowledged, not retried forever, when no subscription sync is configured.
func TestStripeWebhookAcknowledgesSubscriptionEventWithoutSync(t *testing.T) {
	handler := NewStripeWebhookHandler("secret", nil)
	router := gin.New()
	router.POST("/webhook", handler.Handle)
	body := []byte(`{"id":"evt_2","type":"customer.subscription.updated","data":{"object":{"id":"sub_2"}}}`)
	timestamp := fmt.Sprint(time.Now().Unix())
	mac := hmac.New(sha256.New, []byte("secret"))
	_, _ = mac.Write([]byte(timestamp + "."))
	_, _ = mac.Write(body)
	req := httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/webhook", bytes.NewReader(body))
	req.Header.Set("Stripe-Signature", "t="+timestamp+",v1="+hex.EncodeToString(mac.Sum(nil)))
	response := httptest.NewRecorder()
	router.ServeHTTP(response, req)
	if response.Code != http.StatusOK {
		t.Fatalf("subscription event without sync: %d %s, want 200", response.Code, response.Body.String())
	}
}

func TestStripeWebhookUpdatesTenantFromCurrentProviderState(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatal(err)
	}
	sub := &clients.StripeSubscription{ID: "sub_1", Status: "active", Customer: "cus_1", Metadata: map[string]string{"tenant_id": "tenant"}}
	sub.Items.Data = append(sub.Items.Data, struct {
		ID    string `json:"id"`
		Price struct {
			ID string `json:"id"`
		} `json:"price"`
	}{})
	sub.Items.Data[0].Price.ID = "price_1"
	update := usecases.NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	sync := usecases.NewStripeSubscriptionUseCase(&stripeSubscriptionStub{sub: sub}, update, clients.VariantMap{"indie:monthly": "price_1"})
	handler := NewStripeWebhookHandler("secret", sync)
	router := gin.New()
	router.POST("/webhook", handler.Handle)
	body := []byte(`{"id":"evt_1","type":"customer.subscription.created","data":{"object":{"id":"sub_1"}}}`)
	timestamp := fmt.Sprint(time.Now().Unix())
	mac := hmac.New(sha256.New, []byte("secret"))
	_, _ = mac.Write([]byte(timestamp + "."))
	_, _ = mac.Write(body)
	req := httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/webhook", bytes.NewReader(body))
	req.Header.Set("Stripe-Signature", "t="+timestamp+",v1="+hex.EncodeToString(mac.Sum(nil)))
	response := httptest.NewRecorder()
	router.ServeHTTP(response, req)
	if response.Code != http.StatusOK {
		t.Fatalf("webhook: %d %s", response.Code, response.Body.String())
	}
	tenant, err := repo.FindByID("tenant")
	if err != nil {
		t.Fatal(err)
	}
	stored, ok := tenant.Metadata["subscription"].(*entities.SubscriptionMetadata)
	if !ok || stored.Tier != "indie" || stored.PaymentProvider != "stripe" {
		t.Fatalf("subscription=%+v", tenant.Metadata["subscription"])
	}

	// The event can be older than provider state; synchronization reads the provider again.
	sub.Status = "canceled"
	req = httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/webhook", bytes.NewReader(body))
	req.Header.Set("Stripe-Signature", "t="+timestamp+",v1="+hex.EncodeToString(mac.Sum(nil)))
	response = httptest.NewRecorder()
	router.ServeHTTP(response, req)
	tenant, err = repo.FindByID("tenant")
	if err != nil {
		t.Fatal(err)
	}
	stored, ok = tenant.Metadata["subscription"].(*entities.SubscriptionMetadata)
	if response.Code != http.StatusOK || !ok || stored.Tier != "free" {
		t.Fatalf("canceled subscription: status=%d stored=%+v", response.Code, stored)
	}

	req = httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/webhook", bytes.NewReader(body))
	req.Header.Set("Stripe-Signature", "t="+timestamp+",v1=00")
	response = httptest.NewRecorder()
	router.ServeHTTP(response, req)
	if response.Code != http.StatusBadRequest {
		t.Fatalf("invalid signature accepted: %d", response.Code)
	}
}
