package clients

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
)

// ReportMeterEvent adds value to a billing meter for one Stripe customer. Stripe
// dedupes identifier only within a rolling 24-hour window.
// https://docs.stripe.com/api/billing/meter-event/create
func (s *StripeManagedCheckout) ReportMeterEvent(ctx context.Context, eventName, customerID, identifier string, value int64) error {
	if eventName == "" || !strings.HasPrefix(customerID, "cus_") || strings.ContainsAny(customerID, "/?#") || identifier == "" || value <= 0 {
		return fmt.Errorf("invalid Stripe meter event")
	}
	form := url.Values{
		"event_name":                  {eventName},
		"payload[stripe_customer_id]": {customerID},
		"payload[value]":              {strconv.FormatInt(value, 10)},
		"identifier":                  {identifier},
	}
	_, err := s.callForm(ctx, http.MethodPost, "/v1/billing/meter_events", form, "report Stripe meter event")
	return err
}

// AddSubscriptionItem attaches a price to an existing subscription and returns the new item ID.
// https://docs.stripe.com/api/subscription_items/create
func (s *StripeManagedCheckout) AddSubscriptionItem(ctx context.Context, subID, priceID string) (string, error) {
	if !strings.HasPrefix(subID, "sub_") || strings.ContainsAny(subID, "/?#") || !strings.HasPrefix(priceID, "price_") || strings.ContainsAny(priceID, "/?#") {
		return "", fmt.Errorf("invalid Stripe subscription item")
	}
	form := url.Values{"subscription": {subID}, "price": {priceID}}
	raw, err := s.callForm(ctx, http.MethodPost, "/v1/subscription_items", form, "add Stripe subscription item")
	if err != nil {
		return "", err
	}
	var item struct {
		ID string `json:"id"`
	}
	if err := json.Unmarshal(raw, &item); err != nil {
		return "", fmt.Errorf("decode Stripe subscription item: %w", err)
	}
	if !strings.HasPrefix(item.ID, "si_") {
		return "", fmt.Errorf("stripe subscription item response incomplete")
	}
	return item.ID, nil
}

// RemoveSubscriptionItem deletes one item from its subscription. The subscription
// itself is not canceled. An item already gone counts as removed, so a retry after
// a failed local update succeeds.
// https://docs.stripe.com/api/subscription_items/delete
func (s *StripeManagedCheckout) RemoveSubscriptionItem(ctx context.Context, itemID string) error {
	if !strings.HasPrefix(itemID, "si_") || strings.ContainsAny(itemID, "/?#") {
		return fmt.Errorf("invalid Stripe subscription item")
	}
	_, err := s.callForm(ctx, http.MethodDelete, "/v1/subscription_items/"+url.PathEscape(itemID), nil, "delete Stripe subscription item")
	if errors.Is(err, errStripeResourceMissing) {
		return nil
	}
	return err
}

var errStripeResourceMissing = errors.New("stripe resource missing")

func (s *StripeManagedCheckout) callForm(ctx context.Context, method, path string, form url.Values, op string) ([]byte, error) {
	if s.apiKey == "" {
		return nil, fmt.Errorf("%s: Stripe not configured", op)
	}
	var body io.Reader = http.NoBody
	if form != nil {
		body = strings.NewReader(form.Encode())
	}
	req, err := http.NewRequestWithContext(ctx, method, s.baseURL+path, body)
	if err != nil {
		return nil, fmt.Errorf("create %s request: %w", op, err)
	}
	req.SetBasicAuth(s.apiKey, "")
	req.Header.Set("Stripe-Version", stripeManagedPaymentsAPIVersion)
	if form != nil {
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	}
	resp, err := s.client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", op, err)
	}
	defer resp.Body.Close() //nolint:errcheck // close failure cannot change the result
	if resp.StatusCode == http.StatusNotFound {
		if raw, readErr := io.ReadAll(io.LimitReader(resp.Body, 1<<20)); readErr == nil && strings.Contains(string(raw), `"resource_missing"`) {
			return nil, fmt.Errorf("%s: %w", op, errStripeResourceMissing)
		}
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("%s returned status %d", op, resp.StatusCode)
	}
	return io.ReadAll(io.LimitReader(resp.Body, 1<<20))
}
