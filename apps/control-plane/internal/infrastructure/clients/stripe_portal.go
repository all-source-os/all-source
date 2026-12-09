package clients

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"
)

// CreateBillingPortalSession uses the account's default Customer Portal configuration.
func (s *StripeManagedCheckout) CreateBillingPortalSession(ctx context.Context, customerID, returnURL string) (string, error) {
	if s.apiKey == "" || !strings.HasPrefix(customerID, "cus_") || strings.ContainsAny(customerID, "/?#") || returnURL == "" {
		return "", fmt.Errorf("invalid Stripe billing portal request")
	}
	form := url.Values{"customer": {customerID}, "return_url": {returnURL}}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.baseURL+"/v1/billing_portal/sessions", strings.NewReader(form.Encode()))
	if err != nil {
		return "", fmt.Errorf("create Stripe portal request: %w", err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	resp, err := s.client.Do(req)
	if err != nil {
		return "", fmt.Errorf("create Stripe portal session: %w", err)
	}
	defer resp.Body.Close() //nolint:errcheck // a failed close after a fully read body is not actionable
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", fmt.Errorf("stripe portal returned status %d", resp.StatusCode)
	}
	var session struct {
		URL string `json:"url"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&session); err != nil {
		return "", fmt.Errorf("decode Stripe portal session: %w", err)
	}
	if session.URL == "" {
		return "", fmt.Errorf("stripe portal session response incomplete")
	}
	return session.URL, nil
}
