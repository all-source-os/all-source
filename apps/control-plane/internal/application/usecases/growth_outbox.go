package usecases

import (
	"context"
	"errors"
	"log"
	"os"
	"strings"
	"time"

	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// GrowthConfig is the ADR-027 growth outbox configuration.
type GrowthConfig struct {
	Secret []byte
	// Token is POSTHOG_PROJECT_TOKEN, the public write-only project token.
	Token string
	// Tenant is GROWTH_TENANT_ID, the Core tenant the outbox stream lives in.
	Tenant      string
	TestTenants map[string]bool
	// TestEmailDomains is GROWTH_TEST_EMAIL_DOMAINS, lowercase.
	TestEmailDomains []string
	// Production is false outside GIN_MODE=release; every event is then test traffic.
	Production   bool
	PostHogBatch string
}

const (
	defaultGrowthTenant          = "growth"
	defaultGrowthTestEmailDomain = "test.all-source.xyz"
	defaultPostHogBatchURL       = "https://eu.i.posthog.com/batch/"
	growthDisabledLogTemplate    = "growth outbox disabled: %s not set (signup events, milestone sweep and PostHog forwarder off)"
)

// GrowthConfigFromEnv reads the growth configuration. ok is false, after one
// log line, when GROWTH_ID_SECRET or POSTHOG_PROJECT_TOKEN is unset.
func GrowthConfigFromEnv() (GrowthConfig, bool) {
	secret := os.Getenv("GROWTH_ID_SECRET")
	token := strings.TrimSpace(os.Getenv("POSTHOG_PROJECT_TOKEN"))
	switch {
	case secret == "":
		log.Printf(growthDisabledLogTemplate, "GROWTH_ID_SECRET")
		return GrowthConfig{}, false
	case token == "":
		log.Printf(growthDisabledLogTemplate, "POSTHOG_PROJECT_TOKEN")
		return GrowthConfig{}, false
	}
	tenant := strings.TrimSpace(os.Getenv("GROWTH_TENANT_ID"))
	if tenant == "" {
		tenant = defaultGrowthTenant
	}
	testTenants := map[string]bool{}
	for _, id := range strings.Split(os.Getenv("GROWTH_TEST_TENANTS"), ",") {
		if id = strings.TrimSpace(id); id != "" {
			testTenants[id] = true
		}
	}
	testDomains := []string{}
	for _, domain := range strings.Split(growthTestEmailDomainsEnv(), ",") {
		if domain = strings.ToLower(strings.TrimSpace(domain)); domain != "" {
			testDomains = append(testDomains, domain)
		}
	}
	return GrowthConfig{
		Secret:           []byte(secret),
		Token:            token,
		Tenant:           tenant,
		TestTenants:      testTenants,
		TestEmailDomains: testDomains,
		Production:       os.Getenv("GIN_MODE") == "release",
		PostHogBatch:     defaultPostHogBatchURL,
	}, true
}

// GrowthAppendResult is the output of TOOL_CALL(core.append_growth).
type GrowthAppendResult string

// Append outcomes: written, already written (a 409 on expected_version 0),
// failed (shape check or Core error), and disabled.
const (
	GrowthWritten        GrowthAppendResult = "written"
	GrowthAlreadyWritten GrowthAppendResult = "already_written"
	GrowthFailed         GrowthAppendResult = "failed"
	// GrowthDisabled means the outbox is off and nothing was attempted.
	GrowthDisabled GrowthAppendResult = "disabled"
)

type growthIngester interface {
	IngestEvent(ctx context.Context, req clients.IngestEventRequest) (*clients.IngestEventResponse, error)
}

// GrowthOutbox appends growth.* events to the growth tenant. A nil
// *GrowthOutbox is a disabled outbox: every method is safe and writes nothing.
type GrowthOutbox struct {
	core growthIngester
	cfg  GrowthConfig
	now  func() time.Time
}

// NewGrowthOutbox wires an outbox against Core.
func NewGrowthOutbox(core growthIngester, cfg GrowthConfig) *GrowthOutbox {
	return &GrowthOutbox{core: core, cfg: cfg, now: time.Now}
}

// Enabled reports whether the outbox writes.
func (o *GrowthOutbox) Enabled() bool { return o != nil }

// Config returns the outbox configuration.
func (o *GrowthOutbox) Config() GrowthConfig { return o.cfg }

// AID is the tenant's analytics id.
func (o *GrowthOutbox) AID(tenantID string) string {
	return growth.AnalyticsID(o.cfg.Secret, tenantID)
}

// TrafficRole is "test" when the request said analytics_test, the environment
// is not production, the tenant is listed in GROWTH_TEST_TENANTS, or the
// signup email is on a GROWTH_TEST_EMAIL_DOMAINS domain (the production smoke
// scripts sign up as *@test.all-source.xyz with timestamped ids).
func (o *GrowthOutbox) TrafficRole(tenantID string, analyticsTest bool, email string) string {
	if analyticsTest || !o.cfg.Production || o.cfg.TestTenants[tenantID] || o.testEmail(email) {
		return growth.TrafficTest
	}
	return growth.TrafficProduction
}

func (o *GrowthOutbox) testEmail(email string) bool {
	at := strings.LastIndex(email, "@")
	if at < 0 {
		return false
	}
	domain := strings.ToLower(strings.TrimSpace(email[at+1:]))
	for _, d := range o.cfg.TestEmailDomains {
		if domain == d {
			return true
		}
	}
	return false
}

// GrowthSignup describes one new workspace.
type GrowthSignup struct {
	TenantID       string
	Method         string
	PlanTier       string
	EventsBaseline int
	// Attribution must already be cleared by VERIFY(attribution_in_contract).
	Attribution   map[string]string
	AnalyticsTest bool
	// Email decides traffic_role only; it is never written.
	Email string
	// OccurredAt defaults to now.
	OccurredAt time.Time
	Backfilled bool
}

// RecordSignup appends growth.signup for a new workspace.
func (o *GrowthOutbox) RecordSignup(ctx context.Context, s GrowthSignup) GrowthAppendResult {
	if o == nil {
		return GrowthDisabled
	}
	tier := s.PlanTier
	if tier == "" {
		tier = TrialTierName
	}
	occurred := s.OccurredAt
	if occurred.IsZero() {
		occurred = o.now()
	}
	payload := map[string]any{
		"aid":             o.AID(s.TenantID),
		"plan_tier":       tier,
		"events_baseline": s.EventsBaseline,
		"occurred_at":     occurred.UTC().Format(time.RFC3339),
		"traffic_role":    o.TrafficRole(s.TenantID, s.AnalyticsTest, s.Email),
		"backfilled":      s.Backfilled,
	}
	// A backfilled signup has no known method; the schema makes it optional.
	if s.Method != "" {
		payload["method"] = s.Method
	}
	if len(s.Attribution) > 0 {
		payload["attribution"] = s.Attribution
	}
	return o.Append(ctx, s.TenantID, growth.EventSignup, payload)
}

func growthTestEmailDomainsEnv() string {
	if v, set := os.LookupEnv("GROWTH_TEST_EMAIL_DOMAINS"); set {
		return v
	}
	return defaultGrowthTestEmailDomain
}

type growthEventQuerier interface {
	QueryEvents(ctx context.Context, req clients.QueryEventsRequest) (*clients.QueryEventsResponse, error)
}

// ErrGrowthErasureUnknown means the erasure state could not be read; callers
// that would hand out an analytics id must then refuse.
var ErrGrowthErasureUnknown = errors.New("growth erasure state unknown")

// IsErased reports whether the tenant's analytics id has a growth.erased
// event. Any read failure is ErrGrowthErasureUnknown, never false.
func (o *GrowthOutbox) IsErased(ctx context.Context, tenantID string) (bool, error) {
	querier, ok := o.core.(growthEventQuerier)
	if !ok {
		return false, ErrGrowthErasureUnknown
	}
	resp, err := querier.QueryEvents(ctx, clients.QueryEventsRequest{
		TenantID: o.cfg.Tenant,
		EntityID: growth.EntityID(growth.EventErased, o.AID(tenantID)),
		Limit:    1,
	})
	if err != nil || resp == nil {
		return false, ErrGrowthErasureUnknown
	}
	return len(resp.Events) > 0, nil
}

// Append writes one growth event for subjectTenant at most once. Failures are
// logged and returned, never raised: the caller's own operation proceeds.
func (o *GrowthOutbox) Append(ctx context.Context, subjectTenant, eventType string, payload map[string]any) GrowthAppendResult {
	if o == nil {
		return GrowthDisabled
	}
	aid, ok := payload["aid"].(string)
	if !ok {
		log.Printf("[growth] %s not written: payload has no aid", eventType)
		return GrowthFailed
	}
	zero := uint64(0)
	req := clients.IngestEventRequest{
		EventType:       eventType,
		EntityID:        growth.EntityID(eventType, aid),
		TenantID:        o.cfg.Tenant,
		ExpectedVersion: &zero,
		Payload:         payload,
	}
	if err := o.verifyAppend(req, subjectTenant); err != nil {
		log.Printf("[growth] %s not written: %v", eventType, err)
		return GrowthFailed
	}
	if _, err := o.core.IngestEvent(ctx, req); err != nil {
		if errors.Is(err, clients.ErrVersionConflict) {
			return GrowthAlreadyWritten
		}
		log.Printf("[growth] %s not written: %v", eventType, err)
		return GrowthFailed
	}
	return GrowthWritten
}

var errGrowthTarget = errors.New("append target is not the growth tenant")
var errGrowthVersion = errors.New("append without expected_version 0")

// verifyAppend is the VERIFY in front of TOOL_CALL(core.append_growth).
func (o *GrowthOutbox) verifyAppend(req clients.IngestEventRequest, subjectTenant string) error {
	if req.TenantID != o.cfg.Tenant || req.TenantID == "" || req.TenantID == subjectTenant {
		return errGrowthTarget
	}
	if req.ExpectedVersion == nil || *req.ExpectedVersion != 0 {
		return errGrowthVersion
	}
	return growth.CheckShape(req.EventType, req.EntityID, req.Payload, subjectTenant)
}
