package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

const (
	selfServeTenant = "selfserve-tenant"
	selfServeOwner  = "oauth:google:owner"
	selfServeMember = "oauth:google:member"
)

// selfServeStack runs the tenant client-key routes behind the same auth,
// view-as and policy middleware the control plane mounts, against a real Core.
type selfServeStack struct {
	cp     *ControlPlane
	router *gin.Engine
}

func newSelfServeStack(t *testing.T) *selfServeStack {
	t.Helper()
	core := newWorkspaceCore(t)
	cp := core.controlPlane(t, core.url)
	gin.SetMode(gin.TestMode)
	router := gin.New()
	router.Use(AuthMiddleware(cp.authClient))
	router.Use(ViewAsWriteRefusal(nil))
	router.Use(PolicyMiddleware(NewPolicyEngine(), &AuditLogger{}))
	api := router.Group("/api/v1")
	api.Use(cp.enforceEgress)
	api.GET("/events/query", RequirePermission(entities.PermissionRead), func(c *gin.Context) { c.JSON(http.StatusOK, gin.H{"ok": true}) })
	cp.registerTenantClientKeyRoutes(api.Group("/tenants"))
	setWorkspaceConfig(t, cp, teamMembersConfigKey(selfServeTenant), []TeamMember{
		{UserID: selfServeOwner, Email: "owner@example.test", Role: roleAdmin, JoinedAt: "2026-12-11T00:00:00Z"},
		{UserID: selfServeMember, Email: "member@example.test", Role: roleMember, JoinedAt: "2026-12-11T00:00:00Z"},
	})
	return &selfServeStack{cp: cp, router: router}
}

