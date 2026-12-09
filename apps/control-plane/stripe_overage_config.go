package main

import "errors"

// stripeOverageConfigError refuses startup when the Stripe overage meter and price
// are not set as a pair, or are set without a Stripe client to send them through.
func stripeOverageConfigError(meterEventName, overagePriceID string, stripeConfigured bool) error {
	if meterEventName == "" && overagePriceID == "" {
		return nil
	}
	if meterEventName == "" || overagePriceID == "" {
		return errors.New("STRIPE_OVERAGE_METER_EVENT_NAME and STRIPE_OVERAGE_PRICE_ID must be set together")
	}
	if !stripeConfigured {
		return errors.New("STRIPE_OVERAGE_METER_EVENT_NAME and STRIPE_OVERAGE_PRICE_ID require STRIPE_SECRET_KEY")
	}
	return nil
}
