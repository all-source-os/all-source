package http //nolint:revive // package name intentionally matches directory

import (
	"errors"
	"fmt"
	"net/http"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/application/usecases/billing"
	"github.com/allsource/control-plane/internal/domain"
	"github.com/allsource/control-plane/internal/domain/entities"
)

// --- HAL response wrappers ---

type checkoutHALResponse struct {
	HALResource
	*usecases.CheckoutResult
}

type portalHALResponse struct {
	HALResource
	*usecases.PortalResult
}

type overageHALResponse struct {
	HALResource
	*usecases.OverageSummary
}

type projectedChargesHALResponse struct {
	HALResource
	*usecases.ProjectedCharges
}

// --- HAL link helpers ---

func billingLinks(tenantID string) map[string]Link {
	return map[string]Link{
		"self":              SelfLink("/api/v1/billing/checkout"),
		"portal":            NewLink("/api/v1/billing/portal", WithTitle("Customer Portal")),
		"overage":           NewLink(fmt.Sprintf("/api/v1/billing/overage?tenant_id=%s", tenantID), WithTitle("Overage Summary")),
		"projected-charges": NewLink(fmt.Sprintf("/api/v1/billing/projected-charges?tenant_id=%s", tenantID), WithTitle("Projected Charges")),
		"tenant":            NewLink(fmt.Sprintf("/api/v1/tenants/%s", tenantID), WithTitle("Tenant")),
	}
}

func portalLinks(tenantID string) map[string]Link {
	return map[string]Link{
		"self":    SelfLink("/api/v1/billing/portal"),
		"overage": NewLink(fmt.Sprintf("/api/v1/billing/overage?tenant_id=%s", tenantID), WithTitle("Overage Summary")),
		"tenant":  NewLink(fmt.Sprintf("/api/v1/tenants/%s", tenantID), WithTitle("Tenant")),
	}
}

func overageLinks(tenantID string) map[string]Link {
	return map[string]Link{
		"self":              SelfLink(fmt.Sprintf("/api/v1/billing/overage?tenant_id=%s", tenantID)),
		"enable":            NewLink("/api/v1/billing/overage/enable", WithTitle("Enable Overage")),
		"disable":           NewLink("/api/v1/billing/overage/disable", WithTitle("Disable Overage")),
		"projected-charges": NewLink(fmt.Sprintf("/api/v1/billing/projected-charges?tenant_id=%s", tenantID), WithTitle("Projected Charges")),
		"tenant":            NewLink(fmt.Sprintf("/api/v1/tenants/%s", tenantID), WithTitle("Tenant")),
	}
}

func projectedChargesLinks(tenantID string) map[string]Link {
	return map[string]Link{
		"self":    SelfLink(fmt.Sprintf("/api/v1/billing/projected-charges?tenant_id=%s", tenantID)),
		"overage": NewLink(fmt.Sprintf("/api/v1/billing/overage?tenant_id=%s", tenantID), WithTitle("Overage Summary")),
		"tenant":  NewLink(fmt.Sprintf("/api/v1/tenants/%s", tenantID), WithTitle("Tenant")),
	}
}

// --- Handler ---

// BillingHandler handles billing-related HTTP requests.
type BillingHandler struct {
	createCheckoutUC      *usecases.CreateCheckoutUseCase
	changePlanUC          *usecases.ChangePlanUseCase
	getPortalUC           *usecases.GetPortalUseCase
	getOverageSummaryUC   *usecases.GetOverageSummaryUseCase
	setOverageEnabledUC   *usecases.SetOverageEnabledUseCase
	getProjectedChargesUC *usecases.GetProjectedChargesUseCase
	getCatalogUC          *usecases.GetCatalogUseCase
	regionalCatalogs      map[string]*usecases.GetCatalogUseCase
	stripeCatalogs        map[string]*usecases.GetCatalogUseCase
	stripeCheckoutUC      *usecases.StripeCheckoutUseCase
	stripeDefaultCatalog  *usecases.GetCatalogUseCase
	stripeInvoices        *billing.StripeInvoicesUseCase
}

