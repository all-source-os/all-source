package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/go-resty/resty/v2"

	"github.com/allsource/control-plane/internal"
	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

func signupControlPlane(t *testing.T, f *fakeGrowthCore) *ControlPlane {
	t.Helper()
	tenants := persistence.NewMemoryTenantRepository()
	audit := persistence.NewMemoryAuditRepository()
	createTenant := usecases.NewCreateTenantUseCase(tenants, audit)
	core := clients.NewCoreClientWithJWT(f.server.URL, "t")
	signer := func(tenantID, _ string, _ entities.Role) (string, error) { return "key-" + tenantID, nil }
	return &ControlPlane{
		client:     resty.New().SetBaseURL(f.server.URL).SetTimeout(5 * time.Second),
		authClient: NewAuthClient("synthetic-secret", f.server.URL),
		growth:     testGrowthOutbox(f),
		container: &internal.Container{
			CreateTenantUC:       createTenant,
			RegisterAgentUC:      usecases.NewRegisterAgentUseCase(createTenant, audit, core, signer),
			RegisterTrialAgentUC: usecases.NewRegisterTrialAgentUseCase(createTenant, audit, core, signer),
		},
	}
}

func postJSON(t *testing.T, handler gin.HandlerFunc, path, body string) *httptest.ResponseRecorder {
	t.Helper()
	gin.SetMode(gin.TestMode)
	router := gin.New()
	router.POST(path, handler)
	req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, path, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	rec := httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	return rec
}

func onlySignup(t *testing.T, f *fakeGrowthCore) map[string]any {
	t.Helper()
	signups := f.Growth(growth.EventSignup)
	if len(signups) != 1 {
		t.Fatalf("growth.signup appends = %d, want 1", len(signups))
	}
	if signups[0]["tenant_id"] != "growth" {
		t.Fatalf("signup written to %v", signups[0]["tenant_id"])
	}
	return asMap(t, signups[0]["payload"])
}

func TestOnboardWritesOneSignupWithValidatedAttribution(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	body := `{"email":"alice@example.com","discovery_source":"claude","analytics_test":true,
		"attribution":{"campaign_source":"github","campaign_medium":"evil","email":"alice@example.com"}}`
	if rec := postJSON(t, cp.OnboardHandler, "/api/v1/onboard/start", body); rec.Code != http.StatusCreated {
		t.Fatalf("onboard: %d %s", rec.Code, rec.Body)
	}
	p := onlySignup(t, f)
	if p["method"] != growth.MethodOnboard || p["traffic_role"] != growth.TrafficTest {
		t.Fatalf("payload: %v", p)
	}
	if want := float64(len(buildSampleEvents("x"))); p["events_baseline"] != want {
		t.Fatalf("events_baseline = %v, want %v", p["events_baseline"], want)
	}
	attr := asMap(t, p["attribution"])
	if len(attr) != 2 || attr["campaign_source"] != "github" || attr["discovery_source"] != "claude" {
		t.Fatalf("attribution: %v", attr)
	}
	if p["aid"] != cp.growth.AID("onboard-"+entities.TenantSlug("alice@example.com")) {
		t.Fatalf("aid = %v", p["aid"])
	}

	// A repeat onboard is a tenant conflict and writes nothing more.
	if rec := postJSON(t, cp.OnboardHandler, "/api/v1/onboard/start", body); rec.Code != http.StatusConflict {
		t.Fatalf("repeat onboard: %d", rec.Code)
	}
	onlySignup(t, f)
}

func TestOnboardAlreadyWrittenSignupIsHandled(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	f.entities["growth-signup:"+cp.growth.AID("onboard-"+entities.TenantSlug("alice@example.com"))] = true
	if rec := postJSON(t, cp.OnboardHandler, "/api/v1/onboard/start", `{"email":"alice@example.com"}`); rec.Code != http.StatusCreated {
		t.Fatalf("onboard with growth 409: %d %s", rec.Code, rec.Body)
	}
	if n := len(f.Growth(growth.EventSignup)); n != 0 {
		t.Fatalf("appends = %d", n)
	}
}

