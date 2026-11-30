package clients

import (
	"encoding/json"
	"fmt"
	"os"
	"strconv"
	"strings"
)

// RegionalStoreConfig requires one variant for every self-serve tier and interval.
type RegionalStoreConfig struct {
	StoreID  string     `json:"store_id"`
	Variants VariantMap `json:"variants"`
}

// RegionalStores keeps each currency associated with its own provider store.
type RegionalStores map[string]LemonSqueezyClient

// NewRegionalStores rejects incomplete maps and duplicate stores or variants.
func NewRegionalStores(defaultClient LemonSqueezyClient) (RegionalStores, error) {
	stores := RegionalStores{billingCurrencyGBP: defaultClient}
	raw := os.Getenv("LEMON_SQUEEZY_REGIONAL_STORES")
	if raw == "" {
		return stores, nil
	}
	var config map[string]RegionalStoreConfig
	if err := json.Unmarshal([]byte(raw), &config); err != nil {
		return nil, fmt.Errorf("invalid regional stores: %w", err)
	}
	if len(config) != 2 || config[billingCurrencyEUR].StoreID == "" || config[billingCurrencyUSD].StoreID == "" {
		return nil, fmt.Errorf("EUR and USD stores must both be configured")
	}
	seenStores := map[string]bool{}
	seenVariants := map[string]bool{}
	if defaultClient != nil {
		seenStores[defaultClient.GetStoreID()] = true
		for _, id := range defaultClient.VariantMap() {
			seenVariants[id] = true
		}
	}
	for currency, region := range config {
		if currency != billingCurrencyEUR && currency != billingCurrencyUSD {
			return nil, fmt.Errorf("invalid regional currency %q", currency)
		}
		if region.StoreID == "" {
			return nil, fmt.Errorf("missing %s store ID", currency)
		}
		if seenStores[region.StoreID] {
			return nil, fmt.Errorf("duplicate store ID for %s", currency)
		}
		seenStores[region.StoreID] = true
		if len(region.Variants) != 6 {
			return nil, fmt.Errorf("%s must have six variants", currency)
		}
		for _, tier := range []string{"indie", "studio", "scale"} {
			for _, period := range []string{"monthly", "annual"} {
				id := region.Variants[tier+":"+period]
				if id == "" {
					return nil, fmt.Errorf("missing %s %s %s variant", currency, tier, period)
				}
				if value, err := strconv.Atoi(id); err != nil || value <= 0 {
					return nil, fmt.Errorf("invalid %s variant ID", currency)
				}
				if seenVariants[id] {
					return nil, fmt.Errorf("duplicate variant ID for %s", currency)
				}
				seenVariants[id] = true
			}
		}
		stores[currency] = newLemonSqueezyClient(lemonSqueezyBaseURL, os.Getenv("LEMON_SQUEEZY_API_KEY"), region.StoreID, region.Variants)
	}
	return stores, nil
}

// ForCurrency fails when the requested currency has no configured store.
func (s RegionalStores) ForCurrency(currency string) (LemonSqueezyClient, error) {
	client := s[strings.ToUpper(currency)]
	if client == nil {
		return nil, fmt.Errorf("billing currency %q unavailable", currency)
	}
	return client, nil
}

// ForVariant rejects variants absent from the configured store maps.
func (s RegionalStores) ForVariant(variantID int) (LemonSqueezyClient, error) {
	currency, err := s.CurrencyForVariant(variantID)
	if err != nil {
		return nil, err
	}
	return s[currency], nil
}

// CurrencyForSubscription uses store IDs so historical variants remain supported.
func (s RegionalStores) CurrencyForSubscription(subscription *SubscriptionResponse) (string, error) {
	if subscription.StoreID != 0 {
		id := strconv.Itoa(subscription.StoreID)
		for currency, client := range s {
			if client != nil && client.GetStoreID() == id {
				return currency, nil
			}
		}
		return "", fmt.Errorf("subscription store %s is not configured", id)
	}
	return s.CurrencyForVariant(subscription.VariantID)
}

// CurrencyForVariant fails rather than guessing an unknown variant's currency.
func (s RegionalStores) CurrencyForVariant(variantID int) (string, error) {
	id := strconv.Itoa(variantID)
	for currency, client := range s {
		if client == nil {
			continue
		}
		for _, configured := range client.VariantMap() {
			if configured == id {
				return currency, nil
			}
		}
	}
	return "", fmt.Errorf("subscription variant %s has no configured store", id)
}
