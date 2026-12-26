package main

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

// Pre-team tenants are named by entities.TenantSlug, which maps
// jane@acme.co.uk and jane@acme-co.uk to the same id. Only a verified identity
// already in the tenant's team record enters, and that login pins the tenant.
func TestLegacyWorkspaceBindingRealCore(t *testing.T) {
	core := newWorkspaceCore(t)
	cp := core.controlPlane(t, core.url)
	ctx := t.Context()
	t.Setenv("ADMIN_EMAILS", "")
	legacyID := entities.TenantSlug("jane@acme.co.uk")
	if legacyID != entities.TenantSlug("jane@acme-co.uk") {
		t.Fatal("fixture no longer collides")
	}
	workspaceJSON(t, cp.client, http.MethodPost, "/api/v1/tenants", map[string]any{"id": legacyID, "name": "Jane"}, 201)
	setWorkspaceConfig(t, cp, teamMembersConfigKey(legacyID), []TeamMember{
		{UserID: "oauth:google:jane", Email: "jane@acme.co.uk", Role: roleAdmin},
		{UserID: "oauth:google:unverified", Email: "jane@acme.co.uk", Role: roleMember},
	})
	sign := func(id, email string, verified bool) (*oauthUserResult, error) {
		return cp.completeOAuthSignIn("google", &providerUserInfo{ProviderID: id, Email: email, Name: "Jane", EmailVerified: verified}, "")
	}

	if result, err := sign("unverified", "jane@acme.co.uk", false); !errors.Is(err, errLegacyWorkspaceUnclaimed) || result != nil {
		t.Fatalf("unverified email entered a legacy tenant: %v", err)
	}
	if result, err := sign("lookalike", "jane@acme-co.uk", true); !errors.Is(err, errLegacyWorkspaceUnclaimed) || result != nil {
		t.Fatalf("colliding email entered a legacy tenant: %v", err)
	}
	for _, subject := range []string{"oauth:google:unverified", "oauth:google:lookalike"} {
		if _, found, err := cp.workspaceConfig(ctx, workspaceRegistryKey(subject)); err != nil || found {
			t.Fatal("refused legacy login registered a replacement workspace")
		}
	}

	result, err := sign("jane", "jane@acme.co.uk", true)
	if err != nil || result == nil || result.TenantID != legacyID || result.IsNewUser {
		t.Fatalf("recorded member could not enter: %v", err)
	}
	if selected, found, err := cp.memberWorkspace(ctx, "oauth:google:jane"); err != nil || !found || selected != legacyID {
		t.Fatal("legacy login did not pin the tenant")
	}
	if state, found, err := cp.teamStateIfPresent(ctx, legacyID); err != nil || !found || teamRole(state, "oauth:google:jane") != roleAdmin || len(state.Members) != 2 {
		t.Fatal("legacy login changed the team record")
	}

	// The pointer, not the slug, selects the tenant from now on.
	core.restart(t)
	reopened := core.controlPlane(t, core.url)
	next, err := reopened.completeOAuthSignIn("google", &providerUserInfo{ProviderID: "jane", Email: "jane@elsewhere.example", Name: "Jane", EmailVerified: true}, "")
	if err != nil || next == nil || next.TenantID != legacyID {
		t.Fatalf("second login ignored the pointer: %v", err)
	}
}