func TestSignupSucceedsWhenGrowthAppendFails(t *testing.T) {
	f := newFakeGrowthCore(t)
	f.fail = true
	cp := signupControlPlane(t, f)
	if rec := postJSON(t, cp.OnboardHandler, "/api/v1/onboard/start", `{"email":"alice@example.com"}`); rec.Code != http.StatusCreated {
		t.Fatalf("onboard: %d %s", rec.Code, rec.Body)
	}
	if rec := postJSON(t, cp.AgentRegisterHandler, "/api/v1/agents/register", `{"agent_name":"bot","agent_type":"mcp"}`); rec.Code != http.StatusCreated {
		t.Fatalf("agent register: %d %s", rec.Code, rec.Body)
	}
}

func TestSignupWithoutOutboxWritesNothing(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	cp.growth = nil
	if rec := postJSON(t, cp.OnboardHandler, "/api/v1/onboard/start", `{"email":"alice@example.com"}`); rec.Code != http.StatusCreated {
		t.Fatalf("onboard: %d %s", rec.Code, rec.Body)
	}
	if n := len(f.Growth(growth.EventSignup)); n != 0 {
		t.Fatalf("appends = %d", n)
	}
}

func TestAgentRegisterWritesAgentRegisterSignup(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	body := `{"agent_name":"bot","agent_type":"mcp","attribution":{"ai_referral":"claude.ai","campaign_name":"bad"}}`
	if rec := postJSON(t, cp.AgentRegisterHandler, "/api/v1/agents/register", body); rec.Code != http.StatusCreated {
		t.Fatalf("agent register: %d %s", rec.Code, rec.Body)
	}
	p := onlySignup(t, f)
	attr := asMap(t, p["attribution"])
	if p["method"] != growth.MethodAgentRegister || p["events_baseline"] != float64(0) || len(attr) != 1 || attr["ai_referral"] != "claude.ai" {
		t.Fatalf("payload: %v", p)
	}
}

func TestAgentTrialWritesAgentTrialSignup(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	if rec := postJSON(t, cp.AgentAnonymousTrialHandler, "/api/v1/agents/anonymous-trial", `{"analytics_test":true}`); rec.Code != http.StatusCreated {
		t.Fatalf("trial: %d %s", rec.Code, rec.Body)
	}
	p := onlySignup(t, f)
	if p["method"] != growth.MethodAgentTrial || p["traffic_role"] != growth.TrafficTest {
		t.Fatalf("payload: %v", p)
	}
	if _, ok := p["attribution"]; ok {
		t.Fatalf("empty attribution written: %v", p)
	}
}

func TestDemoStartWritesNoSignup(t *testing.T) {
	t.Setenv("DEMO_ENABLED", "true")
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	if rec := postJSON(t, cp.DemoStartHandler, "/api/v1/demo/start", `{}`); rec.Code != http.StatusCreated {
		t.Fatalf("demo: %d %s", rec.Code, rec.Body)
	}
	if n := len(f.Growth(growth.EventSignup)); n != 0 {
		t.Fatalf("demo wrote %d signups", n)
	}
}

