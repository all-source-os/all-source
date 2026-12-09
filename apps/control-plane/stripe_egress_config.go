package main

import "errors"

// stripeEgressWebhookConfigError refuses startup when pack prices are set but the
// webhook that credits paid packs has no signing secret: the payments would be
// taken and never credited.
func stripeEgressWebhookConfigError(egressPriceMap, webhookSecret string) error {
	if egressPriceMap != "" && webhookSecret == "" {
		return errors.New("STRIPE_EGRESS_PACK_PRICE_MAP is set but STRIPE_WEBHOOK_SECRET is not; paid egress packs would never be credited")
	}
	return nil
}
