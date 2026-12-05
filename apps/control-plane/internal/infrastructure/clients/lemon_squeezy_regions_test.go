package clients

import "testing"

func TestRegionalStoresRejectIncompleteAndDuplicateConfiguration(t *testing.T) {
	base := newLemonSqueezyClient("http://example.invalid", "key", "1", VariantMap{"indie:monthly": "100"})
	t.Setenv("LEMON_SQUEEZY_API_KEY", "key")
	t.Setenv("LEMON_SQUEEZY_REGIONAL_STORES", `{"EUR":{"store_id":"2","variants":{}}}`)
	if _, err := NewRegionalStores(base); err == nil {
		t.Fatal("incomplete configuration accepted")
	}
	t.Setenv("LEMON_SQUEEZY_REGIONAL_STORES", `{"EUR":{"store_id":"2","variants":{"indie:monthly":"100","indie:annual":"102","studio:monthly":"103","studio:annual":"104","scale:monthly":"105","scale:annual":"106"}},"USD":{"store_id":"3","variants":{"indie:monthly":"201","indie:annual":"202","studio:monthly":"203","studio:annual":"204","scale:monthly":"205","scale:annual":"206"}}}`)
	if _, err := NewRegionalStores(base); err == nil {
		t.Fatal("duplicate variant accepted")
	}
	t.Setenv("LEMON_SQUEEZY_REGIONAL_STORES", `{"EUR":{"store_id":"2","variants":{"indie:monthly":"101","indie:annual":"102","studio:monthly":"103","studio:annual":"104","scale:monthly":"105","scale:annual":"106"}},"USD":{"store_id":"3","variants":{"indie:monthly":"201","indie:annual":"202","studio:monthly":"203","studio:annual":"204","scale:monthly":"205","scale:annual":"206"}}}`)
	stores, err := NewRegionalStores(base)
	if err != nil {
		t.Fatal(err)
	}
	currency, err := stores.CurrencyForVariant(203)
	if err != nil || currency != "USD" {
		t.Fatalf("currency=%s err=%v", currency, err)
	}
	currency, err = stores.CurrencyForSubscription(&SubscriptionResponse{StoreID: 2, VariantID: 999})
	if err != nil || currency != "EUR" {
		t.Fatalf("historical variant: currency=%s err=%v", currency, err)
	}
	if _, err = stores.CurrencyForSubscription(&SubscriptionResponse{StoreID: 99, VariantID: 203}); err == nil {
		t.Fatal("unknown store accepted")
	}
}
