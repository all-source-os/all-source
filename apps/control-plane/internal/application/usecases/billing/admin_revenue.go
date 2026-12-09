package billing

import (
	"context"
	"fmt"
	"sort"
	"time"

	"github.com/allsource/control-plane/internal/application/dto"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
)

// Subscription status and tier constants used across billing logic.
const (
	statusPastDue = "past_due"
	tierFree      = "free"
)

// Revenue is valued from TierPriceMap in USD for every provider; subscriptions
// are not converted from their billing currency, so the response says so.
const (
	revenueCurrency    = "USD"
	revenueBasisList   = "list_price"
	unknownProviderKey = "unknown"
)

// TierPriceMap maps Stripe subscription tiers to their monthly USD list price in
// cents (approved Stripe catalog, docs/runbooks/STRIPE_BILLING_MIGRATION.md).
// Keyed by canonical tiers plus retired aliases for historical rows.
var TierPriceMap = map[string]int{
	tierFree:     0,
	"self-host":  0,
	"indie":      2499,  // $24.99/mo
	"studio":     10499, // $104.99/mo
	"scale":      39999, // $399.99/mo
	"enterprise": 0,     // negotiated; not derivable from a flat price
	// Retired 010 tiers — kept for historical revenue rows.
	"starter": 1900,
	"pro":     2900, // $29/mo
	"growth":  7900,
	"team":    9900, // $99/mo
}

// TierAnnualPriceMap maps Stripe canonical tiers to their USD list price per year
// in cents. An annual subscription contributes one twelfth of this to MRR.
var TierAnnualPriceMap = map[string]int{
	"indie":  23999,  // $239.99/yr
	"studio": 100799, // $1,007.99/yr
	"scale":  383999, // $3,839.99/yr
}

// lemonSqueezyTierPriceMap holds the pre-Stripe list prices that Lemon Squeezy
// subscribers are still billed at. Every provider other than Stripe is valued here.
var lemonSqueezyTierPriceMap = map[string]int{
	tierFree:     0,
	"self-host":  0,
	"indie":      1900,  // $19/mo
	"studio":     7900,  // $79/mo
	"scale":      29900, // $299/mo
	"enterprise": 0,
	"starter":    1900,
	"pro":        2900,
	"growth":     7900,
	"team":       9900,
}

const stripeRevenueProvider = "stripe"

// monthlyEquivalentCents is the MRR contribution of one subscription in cents.
// Stripe subscribers use the Stripe catalog; Lemon Squeezy subscribers keep the
// list price they were sold at. Lemon Squeezy has no annual price here, so an
// annual subscription on it counts at the monthly price, as before the split.
func monthlyEquivalentCents(tier, billingPeriod, provider string) float64 {
	if provider != stripeRevenueProvider {
		return float64(lemonSqueezyTierPriceMap[tier])
	}
	if isAnnualPeriod(billingPeriod) {
		if annual, ok := TierAnnualPriceMap[tier]; ok {
			return float64(annual) / 12
		}
	}
	return float64(TierPriceMap[tier])
}

// monthlyPriceCents is the monthly list price in cents of tier on provider.
func monthlyPriceCents(tier, provider string) int {
	if provider == stripeRevenueProvider {
		return TierPriceMap[tier]
	}
	return lemonSqueezyTierPriceMap[tier]
}

func isAnnualPeriod(period string) bool {
	return period == "annual" || period == "yearly" || period == "year"
}

// TenantPlan returns a tenant's subscription tier, status and list price in
// US dollars per month. An enterprise price is negotiated, so it reads as 0.
func TenantPlan(t *entities.Tenant) (tier, status string, monthlyUSD float64) {
	sub := extractSubscriptionEntity(t.Metadata)
	tier = sub.Tier
	if tier == "" {
		tier = tierFree
	}
	return tier, sub.Status, float64(monthlyPriceCents(tier, sub.PaymentProvider)) / 100.0
}

