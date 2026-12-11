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

// StripeOneTimeCheckout creates and verifies one-time (egress pack) Checkout Sessions.
type StripeOneTimeCheckout struct {
	apiKey  string
	baseURL string
	client  *http.Client
}

// StripeOneTimeCheckoutRequest carries the server-priced pack and the nonce that binds the session to a tenant.
type StripeOneTimeCheckoutRequest struct {
	PriceID, TenantID, Pack, Nonce, SuccessURL, CancelURL, IdempotencyKey string
}

// StripeCheckoutDetails is the subset of a Checkout Session that pack verification reads.
type StripeCheckoutDetails struct {
	ID             string            `json:"id"`
	Mode           string            `json:"mode"`
	PaymentStatus  string            `json:"payment_status"`
	Currency       string            `json:"currency"`
	AmountSubtotal int64             `json:"amount_subtotal"`
	AmountTotal    int64             `json:"amount_total"`
	Metadata       map[string]string `json:"metadata"`
	LineItems      struct {
		Data []struct {
			Quantity int64 `json:"quantity"`
			Price    struct {
				ID string `json:"id"`
			} `json:"price"`
		} `json:"data"`
	} `json:"line_items"`
}

// NewStripeOneTimeCheckout keeps the API key server-side and bounds every call with a timeout.
func NewStripeOneTimeCheckout(apiKey string) *StripeOneTimeCheckout {
	return &StripeOneTimeCheckout{apiKey: apiKey, baseURL: "https://api.stripe.com", client: &http.Client{Timeout: 15 * time.Second}}
}

// OneTimePrice returns a one-time price's unit amount in currency: its default
// currency or one of its currency_options. An empty currency means the default.
// Archived prices still answer, so a pack paid before archiving can be verified.
func (s *StripeOneTimeCheckout) OneTimePrice(ctx context.Context, priceID, currency string) (int64, error) {
	if s.apiKey == "" || !strings.HasPrefix(priceID, "price_") || strings.ContainsAny(priceID, "/?#") {
		return 0, fmt.Errorf("invalid Stripe price configuration")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, s.baseURL+"/v1/prices/"+url.PathEscape(priceID)+"?expand[]=currency_options", http.NoBody)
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
	var price struct {
		ID              string `json:"id"`
		Type            string `json:"type"`
		Currency        string `json:"currency"`
		UnitAmount      *int64 `json:"unit_amount"`
		CurrencyOptions map[string]struct {
			UnitAmount *int64 `json:"unit_amount"`
		} `json:"currency_options"`
		Recurring *struct {
			Interval string `json:"interval"`
		} `json:"recurring"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&price); err != nil {
		return 0, fmt.Errorf("decode Stripe price: %w", err)
	}
	if price.ID != priceID || price.Type != "one_time" || price.Recurring != nil {
		return 0, fmt.Errorf("stripe price is not a one-time price")
	}
	amount := price.UnitAmount
	if currency != "" && !strings.EqualFold(price.Currency, currency) {
		option, ok := price.CurrencyOptions[strings.ToLower(currency)]
		if !ok {
			return 0, fmt.Errorf("stripe price has no %s amount", currency)
		}
		amount = option.UnitAmount
	}
	if amount == nil || *amount <= 0 {
		return 0, fmt.Errorf("stripe price amount unavailable")
	}
	return *amount, nil
}

// CreateCheckout opens a one-time payment Checkout Session. It sends no currency parameter; the price fixes the currency.
func (s *StripeOneTimeCheckout) CreateCheckout(ctx context.Context, in StripeOneTimeCheckoutRequest) (*StripeCheckoutSession, error) {
	if s.apiKey == "" || in.PriceID == "" || in.TenantID == "" || in.Pack == "" || in.Nonce == "" || in.SuccessURL == "" || in.CancelURL == "" || in.IdempotencyKey == "" {
		return nil, fmt.Errorf("missing Stripe checkout configuration")
	}
	form := url.Values{
		"mode":                      {"payment"},
		"managed_payments[enabled]": {"true"},
		"line_items[0][price]":      {in.PriceID},
		"line_items[0][quantity]":   {"1"},
		"client_reference_id":       {in.TenantID},
		"metadata[tenant_id]":       {in.TenantID},
		"metadata[egress_pack]":     {in.Pack},
		"metadata[egress_checkout]": {in.Nonce},
		"success_url":               {in.SuccessURL},
		"cancel_url":                {in.CancelURL},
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

// CheckoutSessionByPaymentIntent finds the Checkout Session that created a payment intent.
// Refund and dispute events carry the payment intent, not the session.
// https://docs.stripe.com/api/checkout/sessions/list
func (s *StripeOneTimeCheckout) CheckoutSessionByPaymentIntent(ctx context.Context, paymentIntentID string) (*StripeCheckoutDetails, error) {
	if s.apiKey == "" || !strings.HasPrefix(paymentIntentID, "pi_") || strings.ContainsAny(paymentIntentID, "/?#&") {
		return nil, fmt.Errorf("invalid Stripe payment intent id")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, s.baseURL+"/v1/checkout/sessions?limit=1&expand%5B%5D=data.line_items&payment_intent="+url.QueryEscape(paymentIntentID), http.NoBody)
	if err != nil {
		return nil, fmt.Errorf("create Stripe checkout list request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	resp, err := s.client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("list Stripe checkout sessions: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("stripe checkout list returned status %d", resp.StatusCode)
	}
	var list struct {
		Data []StripeCheckoutDetails `json:"data"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&list); err != nil {
		return nil, fmt.Errorf("decode Stripe checkout list: %w", err)
	}
	if len(list.Data) == 0 {
		return nil, nil
	}
	return &list.Data[0], nil
}

// CheckoutSession fetches a Checkout Session with its line items expanded.
func (s *StripeOneTimeCheckout) CheckoutSession(ctx context.Context, sessionID string) (*StripeCheckoutDetails, error) {
	if s.apiKey == "" || !strings.HasPrefix(sessionID, "cs_") || strings.ContainsAny(sessionID, "/?#") {
		return nil, fmt.Errorf("invalid Stripe checkout session id")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, s.baseURL+"/v1/checkout/sessions/"+url.PathEscape(sessionID)+"?expand%5B%5D=line_items", http.NoBody)
	if err != nil {
		return nil, fmt.Errorf("create Stripe checkout request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	resp, err := s.client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("read Stripe checkout: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("stripe checkout returned status %d", resp.StatusCode)
	}
	var details StripeCheckoutDetails
	if err := json.NewDecoder(resp.Body).Decode(&details); err != nil {
		return nil, fmt.Errorf("decode Stripe checkout: %w", err)
	}
	if details.ID != sessionID {
		return nil, fmt.Errorf("stripe checkout response mismatched")
	}
	return &details, nil
}
