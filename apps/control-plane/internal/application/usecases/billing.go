package usecases

import (
	"context"
	"errors"
	"fmt"
	"log"
	"math"
	"strconv"
	"strings"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// Payment provider constants.
const (
	providerLemonSqueezy = "lemonsqueezy"
	providerStripe       = "stripe"
	yearlyPeriodAlias    = "yearly"
	intervalMonth        = "month"
	intervalYear         = "year"
	stripeStatusActive   = "active"
	statusPastDue        = "past_due"

	// monthlyBillingPeriod and annualBillingPeriod are the two canonical billing
	// period values — the suffix of a LEMON_SQUEEZY_VARIANT_MAP key
	// ("<tier>:<period>") and the value stored in subscription metadata.
	monthlyBillingPeriod = "monthly"
	annualBillingPeriod  = "annual"

	// defaultBillingPeriod is used when a checkout request omits the period.
	defaultBillingPeriod = monthlyBillingPeriod
)

// stripeOnelinkURL is where Managed Payments customers manage their orders when no
// Stripe Customer Portal session is available (https://docs.stripe.com/payments/managed-payments/how-it-works).
const stripeOnelinkURL = "https://link.com"

// StripePortalCreator opens a Stripe Billing Portal session for a customer.
type StripePortalCreator interface {
	CreateBillingPortalSession(ctx context.Context, customerID, returnURL string) (string, error)
}

func stripeManageURL(ctx context.Context, portal StripePortalCreator, returnURL, customerID string) string {
	if portal == nil || customerID == "" {
		return stripeOnelinkURL
	}
	portalURL, err := portal.CreateBillingPortalSession(ctx, customerID, returnURL)
	if err != nil {
		log.Printf("Stripe billing portal unavailable, falling back to Onelink: %v", err)
		return stripeOnelinkURL
	}
	return portalURL
}

// --- Billing DTOs (handler-facing) ---

// CheckoutRequest is the input for creating a billing checkout.
type CheckoutRequest struct {
	TenantID      string `json:"tenant_id" binding:"required"`
	Tier          string `json:"tier" binding:"required"`
	BillingPeriod string `json:"billing_period,omitempty"` // "monthly" (default) or "annual"/"yearly"
	Provider      string `json:"provider,omitempty"`       // "lemonsqueezy" (the only supported provider)
	Email         string `json:"email,omitempty"`
	Name          string `json:"name,omitempty"`
	RedirectURL   string `json:"redirect_url,omitempty"`
	Currency      string `json:"currency,omitempty"`
}

// CheckoutResult is the output of creating a billing checkout.
type CheckoutResult struct {
	CheckoutID  string `json:"checkout_id"`
	CheckoutURL string `json:"checkout_url"`
	TenantID    string `json:"tenant_id"`
	Tier        string `json:"tier"`
	Provider    string `json:"provider"`
	// IsPortal is true when CheckoutURL is the customer-portal "change plan" URL
	// returned because the tenant already has an active subscription (prevents a
	// duplicate subscription). The frontend redirects to it the same way.
	IsPortal bool `json:"is_portal,omitempty"`
}

// PortalResult is the output of getting the customer portal URL.
type PortalResult struct {
	PortalURL string `json:"portal_url"`
	TenantID  string `json:"tenant_id"`
}

// OverageSummary is the output of getting the overage summary.
type OverageSummary struct {
	TenantID       string  `json:"tenant_id"`
	Enabled        bool    `json:"enabled"`
	EventRate      float64 `json:"event_rate,omitempty"`
	QueryRate      float64 `json:"query_rate,omitempty"`
	EventsOverage  int64   `json:"events_overage"`
	QueriesOverage int64   `json:"queries_overage"`
	EventsQuota    int64   `json:"events_quota"`
	QueriesQuota   int64   `json:"queries_quota"`
	EventsUsed     int64   `json:"events_used"`
	QueriesUsed    int64   `json:"queries_used"`
}

// ProjectedCharges is the output of projected billing.
type ProjectedCharges struct {
	TenantID                string `json:"tenant_id"`
	Tier                    string `json:"tier"`
	EventsQuota             int64  `json:"events_quota"`
	QueriesQuota            int64  `json:"queries_quota"`
	EventsUsed              int64  `json:"events_used"`
	QueriesUsed             int64  `json:"queries_used"`
	ProjectedEvents         int64  `json:"projected_events"`
	ProjectedQueries        int64  `json:"projected_queries"`
	ProjectedOverageEvents  int64  `json:"projected_overage_events"`
	ProjectedOverageQueries int64  `json:"projected_overage_queries"`
	EstimatedChargeCents    int64  `json:"estimated_charge_cents"`
	OverageEnabled          bool   `json:"overage_enabled"`
}

// --- Use Cases ---

// CreateCheckoutUseCase creates a checkout for a tenant via LemonSqueezy.
type CreateCheckoutUseCase struct {
	tenantRepo   repositories.TenantRepository
	lsClient     clients.LemonSqueezyClient
	auditRepo    repositories.AuditRepository
	regional     clients.RegionalStores
	stripePortal StripePortalCreator
	stripeReturn string
}

// WithStripePortal routes Stripe subscribers to the Billing Portal instead of the Onelink fallback.
func (uc *CreateCheckoutUseCase) WithStripePortal(portal StripePortalCreator, returnURL string) *CreateCheckoutUseCase {
	uc.stripePortal = portal
	uc.stripeReturn = returnURL
	return uc
}

// WithRegionalStores selects the store matching the requested currency.
func (uc *CreateCheckoutUseCase) WithRegionalStores(stores clients.RegionalStores) *CreateCheckoutUseCase {
	uc.regional = stores
	return uc
}

// NewCreateCheckoutUseCase creates a new CreateCheckoutUseCase.
func NewCreateCheckoutUseCase(
	tenantRepo repositories.TenantRepository,
	lsClient clients.LemonSqueezyClient,
	auditRepo repositories.AuditRepository,
) *CreateCheckoutUseCase {
	return &CreateCheckoutUseCase{
		tenantRepo: tenantRepo,
		lsClient:   lsClient,
		auditRepo:  auditRepo,
	}
}

// ChangePlanUseCase changes the plan of an existing subscription in place (no
// new checkout, no duplicate subscription). It swaps the LemonSqueezy variant
// (prorated, works across products) and optimistically applies the new tier;
// the subscription_updated webhook later confirms.
type ChangePlanUseCase struct {
	tenantRepo   repositories.TenantRepository
	lsClient     clients.LemonSqueezyClient
	updateSubUC  *UpdateSubscriptionMetadataUseCase
	regional     clients.RegionalStores
	stripe       StripeSubscriptionReader
	stripePrices clients.VariantMap
}

// StripePlanManager verifies currency before changing a subscription.
type StripePlanManager interface {
	StripeSubscriptionReader
	Price(context.Context, string, string, string) (int64, error)
	ChangeSubscriptionPrice(context.Context, string, string, string) error
}

// WithStripe retains provider-specific handling for migrated subscriptions.
func (uc *ChangePlanUseCase) WithStripe(reader StripeSubscriptionReader, prices clients.VariantMap) *ChangePlanUseCase {
	uc.stripe = reader
	uc.stripePrices = prices
	return uc
}

// WithRegionalStores resolves existing subscriptions to their original store.
func (uc *ChangePlanUseCase) WithRegionalStores(stores clients.RegionalStores) *ChangePlanUseCase {
	uc.regional = stores
	return uc
}

// SubscriptionProvider returns an empty provider for tenants without an active subscription.
func (uc *ChangePlanUseCase) SubscriptionProvider(tenantID string) (string, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return "", err
	}
	sub := extractSubscription(tenant.Metadata)
	if !entities.SubscriptionIsActive(sub.Status) || sub.SubscriptionID == "" {
		return "", nil
	}
	if sub.PaymentProvider == "" {
		return providerLemonSqueezy, nil
	}
	return sub.PaymentProvider, nil
}