// AdminRevenueUseCase computes revenue metrics from subscription data.
type AdminRevenueUseCase struct {
	tenantRepo    repositories.TenantRepository
	auditRepo     repositories.AuditRepository
	multiCurrency bool
}

// WithMultiCurrency disables USD-only estimates when multiple currencies may exist.
func (uc *AdminRevenueUseCase) WithMultiCurrency(enabled bool) *AdminRevenueUseCase {
	uc.multiCurrency = enabled
	return uc
}

// NewAdminRevenueUseCase creates a new AdminRevenueUseCase.
func NewAdminRevenueUseCase(
	tenantRepo repositories.TenantRepository,
	auditRepo repositories.AuditRepository,
) *AdminRevenueUseCase {
	return &AdminRevenueUseCase{
		tenantRepo: tenantRepo,
		auditRepo:  auditRepo,
	}
}

// Execute computes revenue metrics for the given time range.
func (uc *AdminRevenueUseCase) Execute(ctx context.Context, req dto.AdminRevenueRequest, adminUserID string) (*dto.AdminRevenueResponse, error) {
	if uc.multiCurrency {
		return nil, fmt.Errorf("multi-currency revenue reporting is unavailable")
	}
	months := rangeToMonths(req.Range)

	tenants, err := uc.tenantRepo.FindAll()
	if err != nil {
		return nil, fmt.Errorf("find tenants: %w", err)
	}

	result := uc.calculateRevenue(tenants, months)
	result.Period = req.Range

	// Audit log
	auditEvent, _ := entities.NewAuditEvent("admin.billing.revenue.query", "query", "GET", "/api/v1/admin/billing/revenue") //nolint:errcheck
	auditEvent.WithUser(adminUserID, "").WithResource("revenue", "")
	auditEvent.AddMetadata("range", req.Range)
	_ = uc.auditRepo.Log(auditEvent) //nolint:errcheck

	return result, nil
}

// calculateRevenue computes MRR, ARR, growth, and churn from tenant subscription data.
// This is a pure function suitable for unit testing.
func (uc *AdminRevenueUseCase) calculateRevenue(tenants []*entities.Tenant, months int) *dto.AdminRevenueResponse {
	return CalculateRevenueMetrics(tenants, months)
}

// CalculateRevenueMetrics computes MRR, ARR, growth, and churn from tenant subscription data.
// Exported for unit testing.
func CalculateRevenueMetrics(tenants []*entities.Tenant, months int) *dto.AdminRevenueResponse {
	now := time.Now()
	cutoff := now.AddDate(0, -months, 0)

	// Current active subscriptions for MRR
	var activeCount int
	var mrrCents float64
	tierStats := make(map[string]dto.TierStats)
	byProviderCents := make(map[string]float64)
	byProviderSubs := make(map[string]int)
	var canceledInPeriod int
	var totalAtPeriodStart int

	for _, t := range tenants {
		sub := extractSubscriptionEntity(t.Metadata)
		tier := sub.Tier
		if tier == "" {
			tier = tierFree
		}

		price := monthlyEquivalentCents(tier, sub.BillingPeriod, sub.PaymentProvider)

		// Track tier stats for currently active/past_due subs
		switch sub.Status {
		case "active", statusPastDue, "trialing", "":
			activeCount++
			mrrCents += price
			stats := tierStats[tier]
			stats.Count++
			stats.Revenue += price / 100.0
			tierStats[tier] = stats

			provider := sub.PaymentProvider
			if provider == "" {
				provider = unknownProviderKey
			}
			byProviderCents[provider] += price
			byProviderSubs[provider]++
		}

		// Count churn: subscriptions that ended/canceled within the period
		if sub.SubscriptionEndsAt != nil && sub.SubscriptionEndsAt.After(cutoff) && sub.SubscriptionEndsAt.Before(now) {
			canceledInPeriod++
		}

		// Estimate subscribers at period start (active + those who churned)
		if t.CreatedAt.Before(cutoff) {
			if sub.Status == "active" || sub.Status == statusPastDue || sub.Status == "trialing" || sub.Status == "" {
				totalAtPeriodStart++
			}
			if sub.SubscriptionEndsAt != nil && sub.SubscriptionEndsAt.After(cutoff) {
				totalAtPeriodStart++
			}
		}
	}

	mrr := mrrCents / 100.0
	arr := mrr * 12.0

	byProvider := make(map[string]dto.ProviderRevenue, len(byProviderCents))
	for provider, cents := range byProviderCents {
		providerMRR := cents / 100.0
		byProvider[provider] = dto.ProviderRevenue{
			MRR:         providerMRR,
			ARR:         providerMRR * 12.0,
			Subscribers: byProviderSubs[provider],
		}
	}

	// Growth rate: (current - start) / start * 100
	var growthRate float64
	if totalAtPeriodStart > 0 {
		growthRate = float64(activeCount-totalAtPeriodStart) / float64(totalAtPeriodStart) * 100.0
	}

	// Churn rate: canceled in period / total at period start * 100
	var churnRate float64
	if totalAtPeriodStart > 0 {
		churnRate = float64(canceledInPeriod) / float64(totalAtPeriodStart) * 100.0
	}

	// Build monthly breakdown
	breakdown := buildMonthlyBreakdown(tenants, months)

	return &dto.AdminRevenueResponse{
		MRR:        mrr,
		ARR:        arr,
		GrowthRate: growthRate,
		ChurnRate:  churnRate,
		Currency:   revenueCurrency,
		Basis:      revenueBasisList,
		ByProvider: byProvider,
		Breakdown:  breakdown,
		TierStats:  tierStats,
	}
}

