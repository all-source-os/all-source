package http

import (
	"bytes"
	"context"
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

// linkStripeStub serves one subscription and records metadata writes, the way
// Stripe does: a write is visible to the next read.
type linkStripeStub struct {
	sub   *clients.StripeSubscription
	calls int
}

func (s *linkStripeStub) Subscription(_ context.Context, _ string) (*clients.StripeSubscription, error) {
	return s.sub, nil
}

func (s *linkStripeStub) SetSubscriptionTenant(_ context.Context, _, tenantID string) error {
	s.calls++
	s.sub.Metadata["tenant_id"] = tenantID
	return nil
}

func linkRouter(handler *StripeSubscriptionLinkHandler) *gin.Engine {
	router := gin.New()
	router.POST("/link", handler.Link)
	return router
}

func postLink(t *testing.T, router *gin.Engine, body string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/link", bytes.NewBufferString(body))
	req.Header.Set("Content-Type", "application/json")
	response := httptest.NewRecorder()
	router.ServeHTTP(response, req)
	return response
}

func TestStripeSubscriptionLinkHandler(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{ID: "tenant-h", Name: "tenant-h", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatal(err)
	}
	stub := &linkStripeStub{sub: stripeEventSub(t, "active", "")}
	update := usecases.NewUpdateSubscriptionMetadataUseCase(repo, persistence.NewMemoryAuditRepository())
	sync := usecases.NewStripeSubscriptionUseCase(stub, update, clients.VariantMap{"indie:monthly": "price_indie_month"})
	link := usecases.NewStripeSubscriptionLinkUseCase(stub, stub, repo, sync, persistence.NewMemoryAuditRepository())
	router := linkRouter(NewStripeSubscriptionLinkHandler(link))

	if response := postLink(t, router, `{"tenant_id":"tenant-h"}`); response.Code != http.StatusBadRequest {
		t.Fatalf("missing subscription_id: %d, want 400", response.Code)
	}
	response := postLink(t, router, `{"subscription_id":"sub_evt","tenant_id":"tenant-h"}`)
	if response.Code != http.StatusOK {
		t.Fatalf("link: %d %s, want 200", response.Code, response.Body.String())
	}
	if stub.calls != 1 {
		t.Fatalf("metadata writes = %d, want 1", stub.calls)
	}
	tenant, err := repo.FindByID("tenant-h")
	if err != nil {
		t.Fatal(err)
	}
	if stored, ok := tenant.Metadata["subscription"].(*entities.SubscriptionMetadata); !ok || stored.Tier != "indie" {
		t.Fatalf("subscription=%+v, want indie after link", tenant.Metadata["subscription"])
	}

	other := &linkStripeStub{sub: stripeEventSub(t, "active", "tenant-other")}
	conflict := usecases.NewStripeSubscriptionLinkUseCase(other, other, repo, usecases.NewStripeSubscriptionUseCase(other, update, clients.VariantMap{"indie:monthly": "price_indie_month"}), persistence.NewMemoryAuditRepository())
	if response := postLink(t, linkRouter(NewStripeSubscriptionLinkHandler(conflict)), `{"subscription_id":"sub_evt","tenant_id":"tenant-h"}`); response.Code != http.StatusConflict {
		t.Fatalf("conflict: %d, want 409", response.Code)
	}
	if response := postLink(t, router, `{"subscription_id":"sub_evt","tenant_id":"tenant-missing"}`); response.Code != http.StatusNotFound {
		t.Fatalf("missing tenant: %d, want 404", response.Code)
	}
	if response := postLink(t, linkRouter(NewStripeSubscriptionLinkHandler(nil)), `{"subscription_id":"sub_evt","tenant_id":"tenant-h"}`); response.Code != http.StatusServiceUnavailable {
		t.Fatalf("unconfigured: %d, want 503", response.Code)
	}
}