// An operator owner invitation admits the owner of a tenant with no team
// record, and later logins need no invitation.
func TestLegacyWorkspaceOwnerInvitationRealCore(t *testing.T) {
	core := newWorkspaceCore(t)
	cp := core.controlPlane(t, core.url)
	t.Setenv("ADMIN_EMAILS", "")
	legacyID := entities.TenantSlug("owner@legacy.example")
	legacyTenant := map[string]any{"id": legacyID, "name": "Owner", "metadata": map[string]any{"subscription": map[string]any{"tier": "free"}}}
	workspaceJSON(t, cp.client, http.MethodPost, "/api/v1/tenants", legacyTenant, 201)
	emptyID := entities.TenantSlug("empty@legacy.example")
	workspaceJSON(t, cp.client, http.MethodPost, "/api/v1/tenants", map[string]any{"id": emptyID, "name": "Empty", "metadata": map[string]any{"subscription": map[string]any{"tier": "free"}}}, 201)
	// Core's tenant stats report the metered counter, as the admin list shows.
	workspaceJSON(t, cp.client, http.MethodPost, "/api/v1/tenants/"+legacyID+"/usage/increment", map[string]any{"count": 3}, 200)
	serviceKey, err := cp.authClient.SignAPIKey("synthetic-admin", "test", entities.RoleAdmin)
	if err != nil {
		t.Fatal(err)
	}
	cp.coreClient = clients.NewCoreClientWithJWT(core.url, serviceKey)
	if listed := ownerInvitationCandidateIDs(t, cp); len(listed) != 1 || listed[0] != legacyID {
		t.Fatalf("candidates before invitation: %v", listed)
	}
	owner := &providerUserInfo{ProviderID: "owner", Email: "owner@legacy.example", Name: "Owner", EmailVerified: true}
	if result, err := cp.completeOAuthSignIn("google", owner, ""); !errors.Is(err, errLegacyWorkspaceUnclaimed) || result != nil {
		t.Fatalf("legacy tenant without a team record issued a session: %v", err)
	}

	token := issueTestOwnerInvitation(t, cp, legacyID, owner.Email)
	accepted, err := cp.completeOAuthSignIn("google", owner, token)
	if err != nil || accepted == nil || accepted.TenantID != legacyID {
		t.Fatalf("owner invitation did not admit the owner: %v", err)
	}
	if state, found, err := cp.teamStateIfPresent(t.Context(), legacyID); err != nil || !found || teamRole(state, "oauth:google:owner") != roleAdmin {
		t.Fatal("owner invitation did not record the owner as admin")
	}
	if listed := ownerInvitationCandidateIDs(t, cp); len(listed) != 0 {
		t.Fatalf("candidates after the owner joined: %v", listed)
	}
	again, err := cp.completeOAuthSignIn("google", owner, "")
	if err != nil || again == nil || again.TenantID != legacyID {
		t.Fatalf("owner needed the invitation again: %v", err)
	}
}

func ownerInvitationRequest(t *testing.T, cp *ControlPlane, method, path, body string) *httptest.ResponseRecorder {
	t.Helper()
	admin := gin.New()
	group := admin.Group("/api/v1/admin")
	group.Use(httphandlers.AdminAuthMiddleware(cp.authClient.jwtSecret))
	cp.registerOwnerInvitationRoutes(group)
	req := httptest.NewRequestWithContext(t.Context(), method, "/api/v1/admin"+path, strings.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+operatorToken(t, cp.authClient))
	recorder := httptest.NewRecorder()
	admin.ServeHTTP(recorder, req)
	return recorder
}

func ownerInvitationCandidateIDs(t *testing.T, cp *ControlPlane) []string {
	t.Helper()
	recorder := ownerInvitationRequest(t, cp, http.MethodGet, "/owner-invitations/candidates", "")
	var body struct {
		Tenants []ownerInvitationCandidate `json:"tenants"`
		Count   int                        `json:"count"`
	}
	if recorder.Code != http.StatusOK || json.Unmarshal(recorder.Body.Bytes(), &body) != nil || body.Count != len(body.Tenants) {
		t.Fatalf("candidates: %d %s", recorder.Code, recorder.Body)
	}
	ids := make([]string, 0, len(body.Tenants))
	for _, tenant := range body.Tenants {
		ids = append(ids, tenant.TenantID)
	}
	return ids
}

func issueTestOwnerInvitation(t *testing.T, cp *ControlPlane, tenant, email string) string {
	t.Helper()
	recorder := ownerInvitationRequest(t, cp, http.MethodPost, "/tenants/"+tenant+"/owner-invitations", `{"email":"`+email+`"}`)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("owner invitation: %d %s", recorder.Code, recorder.Body)
	}
	return bodyString(t, recorder, "token")
}
