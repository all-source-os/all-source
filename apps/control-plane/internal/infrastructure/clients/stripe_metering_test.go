package clients

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// formBody returns the request's form fields re-encoded; the client sends url-encoded forms.
func formBody(t *testing.T, r *http.Request) string {
	t.Helper()
	if err := r.ParseForm(); err != nil {
		t.Errorf("parse form: %v", err)
	}
	return r.PostForm.Encode()
}

func writeBody(t *testing.T, w http.ResponseWriter, body string) {
	t.Helper()
	if _, err := w.Write([]byte(body)); err != nil {
		t.Errorf("write response: %v", err)
	}
}

func TestStripeReportMeterEventPostsCustomerValueAndIdentifier(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		form := formBody(t, r)
		if r.Method != http.MethodPost || r.URL.Path != "/v1/billing/meter_events" {
			t.Errorf("request = %s %s, want POST /v1/billing/meter_events", r.Method, r.URL.Path)
		}
		for _, want := range []string{"event_name=overage_units", "payload%5Bstripe_customer_id%5D=cus_1", "payload%5Bvalue%5D=2000", "identifier=t1%3Aevents%3A1"} {
			if !strings.Contains(form, want) {
				t.Errorf("form %q missing %q", form, want)
			}
		}
		writeBody(t, w, `{"object":"billing.meter_event"}`)
	}))
	defer server.Close()

	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if err := client.ReportMeterEvent(context.Background(), "overage_units", "cus_1", "t1:events:1", 2000); err != nil {
		t.Fatalf("ReportMeterEvent: %v", err)
	}
}

func TestStripeAddSubscriptionItemReturnsItemID(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		form := formBody(t, r)
		if r.Method != http.MethodPost || r.URL.Path != "/v1/subscription_items" {
			t.Errorf("request = %s %s, want POST /v1/subscription_items", r.Method, r.URL.Path)
		}
		if !strings.Contains(form, "subscription=sub_1") || !strings.Contains(form, "price=price_overage") {
			t.Errorf("form %q missing subscription or price", form)
		}
		writeBody(t, w, `{"id":"si_metered","object":"subscription_item"}`)
	}))
	defer server.Close()

	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	id, err := client.AddSubscriptionItem(context.Background(), "sub_1", "price_overage")
	if err != nil || id != "si_metered" {
		t.Fatalf("id=%q err=%v, want si_metered", id, err)
	}
}

func TestStripeRemoveSubscriptionItemDeletesItem(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodDelete || r.URL.Path != "/v1/subscription_items/si_metered" {
			t.Errorf("request = %s %s, want DELETE /v1/subscription_items/si_metered", r.Method, r.URL.Path)
		}
		writeBody(t, w, `{"id":"si_metered","object":"subscription_item","deleted":true}`)
	}))
	defer server.Close()

	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if err := client.RemoveSubscriptionItem(context.Background(), "si_metered"); err != nil {
		t.Fatalf("RemoveSubscriptionItem: %v", err)
	}
}

// Asserts that deleting an item Stripe already removed succeeds, so a retry after a failed local update completes.
func TestStripeRemoveSubscriptionItemTreatsMissingItemAsRemoved(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusNotFound)
		writeBody(t, w, `{"error":{"code":"resource_missing","message":"No such subscription item: 'si_metered'","type":"invalid_request_error"}}`)
	}))
	defer server.Close()

	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if err := client.RemoveSubscriptionItem(context.Background(), "si_metered"); err != nil {
		t.Fatalf("RemoveSubscriptionItem on a removed item: %v", err)
	}
}

// Asserts that a 404 without resource_missing is still a failure.
func TestStripeRemoveSubscriptionItemKeepsOtherNotFoundsAsErrors(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusNotFound)
		writeBody(t, w, `{"error":{"code":"url_invalid","message":"unknown route"}}`)
	}))
	defer server.Close()

	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if err := client.RemoveSubscriptionItem(context.Background(), "si_metered"); err == nil {
		t.Fatal("404 without resource_missing reported as removed")
	}
}

func TestStripeMeteringRejectsMalformedIDsWithoutRequest(t *testing.T) {
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = "http://127.0.0.1:1"
	ctx := context.Background()
	if _, err := client.AddSubscriptionItem(ctx, "cus_1", "price_overage"); err == nil {
		t.Fatal("accepted a non-subscription id")
	}
	if err := client.RemoveSubscriptionItem(ctx, "sub_1"); err == nil {
		t.Fatal("accepted a non-subscription-item id")
	}
	if err := client.ReportMeterEvent(ctx, "", "cus_1", "id", 1); err == nil {
		t.Fatal("accepted an empty event name")
	}
	if err := client.ReportMeterEvent(ctx, "overage_units", "cus_1", "id", 0); err == nil {
		t.Fatal("accepted a non-positive value")
	}
}