// HasSubscription reports whether the tenant has a provider subscription or customer, the same condition
// under which GetPortal can open a billing portal. A canceled subscription still counts.
func (uc *ChangePlanUseCase) HasSubscription(tenantID string) (bool, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return false, err
	}
	sub := extractSubscription(tenant.Metadata)
	return sub.SubscriptionID != "" || sub.CustomerID != "", nil
}

// SubscriptionCurrency follows the existing subscription rather than the visitor's location.
func (uc *ChangePlanUseCase) SubscriptionCurrency(ctx context.Context, tenantID string) (string, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return "", err
	}
	sub := extractSubscription(tenant.Metadata)
	if !entities.SubscriptionIsActive(sub.Status) || sub.SubscriptionID == "" {
		return "", nil
	}
	if sub.PaymentProvider == providerStripe {
		if uc.stripe == nil {
			return "", fmt.Errorf("stripe subscription unavailable")
		}
		current, err := uc.stripe.Subscription(ctx, sub.SubscriptionID)
		if err != nil || current == nil {
			return "", fmt.Errorf("stripe subscription unavailable")
		}
		currency := strings.ToUpper(current.Currency)
		if currency != currencyGBP && currency != currencyEUR && currency != currencyUSD {
			return "", fmt.Errorf("stripe currency unavailable")
		}
		return currency, nil
	}
	if uc.regional == nil {
		return uc.lsClient.GetStoreCurrency(ctx)
	}
	current, err := uc.lsClient.GetSubscription(ctx, sub.SubscriptionID)
	if err != nil {
		return "", err
	}
	if current == nil {
		return "", fmt.Errorf("subscription unavailable")
	}
	return uc.regional.CurrencyForSubscription(current)
}

