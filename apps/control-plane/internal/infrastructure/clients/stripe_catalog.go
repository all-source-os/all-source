package clients

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
)

const (
	billingCurrencyEUR   = "EUR"
	billingCurrencyGBP   = "GBP"
	billingCurrencyUSD   = "USD"
	billingIntervalMonth = "month"
	billingIntervalYear  = "year"
	stripeCurrencyEUR    = "eur"
)

// StripeCatalog binds a fixed currency to the configured recurring prices.
type StripeCatalog struct {
	stripe   *StripeManagedCheckout
	currency string
	prices   VariantMap
}

// NewStripeCatalog rejects incomplete and ambiguous tier-to-price maps.
func NewStripeCatalog(stripe *StripeManagedCheckout, currency string, prices VariantMap) (*StripeCatalog, error) {
	currency = strings.ToUpper(currency)
	if stripe == nil || (currency != billingCurrencyGBP && currency != billingCurrencyEUR && currency != billingCurrencyUSD) {
		return nil, fmt.Errorf("invalid Stripe catalog configuration")
	}
	copyPrices := make(VariantMap, len(prices))
	seen := map[string]bool{}
	for _, tier := range []string{"indie", "studio", "scale"} {
		for _, period := range []string{"monthly", "annual"} {
			key := tier + ":" + period
			id := prices[key]
			if !strings.HasPrefix(id, "price_") || strings.ContainsAny(id, "/?#") || seen[id] {
				return nil, fmt.Errorf("invalid Stripe price for %s", key)
			}
			seen[id] = true
			copyPrices[key] = id
		}
	}
	if len(prices) != len(copyPrices) {
		return nil, fmt.Errorf("unexpected Stripe price mapping")
	}
	return &StripeCatalog{stripe: stripe, currency: currency, prices: copyPrices}, nil
}

// ParseStripePriceMap requires NewStripeCatalog validation before use.
func ParseStripePriceMap(raw string) (VariantMap, error) {
	var prices VariantMap
	if err := json.Unmarshal([]byte(raw), &prices); err != nil {
		return nil, fmt.Errorf("invalid Stripe price map: %w", err)
	}
	return prices, nil
}

// GetStoreCurrency returns the currency bound at construction.
func (s *StripeCatalog) GetStoreCurrency(context.Context) (string, error) { return s.currency, nil }

// GetStoreID distinguishes cached catalogs for each currency.
func (s *StripeCatalog) GetStoreID() string { return "stripe:" + s.currency }

// VariantMap returns a copy so callers cannot alter the configured mapping.
func (s *StripeCatalog) VariantMap() VariantMap {
	copyPrices := make(VariantMap, len(s.prices))
	for key, id := range s.prices {
		copyPrices[key] = id
	}
	return copyPrices
}

// LookupVariantID never substitutes a monthly price for a missing annual price.
func (s *StripeCatalog) LookupVariantID(tier, period string) (string, error) {
	if period == "" {
		period = "monthly"
	}
	if period == "yearly" {
		period = "annual"
	}
	id := s.prices[tier+":"+period]
	if id == "" {
		return "", fmt.Errorf("stripe price unavailable")
	}
	return id, nil
}

// GetVariant accepts only active prices with the configured recurring interval.
func (s *StripeCatalog) GetVariant(ctx context.Context, id string) (*VariantResponse, error) {
	for key, configured := range s.prices {
		if configured != id {
			continue
		}
		interval := billingIntervalMonth
		if strings.HasSuffix(key, ":annual") {
			interval = billingIntervalYear
		}
		amount, err := s.stripe.Price(ctx, id, s.currency, interval)
		if err != nil {
			return nil, err
		}
		if amount > int64(^uint(0)>>1) {
			return nil, fmt.Errorf("stripe amount exceeds platform limit")
		}
		return &VariantResponse{ID: id, Price: int(amount), Interval: interval, Status: "published"}, nil
	}
	return nil, fmt.Errorf("stripe price not configured")
}