// WithStripeInvoices enables audited provider invoice reads for administrators.
func (h *BillingHandler) WithStripeInvoices(uc *billing.StripeInvoicesUseCase) *BillingHandler {
	h.stripeInvoices = uc
	return h
}

// GetStripeInvoices requires an administrator and retains Stripe cursor pagination.
func (h *BillingHandler) GetStripeInvoices(c *gin.Context) {
	if h.stripeInvoices == nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "Stripe invoices unavailable"})
		return
	}
	admin, err := GetAdminAuthContext(c)
	if err != nil {
		c.JSON(http.StatusUnauthorized, gin.H{"error": "admin authentication required"})
		return
	}
	page, err := h.stripeInvoices.Execute(c.Request.Context(), c.Query("starting_after"), admin.UserID)
	if err != nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "Stripe invoices unavailable"})
		return
	}
	c.Header("Cache-Control", "private, no-store")
	c.JSON(http.StatusOK, page)
}

// WithStripeCheckout switches new checkouts and the default catalog together.
func (h *BillingHandler) WithStripeCheckout(uc *usecases.StripeCheckoutUseCase) *BillingHandler {
	h.stripeCheckoutUC = uc
	h.stripeDefaultCatalog = h.stripeCatalogs["GBP"]
	return h
}

// WithStripeCatalogs provides a separate verification surface before cutover.
func (h *BillingHandler) WithStripeCatalogs(catalogs map[string]*usecases.GetCatalogUseCase) *BillingHandler {
	h.stripeCatalogs = catalogs
	return h
}

// GetStripeCatalog never falls back to Lemon Squeezy when Stripe is unavailable.
func (h *BillingHandler) GetStripeCatalog(c *gin.Context) {
	currency := c.Query("currency")
	uc := h.stripeCatalogs[currency]
	if uc == nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "Stripe pricing unavailable"})
		return
	}
	cat, err := uc.Execute(c.Request.Context(), time.Now())
	if err != nil || cat.Currency != currency {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "Stripe pricing unavailable"})
		return
	}
	c.Header("Cache-Control", "private, no-store")
	c.JSON(http.StatusOK, cat)
}

// WithRegionalCatalogs selects independently cached prices by currency.
func (h *BillingHandler) WithRegionalCatalogs(catalogs map[string]*usecases.GetCatalogUseCase) *BillingHandler {
	h.regionalCatalogs = catalogs
	return h
}

// NewBillingHandler creates a new BillingHandler.
func NewBillingHandler(
	createCheckoutUC *usecases.CreateCheckoutUseCase,
	changePlanUC *usecases.ChangePlanUseCase,
	getPortalUC *usecases.GetPortalUseCase,
	getOverageSummaryUC *usecases.GetOverageSummaryUseCase,
	setOverageEnabledUC *usecases.SetOverageEnabledUseCase,
	getProjectedChargesUC *usecases.GetProjectedChargesUseCase,
	getCatalogUC *usecases.GetCatalogUseCase,
) *BillingHandler {
	return &BillingHandler{
		createCheckoutUC:      createCheckoutUC,
		changePlanUC:          changePlanUC,
		getPortalUC:           getPortalUC,
		getOverageSummaryUC:   getOverageSummaryUC,
		setOverageEnabledUC:   setOverageEnabledUC,
		getProjectedChargesUC: getProjectedChargesUC,
		getCatalogUC:          getCatalogUC,
	}
}

// ChangePlan handles POST /api/v1/billing/change-plan — in-place plan change for
// an existing subscription (no new checkout). Scoped to the caller's tenant.
func (h *BillingHandler) ChangePlan(c *gin.Context) {
	if h.changePlanUC == nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "plan changes unavailable"})
		return
	}
	var req usecases.ChangePlanRequest
	if err := c.ShouldBindJSON(&req); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": err.Error()})
		return
	}
	if tid := c.GetString("auth_tenant_id"); tid != "" {
		req.TenantID = tid
	}
	result, err := h.changePlanUC.Execute(c.Request.Context(), req)
	if err != nil {
		h.handleBillingError(c, err)
		return
	}
	c.JSON(http.StatusOK, result)
}

