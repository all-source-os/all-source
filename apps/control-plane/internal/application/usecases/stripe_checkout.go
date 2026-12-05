package usecases

import (
	"context"
	"crypto/sha256"
	"fmt"
	"strings"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// StripeCheckoutProvider must verify the selected price before creating checkout.
type StripeCheckoutProvider interface {
	Price(context.Context, string, string, string) (int64, error)
	Create(context.Context, clients.StripeCheckoutRequest) (*clients.StripeCheckoutSession, error)
}

// StripeCheckoutUseCase rejects active subscriptions to prevent duplicate billing.
type StripeCheckoutUseCase struct {
	tenants    repositories.TenantRepository
	provider   StripeCheckoutProvider
	prices     clients.VariantMap
	successURL string
	cancelURL  string
}

// NewStripeCheckoutUseCase requires trusted server-side redirect URLs.
func NewStripeCheckoutUseCase(tenants repositories.TenantRepository, provider StripeCheckoutProvider, prices clients.VariantMap, successURL, cancelURL string) *StripeCheckoutUseCase {
	return &StripeCheckoutUseCase{tenants: tenants, provider: provider, prices: prices, successURL: successURL, cancelURL: cancelURL}
}

// Execute scopes the provider idempotency key to the tenant and checkout attempt.
func (uc *StripeCheckoutUseCase) Execute(ctx context.Context, req CheckoutRequest, attempt string) (*CheckoutResult, error) {
	if uc.provider == nil || len(attempt) < 16 || len(attempt) > 128 {
		return nil, fmt.Errorf("checkout attempt unavailable")
	}
	tenant, err := uc.tenants.FindByID(req.TenantID)
	if err != nil {
		return nil, err
	}
	sub := extractSubscription(tenant.Metadata)
	if entities.SubscriptionIsActive(sub.Status) && sub.SubscriptionID != "" {
		return nil, fmt.Errorf("active subscription must be managed before starting another")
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
	priceID := uc.prices[tier+":"+period]
	currency := strings.ToUpper(req.Currency)
	if priceID == "" || (currency != currencyGBP && currency != currencyEUR && currency != currencyUSD) {
		return nil, fmt.Errorf("billing price unavailable")
	}
	if _, err := uc.provider.Price(ctx, priceID, currency, interval); err != nil {
		return nil, fmt.Errorf("verify Stripe price: %w", err)
	}
	key := sha256.Sum256([]byte(req.TenantID + "\x00" + attempt))
	session, err := uc.provider.Create(ctx, clients.StripeCheckoutRequest{PriceID: priceID, Currency: currency, TenantID: req.TenantID, Email: req.Email, SuccessURL: uc.successURL, CancelURL: uc.cancelURL, IdempotencyKey: fmt.Sprintf("%x", key)})
	if err != nil {
		return nil, err
	}
	if session == nil || session.ID == "" || session.URL == "" {
		return nil, fmt.Errorf("stripe checkout unavailable")
	}
	return &CheckoutResult{CheckoutID: session.ID, CheckoutURL: session.URL, TenantID: req.TenantID, Tier: tier, Provider: providerStripe}, nil
}
