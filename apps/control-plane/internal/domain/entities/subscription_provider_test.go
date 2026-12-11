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

func TestCanceledPrimaryKeepsLastProvider(t *testing.T) {
	subs := map[string]SubscriptionRef{
		"sub_stripe": {Tier: "studio", Status: "canceled", PaymentProvider: "stripe"},
		"123":        {Tier: "indie", Status: "expired", PaymentProvider: "lemonsqueezy"},
	}
	primary := PrimarySubscriptionFor(subs, "lemonsqueezy")
	if primary.Status != "canceled" || primary.Tier != "free" || primary.PaymentProvider != "stripe" {
		t.Fatalf("canceled primary = %+v, want free/canceled/stripe", primary)
	}
	if p := PrimarySubscriptionFor(map[string]SubscriptionRef{}, "lemonsqueezy"); p.PaymentProvider != "lemonsqueezy" {
		t.Fatalf("empty subs provider = %q, want default", p.PaymentProvider)
	}
}