// NewChangePlanUseCase constructs the change-plan use case.
func NewChangePlanUseCase(
	tenantRepo repositories.TenantRepository,
	lsClient clients.LemonSqueezyClient,
	updateSubUC *UpdateSubscriptionMetadataUseCase,
) *ChangePlanUseCase {
	return &ChangePlanUseCase{tenantRepo: tenantRepo, lsClient: lsClient, updateSubUC: updateSubUC}
}

// ChangePlanRequest is the input for an in-place plan change.
type ChangePlanRequest struct {
	TenantID      string `json:"tenant_id"`
	Tier          string `json:"tier" binding:"required"`
	BillingPeriod string `json:"billing_period,omitempty"` // "monthly" (default) or "annual"
}

// ChangePlanResult is the output of a plan change.
type ChangePlanResult struct {
	Tier           string `json:"tier"`
	SubscriptionID string `json:"subscription_id"`
}

// Execute swaps the tenant's active subscription to the requested tier+period.
func (uc *ChangePlanUseCase) Execute(ctx context.Context, req ChangePlanRequest) (*ChangePlanResult, error) {
	tenant, err := uc.tenantRepo.FindByID(req.TenantID)
	if err != nil {
		return nil, err
	}
	sub := extractSubscription(tenant.Metadata)
	if !entities.SubscriptionIsActive(sub.Status) || sub.SubscriptionID == "" {
		return nil, fmt.Errorf("no active subscription to change — start one via checkout")
	}
	if sub.PaymentProvider == providerStripe {
		return uc.changeStripePlan(ctx, req, sub)
	}
	if uc.lsClient == nil {
		return nil, fmt.Errorf("lemonsqueezy payment provider is not configured")
	}

	canonical := entities.MapRetiredTier(req.Tier)
	store := uc.lsClient
	if len(uc.regional) > 1 {
		current, fetchErr := uc.lsClient.GetSubscription(ctx, sub.SubscriptionID)
		if fetchErr != nil {
			return nil, fmt.Errorf("read subscription for plan change: %w", fetchErr)
		}
		if current == nil {
			return nil, fmt.Errorf("subscription unavailable for plan change")
		}
		var currency string
		currency, err = uc.regional.CurrencyForSubscription(current)
		if err == nil {
			store, err = uc.regional.ForCurrency(currency)
		}
		if err != nil {
			return nil, err
		}
	}
	variantStr, err := store.LookupVariantID(canonical, req.BillingPeriod)
	if err != nil {
		return nil, fmt.Errorf("resolve variant for tier %q period %q: %w", req.Tier, req.BillingPeriod, err)
	}
	variantID, err := strconv.Atoi(variantStr)
	if err != nil {
		return nil, fmt.Errorf("invalid variant id %q: %w", variantStr, err)
	}

	lsSub, err := uc.lsClient.UpdateSubscription(ctx, sub.SubscriptionID, variantID)
	if err != nil {
		return nil, fmt.Errorf("update subscription: %w", err)
	}

	// Optimistically apply the new tier so the dashboard reflects it immediately.
	period := req.BillingPeriod
	switch period {
	case "", monthlyBillingPeriod:
		period = monthlyBillingPeriod
	case yearlyPeriodAlias, annualBillingPeriod:
		period = annualBillingPeriod
	}
	// Atomic per-tenant upsert + bubble-up (race-safe; see UpsertSubscription).
	effective, _, err := uc.updateSubUC.UpsertSubscription(req.TenantID, sub.SubscriptionID, entities.SubscriptionRef{
		Tier:            canonical,
		Status:          stripeStatusActive,
		CustomerID:      strconv.Itoa(lsSub.CustomerID),
		BillingPeriod:   period,
		PaymentProvider: providerLemonSqueezy,
	})
	if err != nil {
		return nil, err
	}

	return &ChangePlanResult{Tier: effective, SubscriptionID: sub.SubscriptionID}, nil
}

