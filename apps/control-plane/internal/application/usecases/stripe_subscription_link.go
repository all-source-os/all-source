package usecases

import (
	"context"
	"errors"
	"fmt"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
)

// ErrStripeSubscriptionLinkConflict reports a link request for a subscription
// already mapped to a different tenant. Re-homing is an explicit operator step.
var ErrStripeSubscriptionLinkConflict = errors.New("stripe subscription is already linked to another tenant")

// ErrStripeLinkWrittenSyncPending reports that tenant_id was written to Stripe, the entitlement
// sync failed, and the subscription was tracked on the tenant for the scheduled reconcile.
var ErrStripeLinkWrittenSyncPending = errors.New("stripe subscription linked; entitlement sync failed")

// ErrStripeLinkWrittenUntracked reports that tenant_id was written to Stripe, the sync failed,
// and the subscription could not be tracked on the tenant. Reconcile cannot find it.
var ErrStripeLinkWrittenUntracked = errors.New("stripe subscription linked; entitlement sync failed and not tracked")

// StripeSubscriptionTenantWriter writes metadata[tenant_id] onto a Stripe subscription.
type StripeSubscriptionTenantWriter interface {
	SetSubscriptionTenant(ctx context.Context, subID, tenantID string) error
}

// StripeSubscriptionLinkUseCase attaches a migrated Stripe subscription that has
// no tenant_id to a tenant, then syncs it so the tier applies without waiting
// for the next event.
type StripeSubscriptionLinkUseCase struct {
	reader  StripeSubscriptionReader
	writer  StripeSubscriptionTenantWriter
	tenants repositories.TenantRepository
	sync    *StripeSubscriptionUseCase
	audit   repositories.AuditRepository
}

// NewStripeSubscriptionLinkUseCase wires the link flow to the Stripe client and the tenant store.
func NewStripeSubscriptionLinkUseCase(
	reader StripeSubscriptionReader,
	writer StripeSubscriptionTenantWriter,
	tenants repositories.TenantRepository,
	sync *StripeSubscriptionUseCase,
	audit repositories.AuditRepository,
) *StripeSubscriptionLinkUseCase {
	return &StripeSubscriptionLinkUseCase{reader: reader, writer: writer, tenants: tenants, sync: sync, audit: audit}
}

// Execute links subID to tenantID. Linking a subscription already mapped to
// tenantID only re-syncs it.
func (uc *StripeSubscriptionLinkUseCase) Execute(ctx context.Context, subID, tenantID, adminUserID string) error {
	if _, err := uc.tenants.FindByID(tenantID); err != nil {
		return err
	}
	sub, err := uc.reader.Subscription(ctx, subID)
	if err != nil {
		return err
	}
	if sub == nil {
		return errors.New("stripe subscription not found")
	}
	current := sub.Metadata["tenant_id"]
	if current != "" && current != tenantID {
		return ErrStripeSubscriptionLinkConflict
	}
	if current != tenantID {
		if err := uc.writer.SetSubscriptionTenant(ctx, subID, tenantID); err != nil {
			return err
		}
	}
	if err := uc.sync.Sync(ctx, subID); err != nil {
		if trackErr := uc.sync.Track(sub, tenantID); trackErr != nil {
			return fmt.Errorf("%w: %w; %w", ErrStripeLinkWrittenUntracked, err, trackErr)
		}
		return fmt.Errorf("%w: %w", ErrStripeLinkWrittenSyncPending, err)
	}
	event, _ := entities.NewAuditEvent("admin.billing.stripe_subscription.linked", "link", "POST", "/api/v1/admin/billing/stripe-subscriptions/link") //nolint:errcheck
	event.WithUser(adminUserID, "").WithResource("subscription", subID).WithTenant(tenantID)
	_ = uc.audit.Log(event) //nolint:errcheck
	return nil
}
