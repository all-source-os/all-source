package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"net/http"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain"
	"github.com/allsource/control-plane/internal/domain/entities"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

// operatorSetTenantPlan assigns a plan to a tenant that no billing provider
// manages. Core funds egress only from metadata.subscription, so a tenant
// without one, or on a tier Core's plan table does not price, cannot read
// until this route sets the plan and, where needed, an explicit allowance.
func (cp *ControlPlane) operatorSetTenantPlan(c *gin.Context) {
	auth, err := httphandlers.GetAdminAuthContext(c)
	if err != nil || auth.Role != entities.RoleAdmin || auth.UserID == "" {
		c.JSON(http.StatusForbidden, gin.H{"error": "forbidden", "message": "tenant plans are set by platform operators only"})
		return
	}
	operator := auth.UserID
	tenant := c.Param("id")
	if !teamTenantPattern.MatchString(tenant) {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_tenant", "message": "tenant id is invalid"})
		return
	}
	var request struct {
		Tier                string  `json:"tier"`
		Status              string  `json:"status"`
		EgressIncludedBytes *uint64 `json:"egress_included_bytes"`
	}
	body, err := c.GetRawData()
	if err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "request body could not be read"})
		return
	}
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "body must be {tier, status?, egress_included_bytes?} with a non-negative integer byte count"})
		return
	}
	if request.Status == "" {
		request.Status = "active"
	}
	result, err := cp.container.SetTenantPlanUC.Execute(c.Request.Context(), tenant, usecases.SetTenantPlanRequest{
		Tier: request.Tier, Status: request.Status, EgressIncludedBytes: request.EgressIncludedBytes, Actor: "operator:" + operator,
	})
	switch {
	case errors.Is(err, domain.ErrInvalidInput):
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_plan", "message": err.Error()})
		return
	case errors.Is(err, domain.ErrTenantNotFound):
		c.JSON(http.StatusNotFound, gin.H{"error": "not_found", "message": "no such tenant"})
		return
	case err != nil:
		c.JSON(http.StatusBadGateway, gin.H{"error": "subscription_write_failed", "message": "the plan was not written; nothing changed"})
		return
	}
	egress := gin.H{"requested": request.EgressIncludedBytes != nil, "configured": result.EgressConfigured}
	if request.EgressIncludedBytes != nil {
		egress["included_bytes"] = result.EgressIncludedBytes
	}
	response := gin.H{
		"tenant_id":    tenant,
		"subscription": gin.H{"tier": result.Tier, "status": result.Status, "applied": true},
		"egress":       egress,
		"updated_by":   "operator:" + operator,
	}
	if result.EgressError != nil {
		egress["error"] = result.EgressError.Error()
		response["error"] = "egress_configure_failed"
		response["message"] = "the plan was written but Core refused the egress configure; retry the same request"
		c.JSON(http.StatusBadGateway, response)
		return
	}
	c.JSON(http.StatusOK, response)
}
