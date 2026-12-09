package clients

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStripeBillingPortalSessionPostsCustomerAndReturnURL(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/billing_portal/sessions" {
			t.Errorf("request = %s %s", r.Method, r.URL.Path)
		}
		if key, _, ok := r.BasicAuth(); !ok || key != "test-key" {
			t.Error("missing portal authentication")
		}
		if r.Header.Get("Stripe-Version") != stripeManagedPaymentsAPIVersion {
			t.Errorf("Stripe-Version = %q", r.Header.Get("Stripe-Version"))
		}
		if err := r.ParseForm(); err != nil {
			t.Error(err)
			return
		}
		if got := r.Form.Get("customer"); got != "cus_123" {
			t.Errorf("customer = %q, want cus_123", got)
		}
		if got := r.Form.Get("return_url"); got != "https://example.com/dashboard/billing" {
			t.Errorf("return_url = %q", got)
		}
		if _, err := fmt.Fprint(w, `{"id":"bps_1","url":"https://billing.stripe.com/p/session/test"}`); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	portalURL, err := client.CreateBillingPortalSession(context.Background(), "cus_123", "https://example.com/dashboard/billing")
	if err != nil || portalURL != "https://billing.stripe.com/p/session/test" {
		t.Fatalf("url=%q err=%v", portalURL, err)
	}
}

func TestStripeBillingPortalSessionRejectsBadCustomerWithoutCalling(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {
		t.Error("Stripe called for an invalid customer id")
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if _, err := client.CreateBillingPortalSession(context.Background(), "cus_1/../x", "https://example.com/dashboard/billing"); err == nil {
		t.Fatal("accepted invalid customer id")
	}
}

func TestStripeBillingPortalSessionReturnsStatusError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusBadRequest)
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if _, err := client.CreateBillingPortalSession(context.Background(), "cus_123", "https://example.com/dashboard/billing"); err == nil {
		t.Fatal("status 400 accepted")
	}
}
