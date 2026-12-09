package clients

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// Minimum Stripe-Version for Managed Payments: https://docs.stripe.com/payments/managed-payments/update-checkout
const stripeManagedPaymentsAPIVersion = "2025-03-31.basil"

// StripeManagedCheckout uses server-side credentials and a bounded HTTP timeout.
type StripeManagedCheckout struct {
	apiKey  string
	baseURL string
	client  *http.Client
}

// StripeCheckoutRequest requires server-controlled redirect URLs and an idempotency key.
type StripeCheckoutRequest struct {
	PriceID, Currency, TenantID, Email, SuccessURL, CancelURL, IdempotencyKey string
}

// StripeCheckoutSession contains the provider-hosted payment destination.
type StripeCheckoutSession struct {
	ID  string `json:"id"`
	URL string `json:"url"`
}

// StripePrice includes expanded currency options and recurring interval metadata.
type StripePrice struct {
	ID         string `json:"id"`
	Active     bool   `json:"active"`
	Currency   string `json:"currency"`
	UnitAmount *int64 `json:"unit_amount"`
	Recurring  *struct {
		Interval      string `json:"interval"`
		IntervalCount int    `json:"interval_count"`
	} `json:"recurring"`
	CurrencyOptions map[string]struct {
		UnitAmount *int64 `json:"unit_amount"`
	} `json:"currency_options"`
}

// Price rejects inactive prices and mismatched currencies or intervals.
func (s *StripeManagedCheckout) Price(ctx context.Context, priceID, currency, interval string) (int64, error) {
	if s.apiKey == "" || !strings.HasPrefix(priceID, "price_") || strings.ContainsAny(priceID, "/?#") {
		return 0, fmt.Errorf("invalid Stripe price configuration")
	}
	currency = strings.ToLower(currency)
	if currency != "gbp" && currency != stripeCurrencyEUR && currency != "usd" {
		return 0, fmt.Errorf("unsupported price currency")
	}
	if interval != billingIntervalMonth && interval != billingIntervalYear {
		return 0, fmt.Errorf("unsupported price interval")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, s.baseURL+"/v1/prices/"+url.PathEscape(priceID)+"?expand%5B%5D=currency_options", http.NoBody)
	if err != nil {
		return 0, fmt.Errorf("create Stripe price request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	resp, err := s.client.Do(req)
	if err != nil {
		return 0, fmt.Errorf("read Stripe price: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return 0, fmt.Errorf("stripe price returned status %d", resp.StatusCode)
	}
	var price StripePrice
	if err := json.NewDecoder(resp.Body).Decode(&price); err != nil {
		return 0, fmt.Errorf("decode Stripe price: %w", err)
	}
	if price.ID != priceID || !price.Active || price.Recurring == nil || price.Recurring.Interval != interval || price.Recurring.IntervalCount != 1 {
		return 0, fmt.Errorf("stripe price does not match selected billing interval")
	}
	amount := price.UnitAmount
	if price.Currency != currency {
		option, ok := price.CurrencyOptions[currency]
		if !ok {
			return 0, fmt.Errorf("stripe price currency unavailable")
		}
		amount = option.UnitAmount
	}
	if amount == nil || *amount <= 0 {
		return 0, fmt.Errorf("stripe price amount unavailable")
	}
	return *amount, nil
}

// NewStripeManagedCheckout keeps the API key server-side.
func NewStripeManagedCheckout(apiKey string) *StripeManagedCheckout {
	return &StripeManagedCheckout{apiKey: apiKey, baseURL: "https://api.stripe.com", client: &http.Client{Timeout: 15 * time.Second}}
}

// Create opts into merchant-of-record handling and disables automatic currency conversion.
func (s *StripeManagedCheckout) Create(ctx context.Context, in StripeCheckoutRequest) (*StripeCheckoutSession, error) {
	if s.apiKey == "" || in.PriceID == "" || in.TenantID == "" || in.SuccessURL == "" || in.CancelURL == "" || in.IdempotencyKey == "" {
		return nil, fmt.Errorf("missing Stripe checkout configuration")
	}
	currency := strings.ToLower(in.Currency)
	if currency != "gbp" && currency != stripeCurrencyEUR && currency != "usd" {
		return nil, fmt.Errorf("unsupported checkout currency")
	}
	form := url.Values{
		"mode":                                   {"subscription"},
		"managed_payments[enabled]":              {"true"},
		"allow_promotion_codes":                  {"true"},
		"line_items[0][price]":                   {in.PriceID},
		"line_items[0][quantity]":                {"1"},
		"currency":                               {currency},
		"client_reference_id":                    {in.TenantID},
		"subscription_data[metadata][tenant_id]": {in.TenantID},
		"success_url":                            {in.SuccessURL},
		"cancel_url":                             {in.CancelURL},
	}
	if in.Email != "" {
		form.Set("customer_email", in.Email)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.baseURL+"/v1/checkout/sessions", strings.NewReader(form.Encode()))
	if err != nil {
		return nil, fmt.Errorf("create Stripe request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	req.Header.Set("Idempotency-Key", in.IdempotencyKey)
	resp, err := s.client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("create Stripe checkout: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("stripe checkout returned status %d", resp.StatusCode)
	}
	var session StripeCheckoutSession
	if err := json.NewDecoder(resp.Body).Decode(&session); err != nil {
		return nil, fmt.Errorf("decode Stripe checkout: %w", err)
	}
	if session.ID == "" || session.URL == "" {
		return nil, fmt.Errorf("stripe checkout response incomplete")
	}
	return &session, nil
}
