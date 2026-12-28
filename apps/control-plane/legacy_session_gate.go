package main

import (
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/gin-gonic/gin"
)

// Sessions minted before legacyWorkspace required a recorded member carry an
// email-slug tenant for any login whose email slugged to it, for up to 7 days.
// Every OAuth session on such a tenant is rechecked against the team record.
// A refusal is cached briefly: an owner invitation accepted on another
// instance admits the same subject and tenant.
const (
	legacySessionMemberTTL  = 30 * time.Second
	legacySessionRefusalTTL = 5 * time.Second
	legacySessionEntries    = 4096
)

type legacySessionEntry struct {
	member  bool
	expires time.Time
}

type legacySessionCache struct {
	mu      sync.Mutex
	entries map[string]legacySessionEntry
}

func (l *legacySessionCache) lookup(key string, now time.Time) (member, ok bool) {
	l.mu.Lock()
	defer l.mu.Unlock()
	entry, found := l.entries[key]
	if !found || !now.Before(entry.expires) {
		return false, false
	}
	return entry.member, true
}

func (l *legacySessionCache) store(key string, member bool, now time.Time) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.entries == nil {
		l.entries = make(map[string]legacySessionEntry)
	}
	if len(l.entries) >= legacySessionEntries {
		for k, entry := range l.entries {
			if !now.Before(entry.expires) {
				delete(l.entries, k)
			}
		}
		if len(l.entries) >= legacySessionEntries {
			clear(l.entries)
		}
	}
	ttl := legacySessionRefusalTTL
	if member {
		ttl = legacySessionMemberTTL
	}
	l.entries[key] = legacySessionEntry{member: member, expires: now.Add(ttl)}
}

func (l *legacySessionCache) forget(tenant string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	for key := range l.entries {
		if strings.HasPrefix(key, tenant+"\x00") {
			delete(l.entries, key)
		}
	}
}

// emailSlugTenant reports whether a tenant id has the entities.TenantSlug(email)
// shape that the pre-team OAuth binding produced.
func emailSlugTenant(tenant string) bool {
	return strings.Contains(tenant, "-at-") && !workspaceIDPattern.MatchString(tenant)
}

// legacySessionGate runs after AuthMiddleware. API keys, assertions, managed
// keys and view-as tokens are not sessions from the slug binding and pass.
func (cp *ControlPlane) legacySessionGate() gin.HandlerFunc {
	return func(c *gin.Context) {
		claims := requestClaims(c)
		if claims == nil || claims.ViewAs || !strings.HasPrefix(claims.UserID, "oauth:") || !emailSlugTenant(claims.TenantID) {
			c.Next()
			return
		}
		if kind, err := credentialType(claims); err != nil || kind != humanKind {
			c.Next()
			return
		}
		key := claims.TenantID + "\x00" + claims.UserID
		now := time.Now()
		member, cached := cp.legacySessions.lookup(key, now)
		if !cached {
			state, found, err := cp.teamStateIfPresent(c.Request.Context(), claims.TenantID)
			if err != nil {
				c.Header("Retry-After", "5")
				c.AbortWithStatusJSON(http.StatusServiceUnavailable, gin.H{"error": "authority_unavailable", "message": "team membership is unavailable; retry shortly"})
				return
			}
			member = found && teamRole(state, claims.UserID) != ""
			cp.legacySessions.store(key, member, now)
		}
		if !member {
			c.AbortWithStatusJSON(http.StatusUnauthorized, gin.H{"error": "legacy_workspace_unclaimed", "message": "this session is not a recorded member of its workspace; sign in again"})
			return
		}
		c.Next()
	}
}