func TestEmailRegisterWritesSignupForNewWorkspaceOnly(t *testing.T) {
	auth := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"token":"opaque","user":{"id":"user-123","email":"owner@example.test","name":"Example"}}`)) //nolint:errcheck // test response
	}))
	defer auth.Close()
	t.Setenv("AUTH_SERVICE_URL", auth.URL)
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	body := `{"name":"Example","email":"owner@example.test","password":"pw-123456",
		"attribution":{"campaign_source":"linkedin","discovery_source":"search"},"analytics_test":false}`
	if rec := postJSON(t, cp.RegisterHandler, "/api/v1/auth/register", body); rec.Code != http.StatusCreated {
		t.Fatalf("register: %d %s", rec.Code, rec.Body)
	}
	p := onlySignup(t, f)
	attr := asMap(t, p["attribution"])
	if p["method"] != growth.MethodEmail || p["traffic_role"] != growth.TrafficProduction || attr["campaign_source"] != "linkedin" || attr["discovery_source"] != "search" {
		t.Fatalf("payload: %v", p)
	}
	if p["aid"] != cp.growth.AID("email-user-123") {
		t.Fatalf("aid not the workspace's: %v", p["aid"])
	}
	// The same user registering again lands in the existing workspace.
	if rec := postJSON(t, cp.RegisterHandler, "/api/v1/auth/register", body); rec.Code != http.StatusCreated {
		t.Fatalf("repeat register: %d %s", rec.Code, rec.Body)
	}
	onlySignup(t, f)
}

func TestOAuthAuthorizeStoresOnlyValidatedAttribution(t *testing.T) {
	t.Setenv("GITHUB_CLIENT_ID", "id")
	t.Setenv("GITHUB_CLIENT_SECRET", "secret")
	gin.SetMode(gin.TestMode)
	router := gin.New()
	cp := &ControlPlane{}
	router.GET("/api/v1/auth/oauth/:provider", cp.OAuthAuthorize)
	q := url.Values{
		"campaign_source": {"github"}, "campaign_medium": {"evil"}, "ai_referral": {"chatgpt.com"},
		"discovery_source": {"claude"}, "analytics_test": {"true"}, "email": {"a@b.c"},
	}
	req := httptest.NewRequestWithContext(t.Context(), http.MethodGet, "/api/v1/auth/oauth/github?"+q.Encode(), nil)
	rec := httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	var cookie *http.Cookie
	for _, c := range rec.Result().Cookies() {
		if c.Name == oauthAttributionCookie {
			cookie = c
		}
	}
	if cookie == nil || !cookie.HttpOnly || cookie.MaxAge != 600 {
		t.Fatalf("attribution cookie missing or not httpOnly/600s: %+v", cookie)
	}
	raw, err := url.QueryUnescape(cookie.Value)
	if err != nil {
		t.Fatal(err)
	}
	got, err := url.ParseQuery(raw)
	if err != nil {
		t.Fatal(err)
	}
	want := url.Values{"campaign_source": {"github"}, "ai_referral": {"chatgpt.com"}, "discovery_source": {"claude"}, "analytics_test": {"true"}}
	if got.Encode() != want.Encode() {
		t.Fatalf("cookie = %v, want %v", got, want)
	}

	// Nothing to carry: no attribution value, only the expiry of a stale cookie.
	req = httptest.NewRequestWithContext(t.Context(), http.MethodGet, "/api/v1/auth/oauth/github?campaign_source=evil", nil)
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	for _, c := range rec.Result().Cookies() {
		if c.Name == oauthAttributionCookie && (c.Value != "" || c.MaxAge >= 0) {
			t.Fatalf("cookie set without valid fields: %+v", c)
		}
	}
}

func oauthCallbackContext(t *testing.T, cookie string) *gin.Context {
	t.Helper()
	rec := httptest.NewRecorder()
	c, _ := gin.CreateTestContext(rec)
	c.Request = httptest.NewRequestWithContext(t.Context(), http.MethodGet, "/api/v1/auth/oauth/github/callback", nil)
	if cookie != "" {
		c.Request.AddCookie(&http.Cookie{Name: oauthAttributionCookie, Value: url.QueryEscape(cookie)})
	}
	return c
}

func TestOAuthSignupWrittenForNewWorkspaceOnly(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	identity := &providerUserInfo{ProviderID: "42", Email: "dev@example.test", Name: "Dev", EmailVerified: true}
	cookie := "campaign_source=github&campaign_medium=nope&analytics_test=true"

	first, err := cp.completeOAuthSignIn(providerGitHub, identity, "")
	if err != nil || !first.IsNewUser {
		t.Fatalf("first sign-in: %+v %v", first, err)
	}
	cp.recordOAuthSignup(oauthCallbackContext(t, cookie), providerGitHub, first, "", identity.Email)
	p := onlySignup(t, f)
	attr := asMap(t, p["attribution"])
	if p["method"] != growth.MethodOAuthGitHub || p["traffic_role"] != growth.TrafficTest || len(attr) != 1 || attr["campaign_source"] != "github" {
		t.Fatalf("payload: %v", p)
	}
	if p["aid"] != cp.growth.AID(first.TenantID) {
		t.Fatal("aid not the new workspace's")
	}

	again, err := cp.completeOAuthSignIn(providerGitHub, identity, "")
	if err != nil || again.IsNewUser {
		t.Fatalf("returning sign-in: %+v %v", again, err)
	}
	cp.recordOAuthSignup(oauthCallbackContext(t, cookie), providerGitHub, again, "", identity.Email)
	onlySignup(t, f)
}

func TestOAuthSignupWithTestDomainEmailIsTestTraffic(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	identity := &providerUserInfo{ProviderID: "77", Email: "smoke@test.all-source.xyz", Name: "Smoke", EmailVerified: true}
	result, err := cp.completeOAuthSignIn(providerGoogle, identity, "")
	if err != nil || !result.IsNewUser {
		t.Fatalf("sign-in: %+v %v", result, err)
	}
	cp.recordOAuthSignup(oauthCallbackContext(t, ""), providerGoogle, result, "", identity.Email)
	if p := onlySignup(t, f); p["traffic_role"] != growth.TrafficTest {
		t.Fatalf("test-domain OAuth signup role = %v", p["traffic_role"])
	}
}

func TestOAuthAuthorizeWithoutAttributionClearsStaleCookie(t *testing.T) {
	gin.SetMode(gin.TestMode)
	rec := httptest.NewRecorder()
	c, _ := gin.CreateTestContext(rec)
	c.Request = httptest.NewRequestWithContext(t.Context(), http.MethodGet, "/api/v1/auth/oauth/github?campaign_source=evil.com", nil)
	setOAuthAttributionCookie(c, true)
	cleared := false
	for _, cookie := range rec.Result().Cookies() {
		if cookie.Name == oauthAttributionCookie && cookie.MaxAge < 0 {
			cleared = true
		}
	}
	if !cleared {
		t.Fatalf("stale oauth_attribution not cleared: %v", rec.Header().Values("Set-Cookie"))
	}
}

func TestOAuthInviteJoinWritesNothing(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := signupControlPlane(t, f)
	joined := &oauthUserResult{TenantID: "ws-existing", IsNewUser: true}
	cp.recordOAuthSignup(oauthCallbackContext(t, ""), providerGoogle, joined, "invite-token", "")
	if n := len(f.Growth(growth.EventSignup)); n != 0 {
		t.Fatalf("invite join wrote %d signups", n)
	}
}

func TestOAuthAttributionCookieRejectsTamperedValues(t *testing.T) {
	c := oauthCallbackContext(t, "campaign_source=evil.com&ai_referral=claude.ai&tenant_id=x")
	fields := oauthAttributionFromCookie(c)
	b, err := json.Marshal(fields.Attribution)
	if err != nil {
		t.Fatal(err)
	}
	if string(b) != `{"ai_referral":"claude.ai"}` || fields.AnalyticsTest {
		t.Fatalf("cookie fields: %s test=%v", b, fields.AnalyticsTest)
	}
}

func asMap(t *testing.T, v any) map[string]any {
	t.Helper()
	m, ok := v.(map[string]any)
	if !ok {
		t.Fatalf("expected a JSON object, got %T", v)
	}
	return m
}
