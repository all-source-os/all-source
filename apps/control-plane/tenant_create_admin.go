package main

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"

	"github.com/gin-gonic/gin"
)

// operatorCreateTenant is the tenant create handler behind the id rule every
// later operator route needs. The handler alone accepts any id up to 255
// bytes, and a tenant whose id fails teamTenantPattern cannot get an owner or
// a JWKS source once it exists.
func (cp *ControlPlane) operatorCreateTenant(c *gin.Context) {
	body, err := io.ReadAll(c.Request.Body)
	if err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "request body could not be read"})
		return
	}
	var request struct {
		ID string `json:"id"`
	}
	if json.Unmarshal(body, &request) != nil || !teamTenantPattern.MatchString(request.ID) {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_tenant", "message": "tenant id must be 1-128 characters: letters, digits, - and _, starting with a letter or digit"})
		return
	}
	c.Request.Body = io.NopCloser(bytes.NewReader(body))
	cp.container.TenantHandler.Create(c)
}
