package http

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type regionalStub struct {
	*stubLS
	checkout            clients.CreateCheckoutRequest
	subscriptionVariant int
	updatedVariant      int
}

func (s *regionalStub) CreateCheckout(_ context.Context, req clients.CreateCheckoutRequest) (*clients.CheckoutResponse, error) {
	s.checkout = req
	return &clients.CheckoutResponse{ID: "checkout", URL: "https://example.com/checkout"}, nil
}

func (s *regionalStub) VariantMap() clients.VariantMap { return s.variants }

func (s *regionalStub) GetSubscription(_ context.Context, id string) (*clients.SubscriptionResponse, error) {
	return &clients.SubscriptionResponse{ID: id, VariantID: s.subscriptionVariant}, nil
}

func (s *regionalStub) UpdateSubscription(_ context.Context, id string, variant int) (*clients.SubscriptionResponse, error) {
	s.updatedVariant = variant
	return &clients.SubscriptionResponse{ID: id, VariantID: variant, CustomerID: 12}, nil
}

func TestRegionalCatalogAndCheckoutUseSameStore(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatal(err)
	}
	gbp := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "1"}, prices: map[string]int{"1": 1899}}}
	eur := &regionalStub{stubLS: &stubLS{currency: "EUR", variants: map[string]string{"indie:monthly": "2"}, prices: map[string]int{"2": 2299}}}
	stores := clients.RegionalStores{"GBP": gbp, "EUR": eur}
	audit := persistence.NewMemoryAuditRepository()
	checkout := usecases.NewCreateCheckoutUseCase(repo, gbp, audit).WithRegionalStores(stores)
	handler := NewBillingHandler(checkout, nil, nil, nil, nil, nil, usecases.NewGetCatalogUseCase(gbp)).WithRegionalCatalogs(map[string]*usecases.GetCatalogUseCase{"GBP": usecases.NewGetCatalogUseCase(gbp), "EUR": usecases.NewGetCatalogUseCase(eur)})
	router := gin.New()
	router.GET("/catalog", handler.GetCatalog)
	router.POST("/checkout", withAuthTenant("tenant"), handler.CreateCheckout)
	response := httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/catalog?currency=EUR", http.NoBody))
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), "€22.99") {
		t.Fatalf("catalog: %d %s", response.Code, response.Body.String())
	}
	response = postJSON(router, "/checkout", `{"tenant_id":"tenant","tier":"indie","currency":"EUR"}`)
	if response.Code != http.StatusOK || eur.checkout.VariantID != "2" || gbp.checkout.VariantID != "" {
		t.Fatalf("checkout: %d %s EUR=%+v GBP=%+v", response.Code, response.Body.String(), eur.checkout, gbp.checkout)
	}
}

func TestRegionalPlanChangeKeepsSubscriptionStore(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	seedActiveSub(t, repo, "tenant", "sub-1", "indie")
	gbp := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "1", "studio:monthly": "3"}}, subscriptionVariant: 2}
	eur := &regionalStub{stubLS: &stubLS{currency: "EUR", variants: map[string]string{"indie:monthly": "2", "studio:monthly": "4"}}}
	stores := clients.RegionalStores{"GBP": gbp, "EUR": eur}
	audit := persistence.NewMemoryAuditRepository()
	update := usecases.NewUpdateSubscriptionMetadataUseCase(repo, audit)
	change := usecases.NewChangePlanUseCase(repo, gbp, update).WithRegionalStores(stores)
	currency, err := change.SubscriptionCurrency(context.Background(), "tenant")
	if err != nil || currency != "EUR" {
		t.Fatalf("currency=%s err=%v", currency, err)
	}
	_, err = change.Execute(context.Background(), usecases.ChangePlanRequest{TenantID: "tenant", Tier: "studio", BillingPeriod: "monthly"})
	if err != nil || gbp.updatedVariant != 4 {
		t.Fatalf("variant=%d err=%v", gbp.updatedVariant, err)
	}
}

func TestRegionalCheckoutRejectsWrongStoreCurrency(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	if err := repo.Save(&entities.Tenant{ID: "tenant", Name: "tenant", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err != nil {
		t.Fatal(err)
	}
	wrong := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "1"}}}
	checkout := usecases.NewCreateCheckoutUseCase(repo, wrong, persistence.NewMemoryAuditRepository()).WithRegionalStores(clients.RegionalStores{"EUR": wrong})
	_, err := checkout.Execute(context.Background(), usecases.CheckoutRequest{TenantID: "tenant", Tier: "indie", Currency: "EUR"})
	if err == nil || wrong.checkout.VariantID != "" {
		t.Fatalf("checkout accepted mismatched store: err=%v request=%+v", err, wrong.checkout)
	}
}

