package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/mail"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
)

// ownerInviteLifetime is shorter than a team invitation's, because an owner
// invitation carries full key custody of the tenant.
const ownerInviteLifetime = 72 * time.Hour

var errTeamHasAdmin = errors.New("team already has an administrator")

// registerOwnerInvitationRoutes mounts ADR-022 §4 on the operator group.
func (cp *ControlPlane) registerOwnerInvitationRoutes(admin *gin.RouterGroup) {
	admin.POST("/tenants/:id/owner-invitations", MaxBodySize(4*1024), cp.issueOwnerInvitation)
	admin.DELETE("/tenants/:id/owner-invitations", cp.withdrawOwnerInvitations)
	admin.GET("/owner-invitations/candidates", cp.ownerInvitationCandidates)
}

func (cp *ControlPlane) tenantExists(ctx context.Context, tenant string) (bool, error) {
	response, err := cp.workspaceRequest(ctx).Get("/api/v1/tenants/" + tenant)
	if err != nil {
		return false, errTeamUnavailable
	}
	switch response.StatusCode() {
	case http.StatusOK:
		return true, nil
	case http.StatusNotFound:
		return false, nil
	}
	return false, errTeamUnavailable
}

// editAdminlessTeam applies edit to the tenant's team record while it has no
// administrator, creating an empty record first when none exists.
func (cp *ControlPlane) editAdminlessTeam(ctx context.Context, tenant, actor string, edit func(*teamState) error) error {
	if _, found, err := cp.teamStateIfPresent(ctx, tenant); err != nil {
		return err
	} else if !found {
		if err := cp.createWorkspaceConfig(ctx, teamMembersConfigKey(tenant), teamState{
			SchemaVersion: 2, Members: []TeamMember{}, Invitations: map[string]teamInvitation{},
		}, actor); err != nil {
			return err
		}
	}
	for range 4 {
		snapshot, err := cp.readTeamSnapshot(ctx, tenant)
		if err != nil {
			return err
		}
		if countTeamAdmins(snapshot.State) > 0 {
			return errTeamHasAdmin
		}
		if err := edit(&snapshot.State); err != nil {
			return err
		}
		err = cp.saveTeamSnapshot(ctx, tenant, actor, snapshot)
		if !errors.Is(err, errTeamConflict) {
			return err
		}
	}
	return errTeamConflict
}

func respondOwnerInvitationError(c *gin.Context, err error) {
	if errors.Is(err, errTeamHasAdmin) {
		c.JSON(http.StatusConflict, gin.H{"error": "team_has_admin", "message": "this tenant already has a team administrator; they invite through the team page"})
		return
	}
	respondTeamError(c, err)
}

func (cp *ControlPlane) issueOwnerInvitation(c *gin.Context) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	var request struct {
		Email string `json:"email"`
	}
	decoder := json.NewDecoder(c.Request.Body)
	decoder.DisallowUnknownFields()
	email := ""
	if decoder.Decode(&request) == nil && decoder.Decode(new(any)) == io.EOF {
		email = strings.ToLower(strings.TrimSpace(request.Email))
	}
	if address, err := mail.ParseAddress(email); err != nil || address.Address != email || len(email) > 320 {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "body must be {email} with one valid address"})
		return
	}
	// A registered workspace's team record is written by its creator's first
	// login; an operator record written first would lock that login out.
	if workspaceIDPattern.MatchString(tenant) || (strings.HasPrefix(tenant, "email-") && authUserIDPattern.MatchString(strings.TrimPrefix(tenant, "email-")) && !strings.Contains(tenant, "-at-")) {
		c.JSON(http.StatusConflict, gin.H{"error": "team_has_admin", "message": "this workspace belongs to the account that created it"})
		return
	}
	ctx, cancel := context.WithTimeout(c.Request.Context(), 30*time.Second)
	defer cancel()
	exists, err := cp.tenantExists(ctx, tenant)
	if err != nil {
		respondTeamError(c, err)
		return
	}
	if !exists {
		c.JSON(http.StatusNotFound, gin.H{"error": "not_found", "message": "no such tenant"})
		return
	}
	token, err := generateInviteToken()
	if err != nil {
		respondTeamError(c, errTeamUnavailable)
		return
	}
	actor := "operator:" + operator
	now := time.Now().UTC()
	invitation := teamInvitation{Email: email, Role: roleAdmin, InvitedBy: actor, OperatorIssued: true,
		CreatedAt: now.Format(time.RFC3339Nano), ExpiresAt: now.Add(ownerInviteLifetime).Format(time.RFC3339Nano)}
	err = cp.editAdminlessTeam(ctx, tenant, actor, func(state *teamState) error {
		if len(state.Invitations) >= 128 {
			return errTeamConflict
		}
		state.Invitations[teamInviteDigest(token)] = invitation
		return nil
	})
	if err != nil {
		respondOwnerInvitationError(c, err)
		return
	}
	if err := cp.createWorkspaceConfig(ctx, teamInviteLookupKey(token), map[string]any{"version": 2, "tenant_id": tenant}, actor); err != nil {
		respondTeamError(c, err)
		return
	}
	if resolved, _, _, err := cp.lookupTeamInvitation(ctx, token); err != nil || resolved != tenant {
		respondTeamError(c, errTeamUnavailable)
		return
	}
	logClientKeyWrite("owner invitation issued", tenant, "-", actor)
	c.Header("Cache-Control", "no-store")
	c.JSON(http.StatusCreated, gin.H{"token": token, "email": email, "tenant_id": tenant, "expires_at": invitation.ExpiresAt})
}

func (cp *ControlPlane) withdrawOwnerInvitations(c *gin.Context) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	ctx, cancel := context.WithTimeout(c.Request.Context(), 30*time.Second)
	defer cancel()
	if _, found, err := cp.teamStateIfPresent(ctx, tenant); err != nil {
		respondTeamError(c, err)
		return
	} else if !found {
		c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "withdrawn": 0})
		return
	}
	withdrawn, saved := 0, false
	actor := "operator:" + operator
	for range 4 {
		snapshot, err := cp.readTeamSnapshot(ctx, tenant)
		if err != nil {
			respondTeamError(c, err)
			return
		}
		withdrawn = 0
		for digest, invitation := range snapshot.State.Invitations {
			if invitation.OperatorIssued && invitation.AcceptedBy == "" {
				delete(snapshot.State.Invitations, digest)
				withdrawn++
			}
		}
		if withdrawn == 0 {
			saved = true
			break
		}
		err = cp.saveTeamSnapshot(ctx, tenant, actor, snapshot)
		if err == nil {
			saved = true
			break
		}
		if !errors.Is(err, errTeamConflict) {
			respondTeamError(c, err)
			return
		}
	}
	if !saved {
		respondTeamError(c, errTeamConflict)
		return
	}
	logClientKeyWrite("owner invitations withdrawn", tenant, "-", actor)
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "withdrawn": withdrawn})
}
