package main

import "testing"

func TestStripeEgressWebhookConfigRequiresSecretForPackPrices(t *testing.T) {
	if err := stripeEgressWebhookConfigError(`{"gbp":"price_1"}`, ""); err == nil {
		t.Fatal("pack prices without webhook secret accepted")
	}
	if err := stripeEgressWebhookConfigError(`{"gbp":"price_1"}`, "whsec_test"); err != nil {
		t.Fatalf("pack prices with secret rejected: %v", err)
	}
	if err := stripeEgressWebhookConfigError("", ""); err != nil {
		t.Fatalf("no pack prices rejected: %v", err)
	}
}
