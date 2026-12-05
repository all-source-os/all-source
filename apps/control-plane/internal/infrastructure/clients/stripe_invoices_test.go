package clients

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStripeInvoicesRetainCurrencyAndCursor(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("starting_after") != "in_previous" || r.URL.Query().Get("limit") != "25" {
			t.Errorf("query = %s", r.URL.RawQuery)
		}
		if _, err := fmt.Fprint(w, `{"has_more":false,"data":[{"id":"in_1","number":"INV-1","customer_name":"Example","currency":"eur","total":2299,"amount_paid":2299,"status":"paid","created":1800000000}]}`); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("test-key")
	client.baseURL = server.URL
	page, err := client.Invoices(context.Background(), "in_previous")
	if err != nil || len(page.Data) != 1 || page.Data[0].Currency != "eur" || page.Data[0].Total != 2299 {
		t.Fatalf("page=%+v err=%v", page, err)
	}
	if _, err := client.Invoices(context.Background(), "in_1/other"); err == nil {
		t.Fatal("accepted invalid cursor")
	}
}