func TestStripeCatalogEndpointDoesNotFallBackToLemonSqueezy(t *testing.T) {
	gbp := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "1"}, prices: map[string]int{"1": 1899}}}
	handler := NewBillingHandler(nil, nil, nil, nil, nil, nil, usecases.NewGetCatalogUseCase(gbp))
	router := gin.New()
	router.GET("/stripe", handler.GetStripeCatalog)
	response := httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/stripe?currency=GBP", http.NoBody))
	if response.Code != http.StatusServiceUnavailable {
		t.Fatalf("Stripe unavailable: %d %s", response.Code, response.Body.String())
	}
	stripe := &regionalStub{stubLS: &stubLS{currency: "EUR", variants: map[string]string{"indie:monthly": "2"}, prices: map[string]int{"2": 2299}}}
	handler.WithStripeCatalogs(map[string]*usecases.GetCatalogUseCase{"EUR": usecases.NewGetCatalogUseCase(stripe)})
	response = httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/stripe?currency=EUR", http.NoBody))
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), "€22.99") {
		t.Fatalf("Stripe catalog: %d %s", response.Code, response.Body.String())
	}
}

func TestStripeCheckoutUsesStripeAsDefaultCatalog(t *testing.T) {
	legacy := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "1"}, prices: map[string]int{"1": 1899}}}
	stripe := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "2"}, prices: map[string]int{"2": 1999}}}
	handler := NewBillingHandler(nil, nil, nil, nil, nil, nil, usecases.NewGetCatalogUseCase(legacy))
	handler.WithStripeCatalogs(map[string]*usecases.GetCatalogUseCase{"GBP": usecases.NewGetCatalogUseCase(stripe)}).WithStripeCheckout(nil)
	router := gin.New()
	router.GET("/catalog", handler.GetCatalog)
	response := httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/catalog", http.NoBody))
	if !strings.Contains(response.Body.String(), "£19.99") {
		t.Fatalf("default catalog: %s", response.Body.String())
	}
	response = httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/catalog?currency=GBP&provider=lemonsqueezy", http.NoBody))
	if !strings.Contains(response.Body.String(), "£18.99") {
		t.Fatalf("legacy catalog: %s", response.Body.String())
	}
}

func TestLemonSqueezyEURSubscriberGetsRegionalCatalog(t *testing.T) {
	gbp := &regionalStub{stubLS: &stubLS{currency: "GBP", variants: map[string]string{"indie:monthly": "1"}, prices: map[string]int{"1": 1899}}}
	eur := &regionalStub{stubLS: &stubLS{currency: "EUR", variants: map[string]string{"indie:monthly": "2"}, prices: map[string]int{"2": 2299}}}
	handler := NewBillingHandler(nil, nil, nil, nil, nil, nil, usecases.NewGetCatalogUseCase(gbp)).WithRegionalCatalogs(map[string]*usecases.GetCatalogUseCase{"GBP": usecases.NewGetCatalogUseCase(gbp), "EUR": usecases.NewGetCatalogUseCase(eur)})
	router := gin.New()
	router.GET("/catalog", handler.GetCatalog)
	response := httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/catalog?provider=lemonsqueezy&currency=EUR", http.NoBody))
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), "€22.99") {
		t.Fatalf("LS EUR catalog: %d %s", response.Code, response.Body.String())
	}
}

func TestStripeCatalogServedWhenCheckoutFlagIsOff(t *testing.T) {
	ls := &regionalStub{stubLS: &stubLS{currency: "EUR", variants: map[string]string{"indie:monthly": "5"}, prices: map[string]int{"5": 2499}}}
	stripe := &regionalStub{stubLS: &stubLS{currency: "EUR", variants: map[string]string{"indie:monthly": "2"}, prices: map[string]int{"2": 2299}}}
	handler := NewBillingHandler(nil, nil, nil, nil, nil, nil, usecases.NewGetCatalogUseCase(ls)).
		WithRegionalCatalogs(map[string]*usecases.GetCatalogUseCase{"EUR": usecases.NewGetCatalogUseCase(ls)}).
		WithStripeCatalogs(map[string]*usecases.GetCatalogUseCase{"EUR": usecases.NewGetCatalogUseCase(stripe)})
	router := gin.New()
	router.GET("/catalog", handler.GetCatalog)
	response := httptest.NewRecorder()
	router.ServeHTTP(response, httptest.NewRequestWithContext(context.Background(), http.MethodGet, "/catalog?provider=stripe&currency=EUR", http.NoBody))
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), "€22.99") {
		t.Fatalf("Stripe catalog with checkout off: %d %s", response.Code, response.Body.String())
	}
}
