package http //nolint:revive // package name intentionally matches directory

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

func withAuth(tenantID string, role entities.Role) gin.HandlerFunc {
	return func(c *gin.Context) {
		c.Set("auth_tenant_id", tenantID)
		c.Set("auth_role", role)
		c.Next()
	}
}

func overageScopeRouter(t *testing.T, role entities.Role) *gin.Engine {
	t.Helper()
	repo := persistence.NewMemoryTenantRepository()
	seedActiveSub(t, repo, "tenant-Y", "sub-1", "indie")
	seedActiveSub(t, repo, "tenant-X", "sub-9", "studio")
	h := NewBillingHandler(nil, nil, nil,
		usecases.NewGetOverageSummaryUseCase(repo), nil,
		usecases.NewGetProjectedChargesUseCase(repo), nil)

	router := gin.New()
	router.Use(withAuth("tenant-Y", role))
	router.GET("/overage", h.GetOverage)
	router.GET("/projected-charges", h.GetProjectedCharges)
	return router
}

func getTenantID(t *testing.T, router *gin.Engine, path string) string {
	t.Helper()
	req := httptest.NewRequestWithContext(context.Background(), http.MethodGet, path, nil)
	w := httptest.NewRecorder()
	router.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("GET %s: expected 200, got %d: %s", path, w.Code, w.Body.String())
	}
	var body struct {
		TenantID string `json:"tenant_id"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &body); err != nil {
		t.Fatalf("GET %s: decode: %v", path, err)
	}
	return body.TenantID
}

func TestBillingReads_NonAdminCannotNameAnotherTenant(t *testing.T) {
	router := overageScopeRouter(t, entities.RoleDeveloper)
	for _, path := range []string{"/overage?tenant_id=tenant-X", "/projected-charges?tenant_id=tenant-X"} {
		if got := getTenantID(t, router, path); got != "tenant-Y" {
			t.Errorf("GET %s answered for %q, want the caller's tenant-Y", path, got)
		}
	}
}

func TestBillingReads_NonAdminWithoutQueryGetsOwnTenant(t *testing.T) {
	router := overageScopeRouter(t, entities.RoleDeveloper)
	for _, path := range []string{"/overage", "/projected-charges"} {
		if got := getTenantID(t, router, path); got != "tenant-Y" {
			t.Errorf("GET %s answered for %q, want tenant-Y", path, got)
		}
	}
}

func TestBillingReads_AdminMayNameAnyTenant(t *testing.T) {
	router := overageScopeRouter(t, entities.RoleAdmin)
	for _, path := range []string{"/overage?tenant_id=tenant-X", "/projected-charges?tenant_id=tenant-X"} {
		if got := getTenantID(t, router, path); got != "tenant-X" {
			t.Errorf("GET %s answered for %q, want tenant-X", path, got)
		}
	}
}
