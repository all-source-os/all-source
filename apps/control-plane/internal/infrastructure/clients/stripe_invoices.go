package clients

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"
)

// StripeInvoice keeps totals in provider-supplied minor units and currency.
type StripeInvoice struct {
	ID           string `json:"id"`
	Number       string `json:"number"`
	CustomerName string `json:"customer_name"`
	Status       string `json:"status"`
	Currency     string `json:"currency"`
	Total        int64  `json:"total"`
	AmountPaid   int64  `json:"amount_paid"`
	Created      int64  `json:"created"`
}

// StripeInvoicePage uses provider cursor pagination without inventing a total count.
type StripeInvoicePage struct {
	Data    []StripeInvoice `json:"data"`
	HasMore bool            `json:"has_more"`
}

// Invoices returns provider order and accepts only Stripe invoice cursors.
func (s *StripeManagedCheckout) Invoices(ctx context.Context, after string) (*StripeInvoicePage, error) {
	if s.apiKey == "" || (after != "" && (!strings.HasPrefix(after, "in_") || strings.ContainsAny(after, "/?#"))) {
		return nil, fmt.Errorf("invalid Stripe invoice request")
	}
	query := url.Values{"limit": {"25"}}
	if after != "" {
		query.Set("starting_after", after)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, s.baseURL+"/v1/invoices?"+query.Encode(), http.NoBody)
	if err != nil {
		return nil, fmt.Errorf("create Stripe invoices request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	resp, err := s.client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("read Stripe invoices: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("stripe invoices returned status %d", resp.StatusCode)
	}
	var page StripeInvoicePage
	if err := json.NewDecoder(resp.Body).Decode(&page); err != nil {
		return nil, fmt.Errorf("decode Stripe invoices: %w", err)
	}
	return &page, nil
}