func (uc *ChangePlanUseCase) changeStripePlan(ctx context.Context, req ChangePlanRequest, sub entities.SubscriptionMetadata) (*ChangePlanResult, error) {
	manager, ok := uc.stripe.(StripePlanManager)
	if !ok {
		return nil, fmt.Errorf("stripe plan changes unavailable")
	}
	current, err := manager.Subscription(ctx, sub.SubscriptionID)
	if err != nil || current == nil || current.Metadata["tenant_id"] != req.TenantID {
		return nil, fmt.Errorf("stripe subscription unavailable")
	}
	licensedItemID, err := stripeLicensedItemID(current, uc.stripePrices)
	if err != nil {
		return nil, fmt.Errorf("stripe subscription unavailable")
	}
	period := req.BillingPeriod
	if period == "" {
		period = monthlyBillingPeriod
	}
	if period == yearlyPeriodAlias {
		period = annualBillingPeriod
	}
	interval := intervalMonth
	if period == annualBillingPeriod {
		interval = intervalYear
	} else if period != monthlyBillingPeriod {
		return nil, fmt.Errorf("unsupported billing period")
	}
	tier := entities.MapRetiredTier(req.Tier)
	price := uc.stripePrices[tier+":"+period]
	if price == "" {
		return nil, fmt.Errorf("stripe price unavailable")
	}
	if _, err := manager.Price(ctx, price, current.Currency, interval); err != nil {
		return nil, fmt.Errorf("verify Stripe plan price: %w", err)
	}
	if err := manager.ChangeSubscriptionPrice(ctx, sub.SubscriptionID, licensedItemID, price); err != nil {
		return nil, fmt.Errorf("change Stripe plan: %w", err)
	}
	effective, _, err := uc.updateSubUC.UpsertSubscription(req.TenantID, sub.SubscriptionID, entities.SubscriptionRef{
		Tier:            tier,
		Status:          current.Status,
		CustomerID:      current.Customer,
		BillingPeriod:   period,
		PaymentProvider: "stripe",
	})
	if err != nil {
		return nil, err
	}
	return &ChangePlanResult{Tier: effective, SubscriptionID: sub.SubscriptionID}, nil
}

// Execute prevents a second checkout while an active subscription exists.
func (uc *CreateCheckoutUseCase) Execute(ctx context.Context, req CheckoutRequest) (*CheckoutResult, error) {
	// Verify tenant exists
	tenant, err := uc.tenantRepo.FindByID(req.TenantID)
	if err != nil {
		return nil, err
	}

	// Prevent duplicate subscriptions: a tenant that already has an active
	// subscription must CHANGE plan through the LemonSqueezy customer portal,
	// not create a second checkout. Return the portal URL instead.
	if uc.lsClient != nil {
		if sub := extractSubscription(tenant.Metadata); entities.SubscriptionIsActive(sub.Status) && sub.SubscriptionID != "" {
			if sub.PaymentProvider == providerStripe {
				return &CheckoutResult{TenantID: req.TenantID, Tier: sub.Tier, Provider: providerStripe, CheckoutURL: stripeManageURL(ctx, uc.stripePortal, uc.stripeReturn, sub.CustomerID), IsPortal: true}, nil
			}
			if portalURL, perr := uc.lsClient.GetCustomerPortalURL(ctx, sub.SubscriptionID); perr == nil && portalURL != "" {
				return &CheckoutResult{
					TenantID:    req.TenantID,
					Tier:        sub.Tier,
					Provider:    providerLemonSqueezy,
					CheckoutURL: portalURL,
					IsPortal:    true,
				}, nil
			}
			return nil, fmt.Errorf("existing subscription portal unavailable")
		}
	}

	provider := req.Provider
	if provider == "" {
		provider = providerLemonSqueezy
	}

	if provider != providerLemonSqueezy {
		return nil, fmt.Errorf("unsupported payment provider: %s", provider)
	}
	return uc.executeLemonSqueezy(ctx, req)
}

