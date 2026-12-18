package growth

import (
	"strings"
	"testing"
)

// Vector derived independently:
// printf 'onboard-alice-example-com' | openssl dgst -sha256 -hmac 'test-growth-secret' -binary | base32 | tr A-Z a-z | cut -c1-26
func TestAnalyticsIDFixedVector(t *testing.T) {
	got := AnalyticsID([]byte("test-growth-secret"), "onboard-alice-example-com")
	if want := "t_i25edhdzggyrkboqwyas5esw6t"; got != want {
		t.Fatalf("AnalyticsID = %q, want %q", got, want)
	}
	if !ValidAID(got) {
		t.Fatalf("%q does not match the aid pattern", got)
	}
}

func TestAnalyticsIDDependsOnSecretAndTenant(t *testing.T) {
	a := AnalyticsID([]byte("s1"), "tenant-a")
	if a == AnalyticsID([]byte("s2"), "tenant-a") || a == AnalyticsID([]byte("s1"), "tenant-b") {
		t.Fatal("aid must change with secret and tenant")
	}
}

const aid = "t_i25edhdzggyrkboqwyas5esw6t"

func validSignup() map[string]any {
	return map[string]any{
		"aid":             aid,
		"method":          "email",
		"plan_tier":       "trial",
		"events_baseline": 0,
		"attribution":     map[string]string{"campaign_source": "github", "discovery_source": "claude"},
		"occurred_at":     "2026-12-18T10:00:00Z",
		"traffic_role":    "production",
		"backfilled":      false,
	}
}

func TestCheckShapeAdmitsValidEvents(t *testing.T) {
	if err := CheckShape(EventSignup, EntityID(EventSignup, aid), validSignup(), "tenant-x"); err != nil {
		t.Fatalf("valid signup refused: %v", err)
	}
	milestone := map[string]any{"aid": aid, "occurred_at": "2026-12-18T10:00:00Z", "traffic_role": "test", "backfilled": true}
	for _, et := range []string{EventFirstEvent, EventFirstQuery, EventPaid, EventTrialExpired, EventErased} {
		if err := CheckShape(et, EntityID(et, aid), milestone, "tenant-x"); err != nil {
			t.Errorf("%s refused: %v", et, err)
		}
	}
}

func TestCheckShapeRefuses(t *testing.T) {
	cases := map[string]func(p map[string]any) (string, string){
		"tenant id value": func(p map[string]any) (string, string) {
			p["plan_tier"] = "tenant-x"
			return EventSignup, "plan_tier"
		},
		"tenant id in attribution": func(p map[string]any) (string, string) {
			p["attribution"] = map[string]string{"campaign_name": "tenant-x"}
			return EventSignup, "attribution"
		},
		"@ value": func(p map[string]any) (string, string) {
			p["attribution"] = map[string]string{"campaign_source": "a@b.c"}
			return EventSignup, "attribution"
		},
		"unknown key": func(p map[string]any) (string, string) {
			p["email"] = "nobody"
			return EventSignup, "email"
		},
		"bad aid": func(p map[string]any) (string, string) {
			p["aid"] = "t_UPPER"
			return EventSignup, "aid"
		},
		"missing occurred_at": func(p map[string]any) (string, string) {
			delete(p, "occurred_at")
			return EventSignup, "occurred_at"
		},
		"bad method": func(p map[string]any) (string, string) {
			p["method"] = "sso"
			return EventSignup, "method"
		},
		"bad traffic_role": func(p map[string]any) (string, string) {
			p["traffic_role"] = "staging"
			return EventSignup, "traffic_role"
		},
		"negative baseline": func(p map[string]any) (string, string) {
			p["events_baseline"] = -1
			return EventSignup, "events_baseline"
		},
		"unknown attribution key": func(p map[string]any) (string, string) {
			p["attribution"] = map[string]string{"utm_source": "github"}
			return EventSignup, "attribution"
		},
		"unknown event type": func(_ map[string]any) (string, string) {
			return "growth.milestone.other", "event_type"
		},
	}
	for name, mutate := range cases {
		p := validSignup()
		et, key := mutate(p)
		err := CheckShape(et, EntityID(EventSignup, aid), p, "tenant-x")
		if err == nil {
			t.Errorf("%s: admitted", name)
			continue
		}
		if !strings.Contains(err.Error(), key) {
			t.Errorf("%s: error %q does not name %q", name, err, key)
		}
	}
}

func TestCheckShapeRefusesMismatchedEntity(t *testing.T) {
	other := "t_aaaaaaaaaaaaaaaaaaaaaaaaaa"
	if err := CheckShape(EventSignup, EntityID(EventSignup, other), validSignup(), "tenant-x"); err == nil {
		t.Fatal("entity aid differing from payload aid admitted")
	}
	if err := CheckShape(EventPaid, EntityID(EventSignup, aid), validSignup(), "tenant-x"); err == nil {
		t.Fatal("entity kind differing from event type admitted")
	}
}

func TestErrorNeverCarriesTheValue(t *testing.T) {
	p := validSignup()
	p["attribution"] = map[string]string{"campaign_source": "secret@leak.example"}
	err := CheckShape(EventSignup, EntityID(EventSignup, aid), p, "tenant-x")
	if err == nil || strings.Contains(err.Error(), "leak") {
		t.Fatalf("error must name the key, not the value: %v", err)
	}
}
