package clients

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStripeOneTimeCheckoutCreatesManagedPaymentSession(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if err := r.ParseForm(); err != nil {
			t.Error(err)
			return
		}
		if key, _, ok := r.BasicAuth(); !ok || key != "test-key" || r.Header.Get("Idempotency-Key") != "nonce-1" {
			t.Error("missing checkout authentication or idempotency")
		}
		for field, want := range map[string]string{
			"mode":                      "payment",
			"managed_payments[enabled]": "true",
			"line_items[0][price]":      "price_gbp_100gb",
			"line_items[0][quantity]":   "1",
			"client_reference_id":       "tenant-1",
			"metadata[tenant_id]":       "tenant-1",
			"metadata[egress_pack]":     "100gb",
			"metadata[egress_checkout]": "nonce-1",
			"success_url":               "https://example.com/success",
			"cancel_url":                "https://example.com/cancel",
		} {
			if got := r.Form.Get(field); got != want {
				t.Errorf("%s = %q, want %q", field, got, want)
			}
		}
		if _, ok := r.Form["adaptive_pricing[enabled]"]; ok {
			t.Error("adaptive_pricing sent on a one-time Managed Payments checkout; Stripe rejects it there")
		}
		if r.Form.Has("subscription_data[metadata][tenant_id]") {
			t.Error("payment session carries subscription metadata")
		}
		_, _ = fmt.Fprint(w, `{"id":"cs_test_pack","url":"https://checkout.stripe.com/test"}`) //nolint:errcheck // test server response
	}))
	defer server.Close()
	client := NewStripeOneTimeCheckout("test-key")
	client.baseURL = server.URL
	session, err := client.CreateCheckout(context.Background(), StripeOneTimeCheckoutRequest{
		PriceID: "price_gbp_100gb", TenantID: "tenant-1", Pack: "100gb", Nonce: "nonce-1",
		SuccessURL: "https://example.com/success", CancelURL: "https://example.com/cancel", IdempotencyKey: "nonce-1",
	})
	if err != nil || session.ID != "cs_test_pack" {
		t.Fatalf("session=%+v err=%v", session, err)
	}
}

func TestStripeOneTimeCheckoutRejectsIncompleteRequest(t *testing.T) {
	client := NewStripeOneTimeCheckout("test-key")
	if _, err := client.CreateCheckout(context.Background(), StripeOneTimeCheckoutRequest{PriceID: "price_1", TenantID: "tenant", Pack: "100gb", SuccessURL: "https://example.com/success", CancelURL: "https://example.com/cancel"}); err == nil {
		t.Fatal("request without idempotency key accepted")
	}
}

func TestStripeOneTimePriceRequiresOneTimeGBPPrice(t *testing.T) {
	body := map[string]string{
		"one_time":  `{"id":"price_1","active":true,"type":"one_time","currency":"gbp","unit_amount":1000,"recurring":null}`,
		"recurring": `{"id":"price_1","active":true,"type":"recurring","currency":"gbp","unit_amount":1000,"recurring":{"interval":"month","interval_count":1}}`,
		"inactive":  `{"id":"price_1","active":false,"type":"one_time","currency":"gbp","unit_amount":1000,"recurring":null}`,
		"usd":       `{"id":"price_1","active":true,"type":"one_time","currency":"usd","unit_amount":1000,"recurring":null}`,
	}
	for name, want := range map[string]int64{"one_time": 1000, "recurring": 0, "inactive": 0, "usd": 0} {
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			_, _ = fmt.Fprint(w, body[name]) //nolint:errcheck // test server response
		}))
		client := NewStripeOneTimeCheckout("test-key")
		client.baseURL = server.URL
		amount, err := client.OneTimePrice(context.Background(), "price_1", "GBP")
		server.Close()
		if want == 0 && err == nil {
			t.Fatalf("%s price accepted", name)
		}
		if want != 0 && (err != nil || amount != want) {
			t.Fatalf("%s amount=%d err=%v", name, amount, err)
		}
	}
}

func TestStripeCheckoutSessionFetchesLineItems(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/checkout/sessions/cs_test_pack" || r.URL.Query().Get("expand[]") != "line_items" {
			t.Errorf("unexpected request %s", r.URL.String())
		}
		_, _ = fmt.Fprint(w, `{"id":"cs_test_pack","mode":"payment","payment_status":"paid","currency":"gbp","amount_total":1000,"metadata":{"egress_checkout":"nonce-1"},"line_items":{"data":[{"quantity":1,"price":{"id":"price_gbp_100gb"}}]}}`) //nolint:errcheck // test server response
	}))
	defer server.Close()
	client := NewStripeOneTimeCheckout("test-key")
	client.baseURL = server.URL
	session, err := client.CheckoutSession(context.Background(), "cs_test_pack")
	if err != nil {
		t.Fatal(err)
	}
	if session.PaymentStatus != "paid" || session.AmountTotal != 1000 || session.Metadata["egress_checkout"] != "nonce-1" || len(session.LineItems.Data) != 1 || session.LineItems.Data[0].Price.ID != "price_gbp_100gb" {
		t.Fatalf("session=%+v", session)
	}
}
