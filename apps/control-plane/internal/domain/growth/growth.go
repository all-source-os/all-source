// Package growth holds the pure parts of the ADR-027 growth outbox: the
// analytics id and VERIFY(growth_event_shape).
package growth

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base32"
	"regexp"
	"strings"
	"time"
)

// Event types appended to the growth tenant.
const (
	EventSignup       = "growth.signup"
	EventFirstEvent   = "growth.milestone.first_event"
	EventFirstQuery   = "growth.milestone.first_query"
	EventPaid         = "growth.milestone.paid"
	EventTrialExpired = "growth.milestone.trial_expired"
	EventErased       = "growth.erased"
)

// Signup methods.
const (
	MethodOnboard       = "onboard"
	MethodEmail         = "email"
	MethodOAuthGitHub   = "oauth_github"
	MethodOAuthGoogle   = "oauth_google"
	MethodAgentTrial    = "agent_trial"
	MethodAgentRegister = "agent_register"
)

// Traffic roles.
const (
	TrafficProduction = "production"
	TrafficTest       = "test"
)

var (
	aidPattern      = regexp.MustCompile(`^t_[a-z2-7]{26}$`)
	planTierPattern = regexp.MustCompile(`^[a-z_]{1,32}$`)
	aidEncoding     = base32.StdEncoding.WithPadding(base32.NoPadding)

	// kinds maps each event type to its entity-id kind.
	kinds = map[string]string{
		EventSignup:       "signup",
		EventFirstEvent:   "first_event",
		EventFirstQuery:   "first_query",
		EventPaid:         "paid",
		EventTrialExpired: "trial_expired",
		EventErased:       "erased",
	}
	methods = map[string]bool{
		MethodOnboard: true, MethodEmail: true, MethodOAuthGitHub: true,
		MethodOAuthGoogle: true, MethodAgentTrial: true, MethodAgentRegister: true,
	}
	attributionKeys = map[string]bool{
		"campaign_source": true, "campaign_medium": true, "campaign_name": true,
		"campaign_content": true, "ai_referral": true, "discovery_source": true,
	}
)

// AnalyticsID is "t_" + the first 26 characters of the lowercase base32 of
// HMAC-SHA256(secret, tenantID).
func AnalyticsID(secret []byte, tenantID string) string {
	mac := hmac.New(sha256.New, secret)
	mac.Write([]byte(tenantID))
	return "t_" + strings.ToLower(aidEncoding.EncodeToString(mac.Sum(nil)))[:26]
}

// ValidAID reports whether s has the analytics-id shape.
func ValidAID(s string) bool { return aidPattern.MatchString(s) }

// Kind is the entity-id kind of an event type ("signup", "paid", ...), or ""
// for a type outside the growth set.
func Kind(eventType string) string { return kinds[eventType] }

// EntityID is the growth entity an event of eventType for aid is written on.
func EntityID(eventType, aid string) string {
	return "growth-" + kinds[eventType] + ":" + aid
}

// ShapeError names the failing key, never its value: the value may be the
// very identifier the check exists to keep out of logs.
type ShapeError struct{ Key string }

func (e *ShapeError) Error() string { return "growth event shape: " + e.Key }

// CheckShape is VERIFY(growth_event_shape): a closed payload schema with no
// string value equal to subjectTenant and none containing "@".
func CheckShape(eventType, entityID string, payload map[string]any, subjectTenant string) error {
	kind, ok := kinds[eventType]
	if !ok {
		return &ShapeError{Key: "event_type"}
	}
	aid, ok := payload["aid"].(string)
	if !ok || !ValidAID(aid) {
		return &ShapeError{Key: "aid"}
	}
	if entityID != "growth-"+kind+":"+aid {
		return &ShapeError{Key: "entity_id"}
	}
	occurred, ok := payload["occurred_at"].(string)
	if !ok {
		return &ShapeError{Key: "occurred_at"}
	}
	if _, err := time.Parse(time.RFC3339, occurred); err != nil {
		return &ShapeError{Key: "occurred_at"}
	}
	for key, value := range payload {
		if err := checkField(key, value, subjectTenant); err != nil {
			return err
		}
	}
	return nil
}

func checkField(key string, value any, subjectTenant string) error {
	bad := &ShapeError{Key: key}
	switch key {
	case "aid", "occurred_at":
		return nil
	case "method":
		if s, ok := value.(string); !ok || !methods[s] {
			return bad
		}
	case "plan_tier":
		if s, ok := value.(string); !ok || !planTierPattern.MatchString(s) || s == subjectTenant {
			return bad
		}
	case "events_baseline":
		if n, ok := toInt(value); !ok || n < 0 {
			return bad
		}
	case "traffic_role":
		if s, ok := value.(string); !ok || (s != TrafficProduction && s != TrafficTest) {
			return bad
		}
	case "backfilled":
		if _, ok := value.(bool); !ok {
			return bad
		}
	case "attribution":
		fields, ok := attributionStrings(value)
		if !ok {
			return bad
		}
		for k, v := range fields {
			if !attributionKeys[k] || v == "" || v == subjectTenant || strings.Contains(v, "@") {
				return bad
			}
		}
	default:
		return bad
	}
	return nil
}

func attributionStrings(value any) (map[string]string, bool) {
	switch v := value.(type) {
	case map[string]string:
		return v, true
	case map[string]any:
		out := make(map[string]string, len(v))
		for k, raw := range v {
			s, ok := raw.(string)
			if !ok {
				return nil, false
			}
			out[k] = s
		}
		return out, true
	}
	return nil, false
}

func toInt(v any) (int64, bool) {
	switch n := v.(type) {
	case int:
		return int64(n), true
	case int64:
		return n, true
	case float64:
		if n != float64(int64(n)) {
			return 0, false
		}
		return int64(n), true
	}
	return 0, false
}
