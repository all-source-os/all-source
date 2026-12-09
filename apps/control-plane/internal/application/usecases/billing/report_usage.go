package billing

import (
	"context"
	"fmt"
	"log"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// stripePaymentProvider is the subscription payment_provider value for Stripe-billed tenants.
const stripePaymentProvider = "stripe"

// StripeMeterReporter sends one billing meter event for a Stripe customer.
type StripeMeterReporter interface {
	ReportMeterEvent(ctx context.Context, eventName, customerID, identifier string, value int64) error
}

// ReportUsageUseCase reports overage to LemonSqueezy via metered billing API,
// or to a Stripe billing meter for Stripe-billed tenants.
// It tracks reported overage in tenant metadata to prevent double-reporting.
type ReportUsageUseCase struct {
	tenantRepo      repositories.TenantRepository
	auditRepo       repositories.AuditRepository
	lsClient        clients.LemonSqueezyClient
	calculateUC     *CalculateOverageUseCase
	stripeMeter     StripeMeterReporter
	stripeEventName string
}

// NewReportUsageUseCase creates a new ReportUsageUseCase.
func NewReportUsageUseCase(
	tenantRepo repositories.TenantRepository,
	auditRepo repositories.AuditRepository,
	lsClient clients.LemonSqueezyClient,
	calculateUC *CalculateOverageUseCase,
) *ReportUsageUseCase {
	return &ReportUsageUseCase{
		tenantRepo:  tenantRepo,
		auditRepo:   auditRepo,
		lsClient:    lsClient,
		calculateUC: calculateUC,
	}
}

// WithStripeMeter reports Stripe-billed tenants' overage as events on the named billing meter.
func (uc *ReportUsageUseCase) WithStripeMeter(meter StripeMeterReporter, eventName string) *ReportUsageUseCase {
	uc.stripeMeter = meter
	uc.stripeEventName = eventName
	return uc
}

// ReportResult holds the result of a single tenant's overage report.
type ReportResult struct {
	TenantID        string
	EventsReported  int64
	QueriesReported int64
	Skipped         bool
	Error           error
}

// Execute reports overage for a single tenant, computing the delta since the last report.
func (uc *ReportUsageUseCase) Execute(ctx context.Context, tenantID string) (*ReportResult, error) {
	result, err := uc.calculateUC.Execute(tenantID)
	if err != nil {
		return nil, fmt.Errorf("calculate overage for %s: %w", tenantID, err)
	}

	if !result.Enabled || (result.EventsOverage == 0 && result.QueriesOverage == 0) {
		return &ReportResult{TenantID: tenantID, Skipped: true}, nil
	}

	// Load tenant to get subscription item ID and last reported values
	tenant, err := uc.tenantRepo.FindByID(tenantID)
	if err != nil {
		return nil, err
	}

	sub := extractSubscription(tenant.Metadata)
	if sub.PaymentProvider == stripePaymentProvider {
		return uc.reportStripe(ctx, tenant, sub, result)
	}

	if uc.lsClient == nil || sub.SubscriptionItemID == "" {
		return &ReportResult{TenantID: tenantID, Skipped: true}, nil
	}

	overage := extractOverage(tenant.Metadata)

	// Compute delta since last report to prevent double-reporting
	eventsDelta := result.EventsOverage - overage.LastReportedEvents
	queriesDelta := result.QueriesOverage - overage.LastReportedQueries

	if eventsDelta <= 0 && queriesDelta <= 0 {
		return &ReportResult{TenantID: tenantID, Skipped: true}, nil
	}

	overage.EventsOverage = result.EventsOverage
	overage.QueriesOverage = result.QueriesOverage

	// Each metric's reported value is stored as soon as that metric is reported. A failed
	// store returns before the next metric is sent, so no delta is reported twice.
	if eventsDelta > 0 {
		err := uc.lsClient.ReportUsage(ctx, clients.ReportUsageRequest{
			SubscriptionItemID: sub.SubscriptionItemID,
			Quantity:           int(eventsDelta),
			Action:             "increment",
		})
		if err != nil {
			return nil, fmt.Errorf("report events overage for %s: %w", tenantID, err)
		}
		overage.LastReportedEvents = result.EventsOverage
		if err := uc.saveOverage(tenant, overage); err != nil {
			return nil, err
		}
	}

	// Report queries overage (using same subscription item — LemonSqueezy aggregates)
	if queriesDelta > 0 {
		err := uc.lsClient.ReportUsage(ctx, clients.ReportUsageRequest{
			SubscriptionItemID: sub.SubscriptionItemID,
			Quantity:           int(queriesDelta),
			Action:             "increment",
		})
		if err != nil {
			return nil, fmt.Errorf("report queries overage for %s: %w", tenantID, err)
		}
		overage.LastReportedQueries = result.QueriesOverage
		if err := uc.saveOverage(tenant, overage); err != nil {
			return nil, err
		}
	}

	uc.audit(tenantID, eventsDelta, queriesDelta)

	return &ReportResult{
		TenantID:        tenantID,
		EventsReported:  eventsDelta,
		QueriesReported: queriesDelta,
	}, nil
}

// reportStripe sends the overage delta as meter events for the tenant's Stripe customer.
// The identifier carries the cumulative total, so a retry of the same send is deduped by Stripe.
func (uc *ReportUsageUseCase) reportStripe(ctx context.Context, tenant *entities.Tenant, sub entities.SubscriptionMetadata, result *OverageResult) (*ReportResult, error) {
	overage := extractOverage(tenant.Metadata)
	if uc.stripeMeter == nil || overage.StripeMeteredItemID == "" {
		return &ReportResult{TenantID: tenant.ID, Skipped: true}, nil
	}
	if sub.CustomerID == "" {
		return nil, fmt.Errorf("stripe customer missing for tenant %s", tenant.ID)
	}

	period := periodStart(extractQuotas(tenant.Metadata), time.Now().UTC())
	if overage.LastReportedPeriod != period {
		overage.LastReportedEvents = 0
		overage.LastReportedQueries = 0
		overage.LastReportedPeriod = period
	}

	eventsDelta := result.EventsOverage - overage.LastReportedEvents
	queriesDelta := result.QueriesOverage - overage.LastReportedQueries
	if eventsDelta <= 0 && queriesDelta <= 0 {
		return &ReportResult{TenantID: tenant.ID, Skipped: true}, nil
	}

	overage.EventsOverage = result.EventsOverage
	overage.QueriesOverage = result.QueriesOverage

	if eventsDelta > 0 {
		if err := uc.stripeMeter.ReportMeterEvent(ctx, uc.stripeEventName, sub.CustomerID, stripeMeterIdentifier(tenant.ID, "events", period, result.EventsOverage), eventsDelta); err != nil {
			return nil, fmt.Errorf("report events overage for %s: %w", tenant.ID, err)
		}
		overage.LastReportedEvents = result.EventsOverage
		if err := uc.saveOverage(tenant, overage); err != nil {
			return nil, err
		}
	}

	if queriesDelta > 0 {
		if err := uc.stripeMeter.ReportMeterEvent(ctx, uc.stripeEventName, sub.CustomerID, stripeMeterIdentifier(tenant.ID, "queries", period, result.QueriesOverage), queriesDelta); err != nil {
			return nil, fmt.Errorf("report queries overage for %s: %w", tenant.ID, err)
		}
		overage.LastReportedQueries = result.QueriesOverage
		if err := uc.saveOverage(tenant, overage); err != nil {
			return nil, err
		}
	}

	uc.audit(tenant.ID, eventsDelta, queriesDelta)

	return &ReportResult{
		TenantID:        tenant.ID,
		EventsReported:  eventsDelta,
		QueriesReported: queriesDelta,
	}, nil
}

func stripeMeterIdentifier(tenantID, metric, period string, total int64) string {
	return fmt.Sprintf("%s:%s:%s:%d", tenantID, metric, period, total)
}

func (uc *ReportUsageUseCase) audit(tenantID string, eventsDelta, queriesDelta int64) {
	auditEvent, _ := entities.NewAuditEvent("billing.overage.reported", "report", "SCHEDULER", "/billing/overage") //nolint:errcheck
	auditEvent.WithResource("tenant", tenantID).WithTenant(tenantID)
	auditEvent.AddMetadata("events_delta", fmt.Sprintf("%d", eventsDelta))
	auditEvent.AddMetadata("queries_delta", fmt.Sprintf("%d", queriesDelta))
	_ = uc.auditRepo.Log(auditEvent) //nolint:errcheck
}

func (uc *ReportUsageUseCase) saveOverage(tenant *entities.Tenant, overage entities.OverageMetadata) error {
	if tenant.Metadata == nil {
		tenant.Metadata = make(map[string]interface{})
	}
	tenant.Metadata["overage"] = &overage
	if err := uc.tenantRepo.Update(tenant); err != nil {
		return fmt.Errorf("store reported overage for %s: %w", tenant.ID, err)
	}
	return nil
}

// ExecuteAll reports overage for all active tenants with overage.
func (uc *ReportUsageUseCase) ExecuteAll(ctx context.Context) []ReportResult {
	overages, err := uc.calculateUC.ExecuteAll()
	if err != nil {
		log.Printf("ReportUsage: failed to calculate overages: %v", err)
		return nil
	}

	var results []ReportResult
	for _, o := range overages {
		result, err := uc.Execute(ctx, o.TenantID)
		if err != nil {
			results = append(results, ReportResult{TenantID: o.TenantID, Error: err})
			continue
		}
		results = append(results, *result)
	}
	return results
}

// --- Metadata extraction helper for subscription ---

func extractSubscription(metadata map[string]interface{}) entities.SubscriptionMetadata {
	if metadata == nil {
		return entities.SubscriptionMetadata{}
	}
	raw, ok := metadata["subscription"]
	if !ok {
		return entities.SubscriptionMetadata{}
	}
	switch v := raw.(type) {
	case *entities.SubscriptionMetadata:
		return *v
	case entities.SubscriptionMetadata:
		return v
	case map[string]interface{}:
		return subscriptionFromMap(v)
	default:
		return entities.SubscriptionMetadata{}
	}
}

func subscriptionFromMap(m map[string]interface{}) entities.SubscriptionMetadata {
	s := entities.SubscriptionMetadata{}
	if v, ok := m["subscription_id"].(string); ok {
		s.SubscriptionID = v
	}
	if v, ok := m["subscription_item_id"].(string); ok {
		s.SubscriptionItemID = v
	}
	if v, ok := m["customer_id"].(string); ok {
		s.CustomerID = v
	}
	if v, ok := m["status"].(string); ok {
		s.Status = v
	}
	if v, ok := m["tier"].(string); ok {
		s.Tier = v
	}
	if v, ok := m["payment_provider"].(string); ok {
		s.PaymentProvider = v
	}
	return s
}