// buildMonthlyBreakdown builds per-month revenue data.
func buildMonthlyBreakdown(tenants []*entities.Tenant, months int) []dto.RevenueBreakdown {
	now := time.Now()
	var breakdown []dto.RevenueBreakdown

	for i := months - 1; i >= 0; i-- {
		monthStart := time.Date(now.Year(), now.Month()-time.Month(i), 1, 0, 0, 0, 0, time.UTC)
		monthEnd := monthStart.AddDate(0, 1, 0)
		period := monthStart.Format("2006-01")

		var revenue float64
		var subscribers int
		var newCustomers int
		var churned int

		for _, t := range tenants {
			sub := extractSubscriptionEntity(t.Metadata)
			tier := sub.Tier
			if tier == "" {
				tier = tierFree
			}

			// Was this tenant active during this month?
			createdBefore := t.CreatedAt.Before(monthEnd)
			notEndedYet := sub.SubscriptionEndsAt == nil || sub.SubscriptionEndsAt.After(monthStart)

			if createdBefore && notEndedYet {
				price := monthlyEquivalentCents(tier, sub.BillingPeriod, sub.PaymentProvider)
				revenue += price / 100.0
				subscribers++
			}

			// New customer this month?
			if !t.CreatedAt.Before(monthStart) && t.CreatedAt.Before(monthEnd) {
				newCustomers++
			}

			// Churned this month?
			if sub.SubscriptionEndsAt != nil && !sub.SubscriptionEndsAt.Before(monthStart) && sub.SubscriptionEndsAt.Before(monthEnd) {
				churned++
			}
		}

		breakdown = append(breakdown, dto.RevenueBreakdown{
			Period:       period,
			Revenue:      revenue,
			Subscribers:  subscribers,
			NewCustomers: newCustomers,
			Churned:      churned,
		})
	}

	sort.Slice(breakdown, func(i, j int) bool {
		return breakdown[i].Period < breakdown[j].Period
	})

	return breakdown
}

// extractSubscriptionEntity extracts subscription metadata from a tenant.
func extractSubscriptionEntity(metadata map[string]interface{}) entities.SubscriptionMetadata {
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

// rangeToMonths converts a range string to a number of months.
func rangeToMonths(r string) int {
	switch r {
	case "90d":
		return 3
	case "1y":
		return 12
	default: // "30d" or anything else
		return 1
	}
}