// SubscriptionCurrency uses the authenticated tenant's existing subscription.
func (h *BillingHandler) SubscriptionCurrency(c *gin.Context) {
	if h.changePlanUC == nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "billing unavailable"})
		return
	}
	currency, err := h.changePlanUC.SubscriptionCurrency(c.Request.Context(), c.GetString("auth_tenant_id"))
	if err != nil {
		h.handleBillingError(c, err)
		return
	}
	provider, err := h.changePlanUC.SubscriptionProvider(c.GetString("auth_tenant_id"))
	if err != nil {
		h.handleBillingError(c, err)
		return
	}
	hasSubscription, err := h.changePlanUC.HasSubscription(c.GetString("auth_tenant_id"))
	if err != nil {
		h.handleBillingError(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"currency": currency, "provider": provider, "has_subscription": hasSubscription})
}

// GetCatalog handles GET /api/v1/billing/catalog — public pricing catalog read
// live from LemonSqueezy (the source of truth for charged prices). No auth: it
// only exposes public list prices. Returns an empty catalog if LS isn't
// configured, so the frontend can fall back to static config prices.
func (h *BillingHandler) GetCatalog(c *gin.Context) {
	if h.getCatalogUC == nil {
		c.JSON(http.StatusOK, usecases.Catalog{Currency: "USD", Tiers: nil})
		return
	}
	provider, currency := c.Query("provider"), c.Query("currency")
	uc, catalogs := h.getCatalogUC, h.regionalCatalogs
	if provider == "stripe" || (provider == "" && h.stripeDefaultCatalog != nil) {
		uc, catalogs = h.stripeCatalogs["GBP"], h.stripeCatalogs
	}
	if currency != "" && catalogs != nil {
		uc = catalogs[currency]
		if uc == nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"error": "pricing unavailable for currency"})
			return
		}
	}
	if uc == nil {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "pricing unavailable"})
		return
	}
	cat, err := uc.Execute(c.Request.Context(), time.Now())
	if err == nil && c.Query("currency") != "" && cat.Currency != "" && cat.Currency != c.Query("currency") {
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "pricing currency mismatch"})
		return
	}
	if err != nil {
		c.JSON(http.StatusInternalServerError, gin.H{"error": err.Error()})
		return
	}
	c.JSON(http.StatusOK, cat)
}

// CreateCheckout handles POST /api/v1/billing/checkout
func (h *BillingHandler) CreateCheckout(c *gin.Context) {
	var req usecases.CheckoutRequest
	if err := c.ShouldBindJSON(&req); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": err.Error()})
		return
	}
	// Scope checkout to the authenticated tenant — never trust the client-supplied
	// tenant_id. This is what makes the self-serve PermissionWrite gate safe: a
	// user can only ever create a checkout for their own tenant.
	if tid := c.GetString("auth_tenant_id"); tid != "" {
		req.TenantID = tid
	}

	var result *usecases.CheckoutResult
	var err error
	switch {
	case h.stripeCheckoutUC != nil:
		result, err = h.stripeCheckoutUC.Execute(c.Request.Context(), req, c.GetHeader("Idempotency-Key"))
	case h.createCheckoutUC != nil:
		result, err = h.createCheckoutUC.Execute(c.Request.Context(), req)
	default:
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "billing unavailable"})
		return
	}
	if err != nil {
		h.handleBillingError(c, err)
		return
	}

	c.JSON(http.StatusOK, checkoutHALResponse{
		HALResource:    HALResource{Links: billingLinks(req.TenantID)},
		CheckoutResult: result,
	})
}

