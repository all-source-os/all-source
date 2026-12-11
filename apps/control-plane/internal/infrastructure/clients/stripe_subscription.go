package clients

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"
)

// StripeSubscription contains provider state needed for entitlement reconciliation.
type StripeSubscription struct {
	ID       string            `json:"id"`
	Status   string            `json:"status"`
	Customer string            `json:"customer"`
	Currency string            `json:"currency"`
	Metadata map[string]string `json:"metadata"`
	Items    struct {
		Data []struct {
			ID    string `json:"id"`
			Price struct {
				ID string `json:"id"`
			} `json:"price"`
		} `json:"data"`
	} `json:"items"`
}

// ChangeSubscriptionPrice invoices the prorated difference at once and rejects
// changes whose immediate payment cannot complete. create_prorations would
// leave the difference pending until renewal, so error_if_incomplete would
// never apply and an upgrade would go unpaid for the rest of the period.
func (s *StripeManagedCheckout) ChangeSubscriptionPrice(ctx context.Context, subID, itemID, priceID string) error {
	if s.apiKey == "" || !strings.HasPrefix(subID, "sub_") || !strings.HasPrefix(itemID, "si_") || !strings.HasPrefix(priceID, "price_") || strings.ContainsAny(subID+itemID+priceID, "/?#") {
		return fmt.Errorf("invalid Stripe plan change")
	}
	form := url.Values{"items[0][id]": {itemID}, "items[0][price]": {priceID}, "payment_behavior": {"error_if_incomplete"}, "proration_behavior": {"always_invoice"}}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.baseURL+"/v1/subscriptions/"+url.PathEscape(subID), strings.NewReader(form.Encode()))
	if err != nil {
		return fmt.Errorf("create Stripe plan change: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	resp, err := s.client.Do(req)
	if err != nil {
		return fmt.Errorf("change Stripe subscription: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("stripe plan change returned status %d", resp.StatusCode)
	}
	return nil
}

// SetSubscriptionTenant writes metadata[tenant_id] on a subscription. Stripe
// changes only metadata here; items and billing state are untouched.
func (s *StripeManagedCheckout) SetSubscriptionTenant(ctx context.Context, subID, tenantID string) error {
	if s.apiKey == "" || !strings.HasPrefix(subID, "sub_") || strings.ContainsAny(subID, "/?#") || tenantID == "" {
		return fmt.Errorf("invalid stripe subscription tenant link")
	}
	form := url.Values{"metadata[tenant_id]": {tenantID}}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.baseURL+"/v1/subscriptions/"+url.PathEscape(subID), strings.NewReader(form.Encode()))
	if err != nil {
		return fmt.Errorf("create Stripe tenant link: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	resp, err := s.client.Do(req)
	if err != nil {
		return fmt.Errorf("link Stripe subscription: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("stripe tenant link returned status %d", resp.StatusCode)
	}
	return nil
}

// Subscription fetches current state rather than relying on webhook ordering.
func (s *StripeManagedCheckout) Subscription(ctx context.Context, id string) (*StripeSubscription, error) {
	if s.apiKey == "" || !strings.HasPrefix(id, "sub_") || strings.ContainsAny(id, "/?#") {
		return nil, fmt.Errorf("invalid Stripe subscription")
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, s.baseURL+"/v1/subscriptions/"+url.PathEscape(id), http.NoBody)
	if err != nil {
		return nil, fmt.Errorf("create Stripe subscription request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	resp, err := s.client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("read Stripe subscription: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("stripe subscription returned status %d", resp.StatusCode)
	}
	var sub StripeSubscription
	if err := json.NewDecoder(resp.Body).Decode(&sub); err != nil {
		return nil, fmt.Errorf("decode Stripe subscription: %w", err)
	}
	if sub.ID != id {
		return nil, fmt.Errorf("stripe subscription mismatch")
	}
	return &sub, nil
}