func (uc *CreateCheckoutUseCase) executeLemonSqueezy(ctx context.Context, req CheckoutRequest) (*CheckoutResult, error) {
	if uc.lsClient == nil {
		return nil, fmt.Errorf("lemonsqueezy payment provider is not configured")
	}

	// Canonicalize retired tier ids so an old "pro"/"growth" request still maps
	// to a live 011 variant during cutover, and resolve the right variant for
	// the requested billing period (monthly vs annual).
	canonicalTier := entities.MapRetiredTier(req.Tier)
	store := uc.lsClient
	if req.Currency != "" && uc.regional != nil {
		var err error
		store, err = uc.regional.ForCurrency(req.Currency)
		if err != nil {
			return nil, err
		}
	}
	if req.Currency != "" {
		currency, err := store.GetStoreCurrency(ctx)
		if err != nil || currency != req.Currency {
			return nil, fmt.Errorf("selected billing currency unavailable")
		}
	}
	variantID, err := store.LookupVariantID(canonicalTier, req.BillingPeriod)
	if err != nil {
		return nil, fmt.Errorf("resolve variant for tier %q period %q: %w", req.Tier, req.BillingPeriod, err)
	}

	period := req.BillingPeriod
	if period == "" {
		period = defaultBillingPeriod
	}

	checkoutReq := clients.CreateCheckoutRequest{
		VariantID: variantID,
		Email:     req.Email,
		Name:      req.Name,
		CustomData: map[string]string{
			"tenant_id":      req.TenantID,
			"tier":           canonicalTier,
			"billing_period": period,
		},
		RedirectURL: req.RedirectURL,
	}

	checkout, err := store.CreateCheckout(ctx, checkoutReq)
	if err != nil {
		return nil, fmt.Errorf("create checkout: %w", err)
	}

	uc.logCheckoutAudit(req.TenantID, providerLemonSqueezy)

	return &CheckoutResult{
		CheckoutID:  checkout.ID,
		CheckoutURL: checkout.URL,
		TenantID:    req.TenantID,
		Tier:        req.Tier,
		Provider:    providerLemonSqueezy,
	}, nil
}

func (uc *CreateCheckoutUseCase) logCheckoutAudit(tenantID, provider string) {
	auditEvent, _ := entities.NewAuditEvent("billing.checkout.created", "create", "POST", "/billing/checkout") //nolint:errcheck
	auditEvent.WithResource("tenant", tenantID).WithTenant(tenantID)
	auditEvent.AddMetadata("provider", provider)
	_ = uc.auditRepo.Log(auditEvent) //nolint:errcheck
}

// ErrNoPortalSubscription reports a tenant with neither a subscription nor a customer, so there is no portal to open.
var ErrNoPortalSubscription = errors.New("no billing subscription to manage")

// GetPortalUseCase retrieves the customer portal URL for a tenant.
type GetPortalUseCase struct {
	tenantRepo   repositories.TenantRepository
	lsClient     clients.LemonSqueezyClient
	stripePortal StripePortalCreator
	stripeReturn string
}

// WithStripePortal routes Stripe subscribers to the Billing Portal instead of the Onelink fallback.
func (uc *GetPortalUseCase) WithStripePortal(portal StripePortalCreator, returnURL string) *GetPortalUseCase {
	uc.stripePortal = portal
	uc.stripeReturn = returnURL
	return uc
}

// NewGetPortalUseCase creates a new GetPortalUseCase.
func NewGetPortalUseCase(
	tenantRepo repositories.TenantRepository,
	lsClient clients.LemonSqueezyClient,
) *GetPortalUseCase {
	return &GetPortalUseCase{
		tenantRepo: tenantRepo,
		lsClient:   lsClient,
	}
}

// Execute retrieves the customer portal URL for the given tenant.
func (uc *GetPortalUseCase) Execute(ctx context.Context, tenantID string) (*PortalResult, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return nil, err
	}

	sub := extractSubscription(tenant.Metadata)
	if sub.SubscriptionID == "" && sub.CustomerID == "" {
		return nil, ErrNoPortalSubscription
	}
	if sub.PaymentProvider == providerStripe {
		return &PortalResult{PortalURL: stripeManageURL(ctx, uc.stripePortal, uc.stripeReturn, sub.CustomerID), TenantID: tenantID}, nil
	}

	if uc.lsClient == nil {
		return nil, fmt.Errorf("lemonsqueezy provider not configured")
	}
	portalURL, err := uc.lsClient.GetCustomerPortalURL(ctx, sub.SubscriptionID)
	if err != nil {
		return nil, fmt.Errorf("get portal URL: %w", err)
	}

	return &PortalResult{
		PortalURL: portalURL,
		TenantID:  tenantID,
	}, nil
}

// GetOverageSummaryUseCase retrieves overage data from tenant metadata.
type GetOverageSummaryUseCase struct {
	tenantRepo repositories.TenantRepository
}

// NewGetOverageSummaryUseCase creates a new GetOverageSummaryUseCase.
func NewGetOverageSummaryUseCase(tenantRepo repositories.TenantRepository) *GetOverageSummaryUseCase {
	return &GetOverageSummaryUseCase{tenantRepo: tenantRepo}
}

