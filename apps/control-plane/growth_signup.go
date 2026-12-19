package main

import (
	"context"
	"net/http"
	"net/url"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/growth"
)

// oauthAttributionCookie carries validated signup attribution from the OAuth
// authorize request to its callback, beside oauth_redirect_to.
const oauthAttributionCookie = "oauth_attribution"

// growthSignupFields are the optional attribution fields every signup body
// accepts (ADR-027 §2). The web sends campaign fields and ai_referral only
// with analytics consent; discovery_source either way.
type growthSignupFields struct {
	Attribution   map[string]any `json:"attribution,omitempty"`
	AnalyticsTest bool           `json:"analytics_test,omitempty"`
	// Email is set by the handler from the signup request; it only decides
	// traffic_role and is never written.
	Email string `json:"-"`
}

// recordGrowthSignup appends growth.signup for a new workspace. It never
// fails the signup: the outcome is logged by the outbox and dropped here.
func (cp *ControlPlane) recordGrowthSignup(ctx context.Context, tenantID, method string, eventsBaseline int, fields growthSignupFields) {
	cp.growth.RecordSignup(ctx, usecases.GrowthSignup{
		TenantID:       tenantID,
		Method:         method,
		EventsBaseline: eventsBaseline,
		Attribution:    ValidateAttribution(fields.Attribution),
		AnalyticsTest:  fields.AnalyticsTest,
		Email:          fields.Email,
	})
}

// setOAuthAttributionCookie stores the in-contract attribution query
// parameters of an authorize request. Nothing valid, no cookie.
func setOAuthAttributionCookie(c *gin.Context, secure bool) {
	query := map[string]any{}
	for _, field := range growthAttributionFields {
		if v := c.Query(field); v != "" {
			query[field] = v
		}
	}
	values := url.Values{}
	for field, value := range ValidateAttribution(query) {
		values.Set(field, value)
	}
	if c.Query("analytics_test") == envValueTrue {
		values.Set("analytics_test", envValueTrue)
	}
	c.SetSameSite(http.SameSiteLaxMode)
	if len(values) == 0 {
		// An earlier authorize may have left a cookie; it must not attribute this one.
		c.SetCookie(oauthAttributionCookie, "", -1, "/api/v1/auth/oauth/", oauthCookieDomain(), secure, true)
		return
	}
	c.SetCookie(oauthAttributionCookie, values.Encode(), 600, "/api/v1/auth/oauth/", oauthCookieDomain(), secure, true)
}

// oauthAttributionFromCookie re-validates the cookie: it crossed the browser.
func oauthAttributionFromCookie(c *gin.Context) growthSignupFields {
	raw, err := c.Cookie(oauthAttributionCookie)
	if err != nil || raw == "" {
		return growthSignupFields{}
	}
	values, err := url.ParseQuery(raw)
	if err != nil {
		return growthSignupFields{}
	}
	candidates := map[string]any{}
	for _, field := range growthAttributionFields {
		if v := values.Get(field); v != "" {
			candidates[field] = v
		}
	}
	attribution := map[string]any{}
	for field, value := range ValidateAttribution(candidates) {
		attribution[field] = value
	}
	return growthSignupFields{
		Attribution:   attribution,
		AnalyticsTest: values.Get("analytics_test") == envValueTrue,
	}
}

// recordOAuthSignup writes growth.signup when the callback created a new
// workspace. Joining an existing tenant by invite is not a signup.
func (cp *ControlPlane) recordOAuthSignup(c *gin.Context, provider string, result *oauthUserResult, inviteToken, email string) {
	if result == nil || !result.IsNewUser || inviteToken != "" {
		return
	}
	method := growth.MethodOAuthGitHub
	if provider == providerGoogle {
		method = growth.MethodOAuthGoogle
	}
	fields := oauthAttributionFromCookie(c)
	fields.Email = email
	cp.recordGrowthSignup(c.Request.Context(), result.TenantID, method, 0, fields)
}
