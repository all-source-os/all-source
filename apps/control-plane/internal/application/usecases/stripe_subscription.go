package usecases

import (
	"context"
	"errors"
	"fmt"
	"strings"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// ErrStripeSubscriptionUnmapped reports a Stripe subscription with no
// metadata.tenant_id. Retrying cannot fix it; linking it to a tenant can.
var ErrStripeSubscriptionUnmapped = errors.New("stripe subscription has no tenant mapping")

// ErrStripeTenantMismatch reports a Stripe subscription whose metadata.tenant_id
// names a different tenant than the one being reconciled. Nothing is written.
var ErrStripeTenantMismatch = errors.New("stripe subscription tenant_id does not match the expected tenant")

// StripeSubscriptionReader provides the current provider state for reconciliation.
type StripeSubscriptionReader interface {
	Subscription(context.Context, string) (*clients.StripeSubscription, error)
}

// StripeSubscriptionUseCase serializes provider reads and updates per subscription.
type StripeSubscriptionUseCase struct {
	reader         StripeSubscriptionReader
	update         *UpdateSubscriptionMetadataUseCase
	prices         clients.VariantMap
	overagePriceID string
	locks          keyedMutex
}

// NewStripeSubscriptionUseCase requires a price-to-tier mapping for entitlement updates.
func NewStripeSubscriptionUseCase(reader StripeSubscriptionReader, update *UpdateSubscriptionMetadataUseCase, prices clients.VariantMap) *StripeSubscriptionUseCase {
	return &StripeSubscriptionUseCase{reader: reader, update: update, prices: prices}
}

// WithOveragePrice lets a subscription carry the metered overage item beside its licensed item.
func (uc *StripeSubscriptionUseCase) WithOveragePrice(priceID string) *StripeSubscriptionUseCase {
	uc.overagePriceID = priceID
	return uc
}

// Sync reads current Stripe state so delayed webhooks cannot restore stale access.
func (uc *StripeSubscriptionUseCase) Sync(ctx context.Context, id string) error {
	_, _, err := uc.sync(ctx, id, "", false)
	return err
}

// Reconcile is Sync that writes only when the stored ref differs, and only into
// expectedTenantID. changed reports whether a write happened.
func (uc *StripeSubscriptionUseCase) Reconcile(ctx context.Context, id, expectedTenantID string) (effectiveTier string, changed bool, err error) {
	return uc.sync(ctx, id, expectedTenantID, true)
}

func (uc *StripeSubscriptionUseCase) sync(ctx context.Context, id, expectedTenantID string, onlyIfChanged bool) (effectiveTier string, changed bool, err error) {
	unlock := uc.locks.lock(id)
	defer unlock()
	sub, err := uc.reader.Subscription(ctx, id)
	if err != nil {
		return "", false, err
	}
	if sub == nil {
		return "", false, fmt.Errorf("stripe subscription not found")
	}
	tenantID := sub.Metadata["tenant_id"]
	if tenantID == "" {
		return "", false, ErrStripeSubscriptionUnmapped
	}
	if expectedTenantID != "" && tenantID != expectedTenantID {
		return "", false, ErrStripeTenantMismatch
	}
	ref, err := uc.refFor(sub)
	if err != nil {
		return "", false, err
	}
	if onlyIfChanged {
		return uc.update.UpsertSubscriptionIfChanged(tenantID, sub.ID, ref)
	}
	effective, _, err := uc.update.UpsertSubscription(tenantID, sub.ID, ref)
	if err != nil {
		return "", false, err
	}
	return effective, true, nil
}

// Track records sub on tenantID under its provider ref without applying entitlements
// beyond the normal upsert. Used when a link's sync failed, so reconciliation can find it.
func (uc *StripeSubscriptionUseCase) Track(sub *clients.StripeSubscription, tenantID string) error {
	ref, err := uc.refFor(sub)
	if err != nil {
		return err
	}
	unlock := uc.locks.lock(sub.ID)
	defer unlock()
	_, _, err = uc.update.UpsertSubscriptionIfChanged(tenantID, sub.ID, ref)
	return err
}

// refFor maps a provider subscription to the tenant ref it entitles, or fails when
// its licensed price has no tier mapping or its status is not one this code knows.
func (uc *StripeSubscriptionUseCase) refFor(sub *clients.StripeSubscription) (entities.SubscriptionRef, error) {
	priceID, err := uc.licensedPriceID(sub)
	if err != nil {
		return entities.SubscriptionRef{}, err
	}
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
		return entities.SubscriptionRef{}, fmt.Errorf("stripe subscription price not configured")
	}
	switch sub.Status {
	case stripeStatusActive, "trialing", statusPastDue, unpaidStatus, "canceled", "incomplete", "incomplete_expired", "paused":
	default:
		return entities.SubscriptionRef{}, fmt.Errorf("unknown Stripe subscription status")
	}
	return entities.SubscriptionRef{Tier: tier, Status: sub.Status, CustomerID: sub.Customer, BillingPeriod: period, PaymentProvider: providerStripe}, nil
}

// licensedPriceID returns the price of the single item that is not the overage price.
func (uc *StripeSubscriptionUseCase) licensedPriceID(sub *clients.StripeSubscription) (string, error) {
	var licensed []string
	for _, item := range sub.Items.Data {
		if uc.overagePriceID != "" && item.Price.ID == uc.overagePriceID {
			continue
		}
		licensed = append(licensed, item.Price.ID)
	}
	if len(licensed) != 1 {
		return "", fmt.Errorf("stripe subscription requires one configured price")
	}
	return licensed[0], nil
}

// stripeLicensedItemID returns the ID of the item to swap on a plan change. A single item is
// the licensed item; with a metered item beside it, the item whose price is a configured plan price.
func stripeLicensedItemID(sub *clients.StripeSubscription, plans clients.VariantMap) (string, error) {
	if len(sub.Items.Data) == 1 {
		return sub.Items.Data[0].ID, nil
	}
	configured := make(map[string]bool, len(plans))
	for _, price := range plans {
		configured[price] = true
	}
	var matches []string
	for _, item := range sub.Items.Data {
		if configured[item.Price.ID] {
			matches = append(matches, item.ID)
		}
	}
	if len(matches) != 1 {
		return "", fmt.Errorf("stripe subscription has no unique licensed item")
	}
	return matches[0], nil
}