// GetPortal handles GET /api/v1/billing/portal
func (h *BillingHandler) GetPortal(c *gin.Context) {
	// Prefer the authenticated tenant; fall back to the query param (admin tools).
	tenantID := c.GetString("auth_tenant_id")
	if tenantID == "" {
		tenantID = c.Query("tenant_id")
	}
	if tenantID == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "tenant_id query parameter is required"})
		return
	}

	result, err := h.getPortalUC.Execute(c.Request.Context(), tenantID)
	if errors.Is(err, usecases.ErrNoPortalSubscription) {
		c.JSON(http.StatusNotFound, gin.H{"error": "no billing subscription to manage"})
		return
	}
	if err != nil {
		h.handleBillingError(c, err)
		return
	}

	c.JSON(http.StatusOK, portalHALResponse{
		HALResource:  HALResource{Links: portalLinks(tenantID)},
		PortalResult: result,
	})
}

// billingTenant is the tenant an overage or projected-charges call acts on. Only
// an admin may name another tenant with ?tenant_id; every other caller gets the
// tenant its credential belongs to, whatever the query says.
func billingTenant(c *gin.Context) string {
	if role, _ := c.Get("auth_role"); role == entities.RoleAdmin {
		if tid := c.Query("tenant_id"); tid != "" {
			return tid
		}
	}
	return c.GetString("auth_tenant_id")
}

// GetOverage handles GET /api/v1/billing/overage
func (h *BillingHandler) GetOverage(c *gin.Context) {
	tenantID := billingTenant(c)
	if tenantID == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "tenant_id query parameter is required"})
		return
	}

	result, err := h.getOverageSummaryUC.Execute(tenantID)
	if err != nil {
		h.handleBillingError(c, err)
		return
	}

	c.JSON(http.StatusOK, overageHALResponse{
		HALResource:    HALResource{Links: overageLinks(tenantID)},
		OverageSummary: result,
	})
}

// EnableOverage handles POST /api/v1/billing/overage/enable
func (h *BillingHandler) EnableOverage(c *gin.Context) {
	tenantID := billingTenant(c)
	if tenantID == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "tenant_id query parameter is required"})
		return
	}

	result, err := h.setOverageEnabledUC.Execute(c.Request.Context(), tenantID, true)
	if err != nil {
		h.handleBillingError(c, err)
		return
	}

	c.JSON(http.StatusOK, overageHALResponse{
		HALResource:    HALResource{Links: overageLinks(tenantID)},
		OverageSummary: result,
	})
}

// DisableOverage handles POST /api/v1/billing/overage/disable
func (h *BillingHandler) DisableOverage(c *gin.Context) {
	tenantID := billingTenant(c)
	if tenantID == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "tenant_id query parameter is required"})
		return
	}

	result, err := h.setOverageEnabledUC.Execute(c.Request.Context(), tenantID, false)
	if err != nil {
		h.handleBillingError(c, err)
		return
	}

	c.JSON(http.StatusOK, overageHALResponse{
		HALResource:    HALResource{Links: overageLinks(tenantID)},
		OverageSummary: result,
	})
}

// GetProjectedCharges handles GET /api/v1/billing/projected-charges
func (h *BillingHandler) GetProjectedCharges(c *gin.Context) {
	tenantID := billingTenant(c)
	if tenantID == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "tenant_id query parameter is required"})
		return
	}

	result, err := h.getProjectedChargesUC.Execute(tenantID)
	if err != nil {
		h.handleBillingError(c, err)
		return
	}

	c.JSON(http.StatusOK, projectedChargesHALResponse{
		HALResource:      HALResource{Links: projectedChargesLinks(tenantID)},
		ProjectedCharges: result,
	})
}

// handleBillingError maps domain errors to HTTP status codes.
func (h *BillingHandler) handleBillingError(c *gin.Context, err error) {
	switch {
	case errors.Is(err, domain.ErrTenantNotFound):
		c.JSON(http.StatusNotFound, gin.H{"error": err.Error()})
	case errors.Is(err, usecases.ErrActiveSubscription):
		c.JSON(http.StatusConflict, gin.H{"error": err.Error(), "hint": "change the plan with POST /api/v1/billing/change-plan or open GET /api/v1/billing/portal"})
	default:
		c.JSON(http.StatusInternalServerError, gin.H{"error": err.Error()})
	}
}
