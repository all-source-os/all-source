package entities

import "testing"

func TestEqualTierSubscriptionsHaveStablePrimary(t *testing.T) {
	subs := map[string]SubscriptionRef{
		"sub_stripe": {Tier: "indie", Status: "active", PaymentProvider: "stripe"},
		"123":        {Tier: "indie", Status: "active", PaymentProvider: "lemonsqueezy"},
	}
	for i := 0; i < 100; i++ {
		primary := PrimarySubscriptionFor(subs, "")
		if primary.SubscriptionID != "123" || primary.PaymentProvider != "lemonsqueezy" {
			t.Fatalf("unstable primary: %+v", primary)
		}
	}
}