// Execute retrieves the overage summary for the given tenant.
func (uc *GetOverageSummaryUseCase) Execute(tenantID string) (*OverageSummary, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return nil, err
	}

	overage := extractOverage(tenant.Metadata)
	quotas := extractQuotas(tenant.Metadata)

	return &OverageSummary{
		TenantID:       tenantID,
		Enabled:        overage.Enabled,
		EventRate:      overage.EventRate,
		QueryRate:      overage.QueryRate,
		EventsOverage:  overage.EventsOverage,
		QueriesOverage: overage.QueriesOverage,
		EventsQuota:    quotas.EventsQuota,
		QueriesQuota:   quotas.QueriesQuota,
		EventsUsed:     quotas.EventsUsed,
		QueriesUsed:    quotas.QueriesUsed,
	}, nil
}

// StripeOverageManager adds and removes the metered overage item on a Stripe subscription.
type StripeOverageManager interface {
	AddSubscriptionItem(ctx context.Context, subID, priceID string) (string, error)
	RemoveSubscriptionItem(ctx context.Context, itemID string) error
}

// SetOverageEnabledUseCase enables or disables hybrid pricing for a tenant.
type SetOverageEnabledUseCase struct {
	tenantRepo    repositories.TenantRepository
	auditRepo     repositories.AuditRepository
	stripe        StripeOverageManager
	stripePriceID string
}

// WithStripeOverage attaches the metered overage price used for Stripe subscriptions.
func (uc *SetOverageEnabledUseCase) WithStripeOverage(manager StripeOverageManager, priceID string) *SetOverageEnabledUseCase {
	uc.stripe = manager
	uc.stripePriceID = priceID
	return uc
}

// NewSetOverageEnabledUseCase creates a new SetOverageEnabledUseCase.
func NewSetOverageEnabledUseCase(
	tenantRepo repositories.TenantRepository,
	auditRepo repositories.AuditRepository,
) *SetOverageEnabledUseCase {
	return &SetOverageEnabledUseCase{
		tenantRepo: tenantRepo,
		auditRepo:  auditRepo,
	}
}

// Execute enables or disables overage for the given tenant. For a Stripe subscription
// the metered item is added or removed first; the flag is stored only if that succeeds.
func (uc *SetOverageEnabledUseCase) Execute(ctx context.Context, tenantID string, enabled bool) (*OverageSummary, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return nil, err
	}

	if tenant.Metadata == nil {
		tenant.Metadata = make(map[string]interface{})
	}

	overage := extractOverage(tenant.Metadata)
	sub := extractSubscription(tenant.Metadata)
	var addedItemID string
	if enabled && sub.PaymentProvider == providerStripe && overage.StripeMeteredItemID == "" {
		if uc.stripe == nil || uc.stripePriceID == "" {
			return nil, fmt.Errorf("stripe overage is not configured")
		}
		if !entities.SubscriptionIsActive(sub.Status) || sub.SubscriptionID == "" {
			return nil, fmt.Errorf("no active Stripe subscription for overage")
		}
		addedItemID, err = uc.stripe.AddSubscriptionItem(ctx, sub.SubscriptionID, uc.stripePriceID)
		if err != nil {
			return nil, fmt.Errorf("add Stripe overage item: %w", err)
		}
		overage.StripeMeteredItemID = addedItemID
	}
	if !enabled && overage.StripeMeteredItemID != "" {
		if uc.stripe == nil {
			return nil, fmt.Errorf("stripe overage is not configured")
		}
		if err := uc.stripe.RemoveSubscriptionItem(ctx, overage.StripeMeteredItemID); err != nil {
			return nil, fmt.Errorf("remove Stripe overage item: %w", err)
		}
		overage.StripeMeteredItemID = ""
	}

	overage.Enabled = enabled
	tenant.Metadata["overage"] = &overage

	if err := uc.tenantRepo.Update(tenant); err != nil {
		if addedItemID != "" {
			// Best-effort rollback: a leftover item would be added again on retry.
			if rbErr := uc.stripe.RemoveSubscriptionItem(ctx, addedItemID); rbErr != nil {
				log.Printf("billing: tenant %s: rollback of Stripe overage item %s failed, item left on subscription: %v", tenantID, addedItemID, rbErr)
			}
		}
		return nil, err
	}

	action := "disabled"
	if enabled {
		action = "enabled"
	}
	auditEvent, _ := entities.NewAuditEvent("billing.overage."+action, "update", "POST", "/billing/overage") //nolint:errcheck
	auditEvent.WithResource("tenant", tenantID).WithTenant(tenantID)
	_ = uc.auditRepo.Log(auditEvent) //nolint:errcheck

	quotas := extractQuotas(tenant.Metadata)

	return &OverageSummary{
		TenantID:       tenantID,
		Enabled:        overage.Enabled,
		EventRate:      overage.EventRate,
		QueryRate:      overage.QueryRate,
		EventsOverage:  overage.EventsOverage,
		QueriesOverage: overage.QueriesOverage,
		EventsQuota:    quotas.EventsQuota,
		QueriesQuota:   quotas.QueriesQuota,
		EventsUsed:     quotas.EventsUsed,
		QueriesUsed:    quotas.QueriesUsed,
	}, nil
}

