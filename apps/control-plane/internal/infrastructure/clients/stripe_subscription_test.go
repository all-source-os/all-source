package clients

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStripePlanChangeRejectsIncompletePayment(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/subscriptions/sub_1" {
			t.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
		}
		if err := r.ParseForm(); err != nil {
			t.Error(err)
			return
		}
		for key, want := range map[string]string{"items[0][id]": "si_1", "items[0][price]": "price_2", "payment_behavior": "error_if_incomplete", "proration_behavior": "create_prorations"} {
			if got := r.Form.Get(key); got != want {
				t.Errorf("%s = %q, want %q", key, got, want)
			}
		}
		if _, err := fmt.Fprint(w, `{}`); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	if err := client.ChangeSubscriptionPrice(context.Background(), "sub_1", "si_1", "price_2"); err != nil {
		t.Fatal(err)
	}
	if err := client.ChangeSubscriptionPrice(context.Background(), "sub_1/other", "si_1", "price_2"); err == nil {
		t.Fatal("accepted invalid subscription id")
	}
}
