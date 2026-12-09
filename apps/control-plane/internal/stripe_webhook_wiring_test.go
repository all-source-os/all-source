package internal

import "testing"

// Asserts the route is mounted with a client and secret alone, so an egress-only deployment still receives pack payments.
func TestStripeWebhookRegisteredWithoutSubscriptionPriceMap(t *testing.T) {
	if !stripeWebhookRegistered(true, "whsec_test") {
		t.Fatal("client and secret configured, webhook not registered")
	}
	if stripeWebhookRegistered(false, "whsec_test") {
		t.Fatal("no client, webhook registered")
	}
	if stripeWebhookRegistered(true, "") {
		t.Fatal("no webhook secret, webhook registered")
	}
}