// GetProjectedChargesUseCase calculates projected charges based on current usage rate.
type GetProjectedChargesUseCase struct {
	tenantRepo repositories.TenantRepository
}

// NewGetProjectedChargesUseCase creates a new GetProjectedChargesUseCase.
func NewGetProjectedChargesUseCase(tenantRepo repositories.TenantRepository) *GetProjectedChargesUseCase {
	return &GetProjectedChargesUseCase{tenantRepo: tenantRepo}
}

// Execute projects end-of-period charges for the given tenant.
func (uc *GetProjectedChargesUseCase) Execute(tenantID string) (*ProjectedCharges, error) {
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return nil, err
	}

	sub := extractSubscription(tenant.Metadata)
	quotas := extractQuotas(tenant.Metadata)
	overage := extractOverage(tenant.Metadata)

	// Linear projection: assume usage doubles by end of period
	projectedEvents := quotas.EventsUsed * 2
	projectedQueries := quotas.QueriesUsed * 2

	var projectedOverageEvents, projectedOverageQueries int64
	if projectedEvents > quotas.EventsQuota && quotas.EventsQuota > 0 {
		projectedOverageEvents = projectedEvents - quotas.EventsQuota
	}
	if projectedQueries > quotas.QueriesQuota && quotas.QueriesQuota > 0 {
		projectedOverageQueries = projectedQueries - quotas.QueriesQuota
	}

	var estimatedChargeCents int64
	if overage.Enabled {
		eventCharge := float64(projectedOverageEvents) * overage.EventRate
		queryCharge := float64(projectedOverageQueries) * overage.QueryRate
		estimatedChargeCents = int64(math.Ceil(eventCharge + queryCharge))
	}

	return &ProjectedCharges{
		TenantID:                tenantID,
		Tier:                    sub.Tier,
		EventsQuota:             quotas.EventsQuota,
		QueriesQuota:            quotas.QueriesQuota,
		EventsUsed:              quotas.EventsUsed,
		QueriesUsed:             quotas.QueriesUsed,
		ProjectedEvents:         projectedEvents,
		ProjectedQueries:        projectedQueries,
		ProjectedOverageEvents:  projectedOverageEvents,
		ProjectedOverageQueries: projectedOverageQueries,
		EstimatedChargeCents:    estimatedChargeCents,
		OverageEnabled:          overage.Enabled,
	}, nil
}

// --- Metadata extraction helpers ---

func extractSubscription(metadata map[string]interface{}) entities.SubscriptionMetadata {
	if metadata == nil {
		return entities.SubscriptionMetadata{}
	}
	raw, ok := metadata["subscription"]
	if !ok {
		return entities.SubscriptionMetadata{}
	}
	switch v := raw.(type) {
	case *entities.SubscriptionMetadata:
		return *v
	case entities.SubscriptionMetadata:
		return v
	case map[string]interface{}:
		return subscriptionFromMap(v)
	default:
		return entities.SubscriptionMetadata{}
	}
}

// extractSubscriptionsMap reads the tracked per-subscription set
// (TenantBillingMetadata.Subscriptions) from tenant metadata, tolerating both
// the typed value and the JSON-decoded map form.
// strVal reads a string value from a metadata map, returning "" when absent or
// not a string.
func strVal(m map[string]interface{}, key string) string {
	if v, ok := m[key].(string); ok {
		return v
	}
	return ""
}

func extractSubscriptionsMap(metadata map[string]interface{}) map[string]entities.SubscriptionRef {
	if metadata == nil {
		return nil
	}
	switch v := metadata["subscriptions"].(type) {
	case map[string]entities.SubscriptionRef:
		return v
	case map[string]interface{}:
		out := make(map[string]entities.SubscriptionRef, len(v))
		for id, item := range v {
			m, ok := item.(map[string]interface{})
			if !ok {
				continue
			}
			out[id] = entities.SubscriptionRef{
				Tier:            strVal(m, "tier"),
				Status:          strVal(m, "status"),
				CustomerID:      strVal(m, "customer_id"),
				BillingPeriod:   strVal(m, "billing_period"),
				PaymentProvider: strVal(m, "payment_provider"),
			}
		}
		return out
	default:
		return nil
	}
}

