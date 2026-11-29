package usecases

import (
	"context"
	"fmt"
	"strings"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// StripeSubscriptionReader provides the current provider state for reconciliation.
type StripeSubscriptionReader interface {
	Subscription(context.Context, string) (*clients.StripeSubscription, error)
}

// StripeSubscriptionUseCase serializes provider reads and updates per subscription.
type StripeSubscriptionUseCase struct {
	reader StripeSubscriptionReader
	update *UpdateSubscriptionMetadataUseCase
	prices clients.VariantMap
	locks  keyedMutex
}

// NewStripeSubscriptionUseCase requires a price-to-tier mapping for entitlement updates.
func NewStripeSubscriptionUseCase(reader StripeSubscriptionReader, update *UpdateSubscriptionMetadataUseCase, prices clients.VariantMap) *StripeSubscriptionUseCase {
	return &StripeSubscriptionUseCase{reader: reader, update: update, prices: prices}
}

// Sync reads current Stripe state so delayed webhooks cannot restore stale access.
func (uc *StripeSubscriptionUseCase) Sync(ctx context.Context, id string) error {
	unlock := uc.locks.lock(id)
	defer unlock()
	sub, err := uc.reader.Subscription(ctx, id)
	if err != nil {
		return err
	}
	if sub == nil || sub.Metadata["tenant_id"] == "" || len(sub.Items.Data) != 1 {
		return fmt.Errorf("stripe subscription requires tenant and one configured price")
	}
	priceID := sub.Items.Data[0].Price.ID
	var tier, period string
	for key, value := range uc.prices {
		if value == priceID {
			parts := strings.SplitN(key, ":", 2)
			if len(parts) == 2 {
				tier, period = parts[0], parts[1]
			}
			break
		}
	}
	if tier == "" || period == "" {
		return fmt.Errorf("stripe subscription price not configured")
	}
	switch sub.Status {
	case stripeStatusActive, "trialing", "past_due", "unpaid", "canceled", "incomplete", "incomplete_expired", "paused":
	default:
		return fmt.Errorf("unknown Stripe subscription status")
	}
	_, _, err = uc.update.UpsertSubscription(sub.Metadata["tenant_id"], sub.ID, entities.SubscriptionRef{Tier: tier, Status: sub.Status, CustomerID: sub.Customer, BillingPeriod: period, PaymentProvider: providerStripe})
	return err
}
