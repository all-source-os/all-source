package main

import (
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/domain/entities"
)

// Sessions the pre-team slug binding issued stay signed for 7 days; the gate
// admits them on a tenant-scoped route only while the subject is a recorded
// member of that tenant.
func TestLegacySessionGateRealCore(t *testing.T) {
	core := newWorkspaceCore(t)
	cp := core.controlPlane(t, core.url)
	t.Setenv("ADMIN_EMAILS", "")
	claimedID := entities.TenantSlug("jane@acme.co.uk")
	workspaceJSON(t, cp.client, http.MethodPost, "/api/v1/tenants", map[string]any{"id": claimedID, "name": "Jane"}, 201)
	setWorkspaceConfig(t, cp, teamMembersConfigKey(claimedID), []TeamMember{{UserID: "oauth:google:jane", Email: "jane@acme.co.uk", Role: roleAdmin}})
	unclaimedID := entities.TenantSlug("owner@legacy.example")
	workspaceJSON(t, cp.client, http.MethodPost, "/api/v1/tenants", map[string]any{"id": unclaimedID, "name": "Owner", "metadata": map[string]any{"subscription": map[string]any{"tier": "free"}}}, 201)

	lookalike := preGateSession(t, cp, "lookalike", "jane@acme-co.uk", claimedID)
	if code, body := legacySessionRequest(t, cp, lookalike); code != http.StatusUnauthorized || bodyString(t, body, "error") != "legacy_workspace_unclaimed" {
		t.Fatalf("look-alike pre-gate session: %d %s", code, body.Body)
	}
	if code, body := legacySessionRequest(t, cp, preGateSession(t, cp, "jane", "jane@acme.co.uk", claimedID)); code != http.StatusOK {
		t.Fatalf("recorded member refused: %d %s", code, body.Body)
	}
	fresh, err := cp.findOrCreateOAuthUser("google", "fresh", "fresh@example.test", "Fresh", "")
	if err != nil || fresh == nil {
		t.Fatalf("fresh signup: %v", err)
	}
	if code, body := legacySessionRequest(t, cp, fresh.Token); code != http.StatusOK {
		t.Fatalf("registered workspace session refused: %d %s", code, body.Body)
	}

	owner := preGateSession(t, cp, "owner", "owner@legacy.example", unclaimedID)
	if code, body := legacySessionRequest(t, cp, owner); code != http.StatusUnauthorized {
		t.Fatalf("session on a tenant without a team record: %d %s", code, body.Body)
	}
	token := issueTestOwnerInvitation(t, cp, unclaimedID, "owner@legacy.example")
	identity := &providerUserInfo{ProviderID: "owner", Email: "owner@legacy.example", Name: "Owner", EmailVerified: true}
	if accepted, err := cp.completeOAuthSignIn("google", identity, token); err != nil || accepted == nil || accepted.TenantID != unclaimedID {
		t.Fatalf("owner invitation: %v", err)
	}
	// The healed record clears this instance's cached refusal.
	if code, body := legacySessionRequest(t, cp, owner); code != http.StatusOK {
		t.Fatalf("healed tenant refused its owner: %d %s", code, body.Body)
	}

	unreadable := &ControlPlane{authClient: cp.authClient}
	if code, body := legacySessionRequest(t, unreadable, lookalike); code != http.StatusServiceUnavailable {
		t.Fatalf("unreadable team record did not fail closed: %d %s", code, body.Body)
	}
}

func preGateSession(t *testing.T, cp *ControlPlane, providerID, email, tenant string) string {
	t.Helper()
	now := time.Now()
	subject := "oauth:google:" + providerID
	token, err := jwt.NewWithClaims(jwt.SigningMethodHS256, &Claims{
		UserID: subject, Username: "Legacy", Email: email, Name: "Legacy", TenantID: tenant,
		Role: entities.RoleDeveloper, Provider: "google",
		StandardClaims: jwt.StandardClaims{ExpiresAt: now.Add(7 * 24 * time.Hour).Unix(), IssuedAt: now.Unix(), Issuer: "allsource", Subject: subject},
	}).SignedString([]byte(cp.authClient.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	return token
}

func legacySessionRequest(t *testing.T, cp *ControlPlane, token string) (int, *httptest.ResponseRecorder) {
	t.Helper()
	router := gin.New()
	router.Use(AuthMiddleware(cp.authClient), cp.legacySessionGate())
	router.GET("/api/v1/teams/members", RequirePermission(entities.PermissionRead), cp.ListMembersHandler)
	req := httptest.NewRequestWithContext(t.Context(), http.MethodGet, "/api/v1/teams/members", http.NoBody)
	req.Header.Set("Authorization", "Bearer "+token)
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, req)
	return recorder.Code, recorder
}