func extractQuotas(metadata map[string]interface{}) entities.QuotaMetadata {
	if metadata == nil {
		return entities.QuotaMetadata{}
	}
	raw, ok := metadata["quotas"]
	if !ok {
		return entities.QuotaMetadata{}
	}
	switch v := raw.(type) {
	case *entities.QuotaMetadata:
		return *v
	case entities.QuotaMetadata:
		return v
	case map[string]interface{}:
		return quotasFromMap(v)
	default:
		return entities.QuotaMetadata{}
	}
}

func extractOverage(metadata map[string]interface{}) entities.OverageMetadata {
	if metadata == nil {
		return entities.OverageMetadata{}
	}
	raw, ok := metadata["overage"]
	if !ok {
		return entities.OverageMetadata{}
	}
	switch v := raw.(type) {
	case *entities.OverageMetadata:
		return *v
	case entities.OverageMetadata:
		return v
	case map[string]interface{}:
		return overageFromMap(v)
	default:
		return entities.OverageMetadata{}
	}
}

func subscriptionFromMap(m map[string]interface{}) entities.SubscriptionMetadata {
	s := entities.SubscriptionMetadata{}
	if v, ok := m["subscription_id"].(string); ok {
		s.SubscriptionID = v
	}
	if v, ok := m["subscription_item_id"].(string); ok {
		s.SubscriptionItemID = v
	}
	if v, ok := m["customer_id"].(string); ok {
		s.CustomerID = v
	}
	if v, ok := m["status"].(string); ok {
		s.Status = v
	}
	if v, ok := m["tier"].(string); ok {
		s.Tier = v
	}
	if v, ok := m["payment_provider"].(string); ok {
		s.PaymentProvider = v
	}
	if v, ok := m["billing_period"].(string); ok {
		s.BillingPeriod = v
	}
	return s
}

func quotasFromMap(m map[string]interface{}) entities.QuotaMetadata {
	q := entities.QuotaMetadata{}
	if v, ok := m["events_quota"].(float64); ok {
		q.EventsQuota = int64(v)
	}
	if v, ok := m["queries_quota"].(float64); ok {
		q.QueriesQuota = int64(v)
	}
	if v, ok := m["events_used"].(float64); ok {
		q.EventsUsed = int64(v)
	}
	if v, ok := m["queries_used"].(float64); ok {
		q.QueriesUsed = int64(v)
	}
	if v, ok := m["x402_allowance"].(float64); ok {
		q.X402Allowance = int64(v)
	}
	if v, ok := m["x402_used"].(float64); ok {
		q.X402Used = int64(v)
	}
	if v, ok := m["extraction_tokens_quota"].(float64); ok {
		q.ExtractionTokensQuota = int64(v)
	}
	if v, ok := m["extraction_tokens_used"].(float64); ok {
		q.ExtractionTokensUsed = int64(v)
	}
	if v, ok := m["retention_days"].(float64); ok {
		q.RetentionDays = int64(v)
	}
	if v, ok := m["egress_bytes_quota"].(float64); ok {
		q.EgressBytesQuota = int64(v)
	}
	if v, ok := m["max_streams"].(float64); ok {
		q.MaxStreams = int64(v)
	}
	if v, ok := m["mcp_scope"].(string); ok {
		q.MCPScope = v
	}
	return q
}

func overageFromMap(m map[string]interface{}) entities.OverageMetadata {
	o := entities.OverageMetadata{}
	if v, ok := m["enabled"].(bool); ok {
		o.Enabled = v
	}
	if v, ok := m["event_rate"].(float64); ok {
		o.EventRate = v
	}
	if v, ok := m["query_rate"].(float64); ok {
		o.QueryRate = v
	}
	if v, ok := m["events_overage"].(float64); ok {
		o.EventsOverage = int64(v)
	}
	if v, ok := m["queries_overage"].(float64); ok {
		o.QueriesOverage = int64(v)
	}
	if v, ok := m["last_reported_events"].(float64); ok {
		o.LastReportedEvents = int64(v)
	}
	if v, ok := m["last_reported_queries"].(float64); ok {
		o.LastReportedQueries = int64(v)
	}
	return o
}
