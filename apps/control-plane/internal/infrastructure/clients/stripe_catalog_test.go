package clients

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStripeCatalogUsesConfiguredCurrencyAndRejectsDuplicates(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, err := fmt.Fprint(w, `{"id":"price_indie_month","active":true,"currency":"usd","unit_amount":2499,"recurring":{"interval":"month","interval_count":1},"currency_options":{"eur":{"unit_amount":2299}}}`); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	client := NewStripeManagedCheckout("key")
	client.baseURL = server.URL
	prices := VariantMap{"indie:monthly": "price_indie_month", "indie:annual": "price_indie_year", "studio:monthly": "price_studio_month", "studio:annual": "price_studio_year", "scale:monthly": "price_scale_month", "scale:annual": "price_scale_year"}
	catalog, err := NewStripeCatalog(client, "EUR", prices)
	if err != nil {
		t.Fatal(err)
	}
	price, err := catalog.GetVariant(context.Background(), "price_indie_month")
	if err != nil || price.Price != 2299 || price.Interval != "month" {
		t.Fatalf("price=%+v err=%v", price, err)
	}
	prices["indie:annual"] = prices["indie:monthly"]
	if _, err := NewStripeCatalog(client, "EUR", prices); err == nil {
		t.Fatal("duplicate price accepted")
	}
}