func (s *selfServeStack) session(t *testing.T, subject, tenant string, edit func(*Claims)) string {
	t.Helper()
	claims := &Claims{UserID: subject, TenantID: tenant, Role: entities.RoleDeveloper, Email: subject + "@example.test",
		StandardClaims: jwt.StandardClaims{IssuedAt: time.Now().Unix(), ExpiresAt: time.Now().Add(time.Hour).Unix()}}
	if edit != nil {
		edit(claims)
	}
	token, err := jwt.NewWithClaims(jwt.SigningMethodHS256, claims).SignedString([]byte(s.cp.authClient.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	return token
}

func (s *selfServeStack) do(t *testing.T, bearer, method, path, body string, headers map[string]string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequestWithContext(t.Context(), method, path, strings.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+bearer)
	req.Header.Set("Content-Type", "application/json")
	for key, value := range headers {
		req.Header.Set(key, value)
	}
	recorder := httptest.NewRecorder()
	s.router.ServeHTTP(recorder, req)
	return recorder
}

func selfServePath(tenant, kid string) string {
	path := "/api/v1/tenants/" + tenant + "/client-keys"
	if kid != "" {
		path += "/" + kid
	}
	return path
}

func tenantAssertion(t *testing.T, f clientKeyFixture) string {
	t.Helper()
	return signAssertion(t, f, func(claims jwt.MapClaims, _ map[string]any) {
		claims["sub"] = selfServeTenant
		claims["jti"] = "jti-" + f.kid[:8] + "-" + time.Now().Format(time.RFC3339Nano)
	})
}

func signProof(t *testing.T, signer clientKeyFixture, claims jwt.MapClaims) string {
	t.Helper()
	token := jwt.NewWithClaims(jwt.SigningMethodES256, claims)
	token.Header["kid"] = signer.kid
	signed, err := token.SignedString(signer.private)
	if err != nil {
		t.Fatal(err)
	}
	return signed
}

func rotationBody(t *testing.T, parent, successor clientKeyFixture, scopes []string, revokeSelf bool, jti string) string {
	t.Helper()
	now := time.Now()
	claims := jwt.MapClaims{"iss": assertedClient, "sub": selfServeTenant, "aud": defaultAssertionAudience + rotationProofAudienceSuffix,
		"parent_kid": parent.kid, "successor_kid": successor.kid, "scopes": scopes, "revoke_self": revokeSelf,
		"jti": jti, "iat": now.Unix(), "exp": now.Add(time.Minute).Unix()}
	body, err := json.Marshal(map[string]any{
		"jwk":             map[string]any{"kty": "EC", "crv": "P-256", "x": successor.jwk.X, "y": successor.jwk.Y},
		"parent_proof":    signProof(t, parent, claims),
		"successor_proof": signProof(t, successor, claims),
	})
	if err != nil {
		t.Fatal(err)
	}
	return string(body)
}

func revokeProof(t *testing.T, f clientKeyFixture, jti string) map[string]string {
	t.Helper()
	now := time.Now()
	return map[string]string{clientKeyProofHeader: signProof(t, f, jwt.MapClaims{"iss": assertedClient, "sub": selfServeTenant,
		"aud": defaultAssertionAudience + revocationProofAudienceSuffix, "kid": f.kid, "jti": jti,
		"iat": now.Unix(), "exp": now.Add(time.Minute).Unix()})}
}

func errorCode(t *testing.T, recorder *httptest.ResponseRecorder) string {
	t.Helper()
	code, _ := decodeBody(t, recorder)["error"].(string)
	return code
}

func publicRegistration(t *testing.T, f clientKeyFixture, scopes ...string) string {
	t.Helper()
	return registrationBody(t, map[string]any{"kty": "EC", "crv": "P-256", "x": f.jwk.X, "y": f.jwk.Y}, scopes...)
}

func TestOwnerManagesClientKeysAgainstCore(t *testing.T) {
	s := newSelfServeStack(t)
	owner := s.session(t, selfServeOwner, selfServeTenant, nil)
	f := newClientKeyFixture(t)

	recorder := s.do(t, owner, http.MethodPost, selfServePath(selfServeTenant, ""), publicRegistration(t, f, managedScopeRead), nil)
	if body := decodeBody(t, recorder); recorder.Code != http.StatusCreated || body["kid"] != f.kid || body["source"] != clientKeySourceOwner {
		t.Fatalf("owner registration (policy layer must not refuse it): %d %s", recorder.Code, recorder.Body)
	}
	recorder = s.do(t, owner, http.MethodGet, selfServePath(selfServeTenant, ""), "", nil)
	if recorder.Code != http.StatusOK || !strings.Contains(recorder.Body.String(), f.kid) || !strings.Contains(recorder.Body.String(), `"event_count":1`) {
		t.Fatalf("owner list: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, f), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("the owner-registered key must authenticate: %d %s", recorder.Code, recorder.Body)
	}

	other := newClientKeyFixture(t)
	withPrivate := map[string]any{"kty": "EC", "crv": "P-256", "x": other.jwk.X, "y": other.jwk.Y, "d": other.privateJWK().D}
	offCurve := map[string]any{"kty": "EC", "crv": "P-256", "x": other.jwk.X, "y": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}
	wrongKid := map[string]any{"kty": "EC", "crv": "P-256", "x": other.jwk.X, "y": other.jwk.Y, "kid": f.kid}
	for name, tc := range map[string]struct {
		bearer, body string
		status       int
		code         string
	}{
		"private key":        {owner, registrationBody(t, withPrivate, managedScopeRead), http.StatusBadRequest, "private_key_refused"},
		"off curve":          {owner, registrationBody(t, offCurve, managedScopeRead), http.StatusBadRequest, "invalid_jwk"},
		"kid not thumbprint": {owner, registrationBody(t, wrongKid, managedScopeRead), http.StatusBadRequest, "invalid_jwk"},
		"team member":        {s.session(t, selfServeMember, selfServeTenant, nil), publicRegistration(t, other, managedScopeRead), http.StatusForbidden, "owner_required"},
		"other tenant":       {s.session(t, selfServeOwner, "another-tenant", nil), publicRegistration(t, other, managedScopeRead), http.StatusForbidden, "owner_required"},
		"view as":            {s.session(t, selfServeOwner, selfServeTenant, func(c *Claims) { c.ViewAs = true }), publicRegistration(t, other, managedScopeRead), http.StatusForbidden, ""},
		"demo":               {s.session(t, selfServeOwner, selfServeTenant, func(c *Claims) { c.IsDemo = true }), publicRegistration(t, other, managedScopeRead), http.StatusForbidden, "owner_required"},
	} {
		recorder := s.do(t, tc.bearer, http.MethodPost, selfServePath(selfServeTenant, ""), tc.body, nil)
		if recorder.Code != tc.status || (tc.code != "" && errorCode(t, recorder) != tc.code) {
			t.Fatalf("%s: %d %s", name, recorder.Code, recorder.Body)
		}
	}
	delegation, err := s.cp.authClient.SignDelegationJWT("control-plane", selfServeTenant, entities.RoleAdmin)
	if err != nil {
		t.Fatal(err)
	}
	if recorder := s.do(t, delegation, http.MethodPost, selfServePath(selfServeTenant, ""), publicRegistration(t, other, managedScopeRead), nil); recorder.Code != http.StatusForbidden {
		t.Fatalf("a delegation token is not an owner: %d %s", recorder.Code, recorder.Body)
	}

	noTeam := s.session(t, "oauth:google:placeholder", "onboard-placeholder-at-example-test", nil)
	if recorder := s.do(t, noTeam, http.MethodGet, selfServePath("onboard-placeholder-at-example-test", ""), "", nil); recorder.Code != http.StatusForbidden || errorCode(t, recorder) != "owner_required" {
		t.Fatalf("a tenant without a team record answers owner_required, not 503: %d %s", recorder.Code, recorder.Body)
	}

	if recorder := s.do(t, owner, http.MethodDelete, selfServePath(selfServeTenant, f.kid), "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("owner revoke: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, f), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusUnauthorized {
		t.Fatalf("the revoked key still authenticates: %d %s", recorder.Code, recorder.Body)
	}
}

func TestKeyRotationAgainstCore(t *testing.T) {
	previous := clientKeyRotationMinAge
	clientKeyRotationMinAge = 0
	t.Cleanup(func() { clientKeyRotationMinAge = previous })
	s := newSelfServeStack(t)
	owner := s.session(t, selfServeOwner, selfServeTenant, nil)
	kid1, kid2, kid3 := newClientKeyFixture(t), newClientKeyFixture(t), newClientKeyFixture(t)
	scopes := []string{managedScopeRead, managedScopeWrite}
	if recorder := s.do(t, owner, http.MethodPost, selfServePath(selfServeTenant, ""), publicRegistration(t, kid1, scopes...), nil); recorder.Code != http.StatusCreated {
		t.Fatalf("register kid1: %d %s", recorder.Code, recorder.Body)
	}
	post := selfServePath(selfServeTenant, "")

	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodPost, post, publicRegistration(t, kid2, managedScopeRead), nil); recorder.Code != http.StatusBadRequest {
		t.Fatalf("a bearer alone cannot register a key: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodPost, post, rotationBody(t, kid1, kid2, []string{managedScopeRead, managedSchemaWrite}, false, "esc"), nil); recorder.Code != http.StatusForbidden || errorCode(t, recorder) != "scope_escalation" {
		t.Fatalf("scope escalation: %d %s", recorder.Code, recorder.Body)
	}
	forged := rotationBody(t, kid1, kid2, []string{managedScopeRead}, false, "forged")
	var body map[string]any
	if err := json.Unmarshal([]byte(forged), &body); err != nil {
		t.Fatal(err)
	}
	body["successor_proof"] = body["parent_proof"]
	forgedBytes, err := json.Marshal(body)
	if err != nil {
		t.Fatal(err)
	}
	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodPost, post, string(forgedBytes), nil); recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != "invalid_proof" {
		t.Fatalf("a successor proof not signed by the successor: %d %s", recorder.Code, recorder.Body)
	}

	rotation := rotationBody(t, kid1, kid2, []string{managedScopeRead}, false, "rotate-1")
	recorder := s.do(t, tenantAssertion(t, kid1), http.MethodPost, post, rotation, nil)
	if body := decodeBody(t, recorder); recorder.Code != http.StatusCreated || body["kid"] != kid2.kid || body["registered_by_kid"] != kid1.kid || body["client_id"] != assertedClient {
		t.Fatalf("rotation: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodPost, post, rotation, nil); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "proof_replayed" {
		t.Fatalf("replayed proof: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodPost, post, rotationBody(t, kid1, kid3, []string{managedScopeRead}, false, "rotate-2"), nil); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "successor_exists" {
		t.Fatalf("second successor: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid2), http.MethodPost, post, rotationBody(t, kid2, kid3, []string{managedScopeRead}, false, "rotate-3"), nil); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "lineage_active" {
		t.Fatalf("a successor rotating while its parent is active: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid2), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("kid2 authenticates: %d %s", recorder.Code, recorder.Body)
	}

	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodDelete, selfServePath(selfServeTenant, kid2.kid), "", revokeProof(t, kid1, "rv-0")); recorder.Code != http.StatusForbidden || errorCode(t, recorder) != "own_key_only" {
		t.Fatalf("kid1 revoking kid2: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodDelete, selfServePath(selfServeTenant, kid1.kid), "", nil); recorder.Code != http.StatusBadRequest {
		t.Fatalf("self-revoke without proof: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid1), http.MethodDelete, selfServePath(selfServeTenant, kid1.kid), "", revokeProof(t, kid1, "rv-1")); recorder.Code != http.StatusOK {
		t.Fatalf("self-revoke: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid2), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("a successor outlives its self-revoked parent: %d %s", recorder.Code, recorder.Body)
	}

	// Leak path: kid2 rotates to kid3 and revokes itself; the owner cascades
	// from kid1, which is already revoked.
	if recorder := s.do(t, tenantAssertion(t, kid2), http.MethodPost, post, rotationBody(t, kid2, kid3, []string{managedScopeRead}, true, "rotate-4"), nil); recorder.Code != http.StatusCreated || decodeBody(t, recorder)["revoked_kid"] != kid2.kid {
		t.Fatalf("rotate with revoke_self: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, owner, http.MethodDelete, selfServePath(selfServeTenant, kid1.kid), "", nil); recorder.Code != http.StatusOK || len(decodeBody(t, recorder)["cascaded"].([]any)) != 0 {
		t.Fatalf("a revoked kid does not cascade by default: %d %s", recorder.Code, recorder.Body)
	}
	recorder = s.do(t, owner, http.MethodDelete, selfServePath(selfServeTenant, kid1.kid)+"?cascade=true", "", nil)
	if body := decodeBody(t, recorder); recorder.Code != http.StatusOK || body["already_revoked"] != true || len(body["cascaded"].([]any)) != 1 || body["cascaded"].([]any)[0] != kid3.kid {
		t.Fatalf("owner cascade through revoked links: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, kid3), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusUnauthorized {
		t.Fatalf("the leaked lineage's live key still authenticates: %d %s", recorder.Code, recorder.Body)
	}

	jwks := newClientKeyFixture(t)
	record := newClientKeyRecord(selfServeTenant, assertedClient, jwks.jwk, []string{managedScopeRead}, clientKeySourceJWKS, "jwks:test")
	if _, err := s.cp.authClient.writeClientKeyEvents(t.Context(), selfServeTenant, clientKeySourceOperator, func(ledger *clientKeyLedger) ([]clientKeyWrite, error) {
		writes, refusal := decideRegistration(ledger, record)
		if refusal != nil {
			return nil, refusal
		}
		return writes, nil
	}); err != nil {
		t.Fatal(err)
	}
	if recorder := s.do(t, tenantAssertion(t, jwks), http.MethodPost, post, rotationBody(t, jwks, newClientKeyFixture(t), []string{managedScopeRead}, false, "rotate-jwks"), nil); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "parent_is_jwks" {
		t.Fatalf("a JWKS key rotating by proof: %d %s", recorder.Code, recorder.Body)
	}
}

func TestClientKeyRoutesBypassPolicyAndEgressOnlyByTemplate(t *testing.T) {
	for path, want := range map[string]string{
		"/api/v1/tenants/t/client-keys":            "client_key",
		"/api/v1/tenants/t/client-keys/kid":        "client_key",
		"/api/v1/tenants/t/client-key-source":      "client_key",
		"/api/v1/tenants/t/client-key-source/sync": "client_key",
		"/api/v1/admin/tenants/t/client-keys/kid":  "client_key",
		"/api/v1/tenants/client-key-source/stats":  "tenant",
		"/api/v1/tenants/client-keys":              "tenant",
		"/api/v1/tenants/t/client-keys/kid/extra":  "tenant",
	} {
		if resource, _ := extractResourceAndOperation(http.MethodPost, path); resource != want {
			t.Fatalf("%s: resource %s, want %s", path, resource, want)
		}
		if billableEgressPath(path) != (want != "client_key") {
			t.Fatalf("%s: billable %v", path, billableEgressPath(path))
		}
	}
	for _, tc := range []struct {
		method, path string
		self         bool
	}{
		{http.MethodPost, "/api/v1/tenants/t/client-keys", true},
		{http.MethodDelete, "/api/v1/tenants/t/client-keys/kid", true},
		{http.MethodGet, "/api/v1/tenants/t/client-keys", false},
		{http.MethodPost, "/api/v1/admin/tenants/t/client-keys", false},
		{http.MethodPut, "/api/v1/tenants/t/client-key-source", false},
	} {
		if clientKeySelfRoute(tc.method, tc.path) != tc.self {
			t.Fatalf("%s %s: self route %v", tc.method, tc.path, !tc.self)
		}
	}
}

func TestManagedKeyNeverHoldsTheSelfScope(t *testing.T) {
	gin.SetMode(gin.TestMode)
	c, _ := gin.CreateTestContext(httptest.NewRecorder())
	c.Request = httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/api/v1/tenants/t/client-keys", http.NoBody)
	all := []string{managedScopeRead, managedScopeWrite, "queries:execute", "projections:read", managedProjectionWrite, managedSchemaRead, managedSchemaWrite}
	if managedKeyAllows(c, &managedKeyRecord{Scopes: all}, entities.RoleAdmin) {
		t.Fatal("a managed key with every scope reached the key self-service route")
	}
}

func TestOperatorOwnerInvitationAgainstCore(t *testing.T) {
	s := newSelfServeStack(t)
	const placeholder = "onboard-placeholder-at-example-test"
	if _, err := s.cp.createRegisteredWorkspace(t.Context(), placeholder, "placeholder"); err != nil {
		t.Fatal(err)
	}
	admin := gin.New()
	group := admin.Group("/api/v1/admin")
	group.Use(httphandlers.AdminAuthMiddleware(s.cp.authClient.jwtSecret))
	s.cp.registerOwnerInvitationRoutes(group)
	invite := func(bearer, tenant, body string) *httptest.ResponseRecorder {
		req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/api/v1/admin/tenants/"+tenant+"/owner-invitations", strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+bearer)
		recorder := httptest.NewRecorder()
		admin.ServeHTTP(recorder, req)
		return recorder
	}
	withdraw := func(tenant string) *httptest.ResponseRecorder {
		req := httptest.NewRequestWithContext(t.Context(), http.MethodDelete, "/api/v1/admin/tenants/"+tenant+"/owner-invitations", http.NoBody)
		req.Header.Set("Authorization", "Bearer "+operatorToken(t, s.cp.authClient))
		recorder := httptest.NewRecorder()
		admin.ServeHTTP(recorder, req)
		return recorder
	}
	operator := operatorToken(t, s.cp.authClient)

	if recorder := invite(s.session(t, selfServeOwner, placeholder, nil), placeholder, `{"email":"new-owner@example.test"}`); recorder.Code != http.StatusForbidden && recorder.Code != http.StatusUnauthorized {
		t.Fatalf("a non-operator issued an owner invitation: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := invite(operator, "no-such-tenant", `{"email":"new-owner@example.test"}`); recorder.Code != http.StatusNotFound {
		t.Fatalf("unknown tenant: %d %s", recorder.Code, recorder.Body)
	}
	if _, err := s.cp.createRegisteredWorkspace(t.Context(), selfServeTenant, "self serve"); err != nil {
		t.Fatal(err)
	}
	if recorder := invite(operator, selfServeTenant, `{"email":"new-owner@example.test"}`); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "team_has_admin" {
		t.Fatalf("a tenant with an admin: %d %s", recorder.Code, recorder.Body)
	}

	recorder := invite(operator, placeholder, `{"email":"wrong@example.test"}`)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("owner invitation: %d %s", recorder.Code, recorder.Body)
	}
	withdrawnToken, _ := decodeBody(t, recorder)["token"].(string)
	if recorder := withdraw(placeholder); recorder.Code != http.StatusOK || decodeBody(t, recorder)["withdrawn"] != float64(1) {
		t.Fatalf("withdraw: %d %s", recorder.Code, recorder.Body)
	}
	if _, _, err := s.cp.acceptTeamInvitation(t.Context(), withdrawnToken, "oauth:google:wrong", "wrong@example.test", "Wrong"); err == nil {
		t.Fatal("a withdrawn owner invitation was accepted")
	}

	recorder = invite(operator, placeholder, `{"email":"New-Owner@example.test"}`)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("owner invitation: %d %s", recorder.Code, recorder.Body)
	}
	token, _ := decodeBody(t, recorder)["token"].(string)
	recorder = invite(operator, placeholder, `{"email":"late@example.test"}`)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("a second pending owner invitation: %d %s", recorder.Code, recorder.Body)
	}
	lateToken, _ := decodeBody(t, recorder)["token"].(string)
	if _, _, err := s.cp.acceptTeamInvitation(t.Context(), token, "oauth:google:other", "other@example.test", "Other"); err == nil {
		t.Fatal("an owner invitation was accepted by another email")
	}
	const newOwner = "oauth:google:new-owner"
	tenant, admitted, err := s.cp.acceptTeamInvitation(t.Context(), token, newOwner, "new-owner@example.test", "New Owner")
	if err != nil || !admitted || tenant != placeholder {
		t.Fatalf("accept: %s %v %v", tenant, admitted, err)
	}
	assertTeamRole(t, s.cp, placeholder, newOwner, roleAdmin)
	assertAdminDetailMembers(t, s.cp, placeholder, newOwner)
	if _, _, err := s.cp.acceptTeamInvitation(t.Context(), lateToken, "oauth:google:late", "late@example.test", "Late"); err == nil {
		t.Fatal("an owner invitation was accepted after the team got an administrator")
	}
	if recorder := invite(operator, "email-someone", `{"email":"x@example.test"}`); recorder.Code != http.StatusConflict {
		t.Fatalf("a registered workspace got an owner invitation: %d %s", recorder.Code, recorder.Body)
	}
	if selected, found, err := s.cp.memberWorkspace(t.Context(), newOwner); err != nil || !found || selected != placeholder {
		t.Fatalf("the new owner's logins must land on the tenant: %s %v %v", selected, found, err)
	}
	f := newClientKeyFixture(t)
	if recorder := s.do(t, s.session(t, newOwner, placeholder, nil), http.MethodPost, selfServePath(placeholder, ""), publicRegistration(t, f, managedScopeRead), nil); recorder.Code != http.StatusCreated {
		t.Fatalf("the new owner registers a key: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := invite(operator, placeholder, `{"email":"second@example.test"}`); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "team_has_admin" {
		t.Fatalf("second owner invitation: %d %s", recorder.Code, recorder.Body)
	}

	// An admin-less team with a member: the owner invitation promotes them.
	const memberOnly = "memberonly-tenant"
	if _, err := s.cp.createRegisteredWorkspace(t.Context(), memberOnly, "member only"); err != nil {
		t.Fatal(err)
	}
	setWorkspaceConfig(t, s.cp, teamMembersConfigKey(memberOnly), []TeamMember{{UserID: selfServeMember, Email: "member@example.test", Role: roleMember, JoinedAt: "2026-12-11T00:00:00Z"}})
	recorder = invite(operator, memberOnly, `{"email":"member@example.test"}`)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("owner invitation on a member-only team: %d %s", recorder.Code, recorder.Body)
	}
	token, _ = decodeBody(t, recorder)["token"].(string)
	if _, _, err := s.cp.acceptTeamInvitation(t.Context(), token, selfServeMember, "member@example.test", "Member"); err != nil {
		t.Fatal(err)
	}
	assertTeamRole(t, s.cp, memberOnly, selfServeMember, roleAdmin)
}

// assertAdminDetailMembers reads the operator tenant detail through the typed
// Core client, the path GET /api/v1/admin/tenants/:id serves.
func assertAdminDetailMembers(t *testing.T, cp *ControlPlane, tenant, admin string) {
	t.Helper()
	token, err := cp.authClient.SignAPIKey("synthetic-admin", "test", entities.RoleAdmin)
	if err != nil {
		t.Fatal(err)
	}
	core := clients.NewCoreClientWithJWT(cp.client.BaseURL, token)
	detail, err := usecases.NewGetAdminTenantDetailUseCase(persistence.NewCoreTenantRepository(core), core).Execute(t.Context(), tenant)
	if err != nil {
		t.Fatal(err)
	}
	if detail.MemberCount != 1 || len(detail.Members) != 1 || detail.Members[0].ID != admin || detail.Members[0].Role != roleAdmin {
		t.Fatalf("admin detail of %s: count %d, members %+v", tenant, detail.MemberCount, detail.Members)
	}
}

func assertTeamRole(t *testing.T, cp *ControlPlane, tenant, subject, role string) {
	t.Helper()
	state, found, err := cp.teamStateIfPresent(t.Context(), tenant)
	if err != nil || !found || teamRole(state, subject) != role || countTeamAdmins(state) != 1 {
		t.Fatalf("team of %s: %v %v %+v", tenant, err, found, state.Members)
	}
}
