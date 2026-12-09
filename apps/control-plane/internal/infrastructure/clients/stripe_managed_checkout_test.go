package clients

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStripeManagedCheckoutUsesFixedCurrencyAndMerchantOfRecord(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if err := r.ParseForm(); err != nil {
			t.Error(err)
			return
		}
		key, _, ok := r.BasicAuth()
		if !ok || key != "test-key" || r.Header.Get("Idempotency-Key") != "attempt-1" {
			t.Error("missing checkout authentication or idempotency")
		}
		if r.Header.Get("Stripe-Version") != stripeManagedPaymentsAPIVersion {
			t.Errorf("Stripe-Version = %q, want %q", r.Header.Get("Stripe-Version"), stripeManagedPaymentsAPIVersion)
		}
		if _, ok := r.Form["adaptive_pricing[enabled]"]; ok {
			t.Error("adaptive_pricing sent on a Managed Payments checkout; Stripe always enables it there")
		}
		for field, want := range map[string]string{"managed_payments[enabled]": "true", "allow_promotion_codes": "true", "currency": "eur", "mode": "subscription", "line_items[0][price]": "price_eur", "subscription_data[metadata][tenant_id]": "tenant-1"} {
			if got := r.Form.Get(field); got != want {
				t.Errorf("%s = %q, want %q", field, got, want)
			}
		}
		if _, err := fmt.Fprint(w, `{"id":"cs_test_1","url":"https://checkout.stripe.com/test"}`); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	session, err := client.Create(context.Background(), StripeCheckoutRequest{PriceID: "price_eur", Currency: "EUR", TenantID: "tenant-1", SuccessURL: "https://example.com/success", CancelURL: "https://example.com/cancel", IdempotencyKey: "attempt-1"})
	if err != nil || session.ID != "cs_test_1" {
		t.Fatalf("session=%+v err=%v", session, err)
	}
}

func TestStripeManagedCheckoutRejectsMissingCurrency(t *testing.T) {
	client := NewStripeManagedCheckout("test-key")
	_, err := client.Create(context.Background(), StripeCheckoutRequest{PriceID: "price", TenantID: "tenant", SuccessURL: "https://example.com/success", CancelURL: "https://example.com/cancel", IdempotencyKey: "attempt"})
	if err == nil {
		t.Fatal("missing currency accepted")
	}
}

func TestStripePriceChecksCurrencyAndInterval(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("expand[]") != "currency_options" {
			t.Error("currency options not expanded")
		}
		if _, err := fmt.Fprint(w, `{"id":"price_1","active":true,"currency":"usd","unit_amount":2499,"recurring":{"interval":"month","interval_count":1},"currency_options":{"eur":{"unit_amount":2299},"gbp":{"unit_amount":1899}}}`); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	amount, err := client.Price(context.Background(), "price_1", "EUR", "month")
	if err != nil || amount != 2299 {
		t.Fatalf("amount=%d err=%v", amount, err)
	}
	if _, err := client.Price(context.Background(), "price_1", "EUR", "year"); err == nil {
		t.Fatal("accepted wrong interval")
	}
	if _, err := client.Price(context.Background(), "price_1", "CAD", "month"); err == nil {
		t.Fatal("accepted unsupported currency")
	}
}
