package http

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
	dto "github.com/prometheus/client_model/go"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type stripeFailingReader struct{}

func (stripeFailingReader) Subscription(_ context.Context, _ string) (*clients.StripeSubscription, error) {
	return nil, fmt.Errorf("Stripe subscription returned status 503")
}

func stripeEventSub(t *testing.T, status, tenantID string) *clients.StripeSubscription {
	t.Helper()
	meta := map[string]string{}
	if tenantID != "" {
		meta["tenant_id"] = tenantID
	}
	raw, err := json.Marshal(map[string]any{
		"id": "sub_evt", "status": status, "customer": "cus_evt", "metadata": meta,
		"items": map[string]any{"data": []any{map[string]any{"id": "si_evt", "price": map[string]any{"id": "price_indie_month"}}}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var sub clients.StripeSubscription
	if err := json.Unmarshal(raw, &sub); err != nil {
		t.Fatal(err)
	}
	return &sub
}

func postSignedStripeEvent(t *testing.T, router *gin.Engine, eventType string) *httptest.ResponseRecorder {
	t.Helper()
	body := []byte(fmt.Sprintf(`{"id":"evt_%s","type":%q,"data":{"object":{"id":"sub_evt"}}}`, eventType, eventType))
	timestamp := fmt.Sprint(time.Now().Unix())
	mac := hmac.New(sha256.New, []byte("secret"))
	_, _ = mac.Write([]byte(timestamp + "."))
	_, _ = mac.Write(body)
	req := httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/webhook", bytes.NewReader(body))
	req.Header.Set("Stripe-Signature", "t="+timestamp+",v1="+hex.EncodeToString(mac.Sum(nil)))
	response := httptest.NewRecorder()
	router.ServeHTTP(response, req)
	return response
}

func newStripeEventRouter(sync *usecases.StripeSubscriptionUseCase) *gin.Engine {
	router := gin.New()
	router.POST("/webhook", NewStripeWebhookHandler("secret", sync).Handle)
	return router
}

func TestStripeWebhookSyncsEachSubscriptionEventType(t *testing.T) {
	cases := []struct {
		eventType    string
		status       string
		wantTier     string
		wantRefState string
	}{
		{"customer.subscription.created", "active", "indie", "active"},
		{"customer.subscription.updated", "past_due", "indie", "past_due"},
		{"customer.subscription.deleted", "canceled", "free", "canceled"},
		{"customer.subscription.paused", "paused", "free", "paused"},
		{"customer.subscription.resumed", "active", "indie", "active"},
	}
	for _, tc := range cases {
		t.Run(tc.eventType, func(t *testing.T) {
			repo := persistence.NewMemoryTenantRepository()
			if err := repo.Save(&entities.Tenant{ID: "tenant-evt", Name: "tenant-evt", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
				t.Fatal(err)
			}
			reader := &stripeSubscriptionStub{sub: stripeEventSub(t, tc.status, "tenant-evt")}
			update := usecases.NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
			sync := usecases.NewStripeSubscriptionUseCase(reader, update, clients.VariantMap{"indie:monthly": "price_indie_month"})

			response := postSignedStripeEvent(t, newStripeEventRouter(sync), tc.eventType)
			if response.Code != http.StatusOK {
				t.Fatalf("webhook: %d %s", response.Code, response.Body.String())
			}
			tenant, err := repo.FindByID("tenant-evt")
			if err != nil {
				t.Fatal(err)
			}
			stored, ok := tenant.Metadata["subscription"].(*entities.SubscriptionMetadata)
			if !ok || stored.Tier != tc.wantTier {
				t.Fatalf("subscription=%+v, want tier %q", tenant.Metadata["subscription"], tc.wantTier)
			}
			refs, ok := tenant.Metadata["subscriptions"].(map[string]entities.SubscriptionRef)
			if !ok || refs["sub_evt"].Status != tc.wantRefState {
				t.Fatalf("subscriptions=%+v, want sub_evt status %q", tenant.Metadata["subscriptions"], tc.wantRefState)
			}
		})
	}
}

func TestStripeWebhookAcknowledgesUnmappedSubscription(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{ID: "tenant-u", Name: "tenant-u", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatal(err)
	}
	reader := &stripeSubscriptionStub{sub: stripeEventSub(t, "active", "")}
	update := usecases.NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	sync := usecases.NewStripeSubscriptionUseCase(reader, update, clients.VariantMap{"indie:monthly": "price_indie_month"})

	before := unmappedCounterValue(t)
	response := postSignedStripeEvent(t, newStripeEventRouter(sync), "customer.subscription.created")
	if response.Code != http.StatusOK {
		t.Fatalf("unmapped webhook: %d %s, want 200 so Stripe stops retrying", response.Code, response.Body.String())
	}
	if got := unmappedCounterValue(t) - before; got != 1 {
		t.Fatalf("unmapped counter delta = %v, want 1", got)
	}
	tenant, err := repo.FindByID("tenant-u")
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := tenant.Metadata["subscription"]; ok {
		t.Fatal("unmapped subscription wrote tenant metadata")
	}
}

func TestStripeWebhookRetriesWhenSyncFails(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	update := usecases.NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	sync := usecases.NewStripeSubscriptionUseCase(stripeFailingReader{}, update, clients.VariantMap{"indie:monthly": "price_indie_month"})

	response := postSignedStripeEvent(t, newStripeEventRouter(sync), "customer.subscription.updated")
	if response.Code != http.StatusServiceUnavailable {
		t.Fatalf("sync failure: %d, want 503 so Stripe retries", response.Code)
	}
}

func unmappedCounterValue(t *testing.T) float64 {
	t.Helper()
	var m dto.Metric
	if err := stripeUnmappedSubscriptions.Write(&m); err != nil {
		t.Fatal(err)
	}
	return m.GetCounter().GetValue()
}
