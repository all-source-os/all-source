package internal

// stripeWebhookRegistered reports whether the Stripe webhook route is mounted.
// Egress-pack credits arrive on this route, so the subscription price map is not
// part of the decision.
func stripeWebhookRegistered(hasClient bool, webhookSecret string) bool {
	return hasClient && webhookSecret != ""
}
