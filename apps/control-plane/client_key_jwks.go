package main

import (
	"context"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"math/rand/v2"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/google/uuid"
)

// ADR-022 §3: a tenant's JWKS URL is a source of registrations, fetched on a
// schedule and on demand. Verification never reads it.
const (
	clientKeySourcesIndexKey = "clientkey_sources_v1"
	clientKeySourcesLimit    = 1000
	jwksMaxURILength         = 2048
	jwksMaxBody              = 64 * 1024
	jwksMaxKeys              = 20
	jwksFetchTimeout         = 5 * time.Second
	jwksSweepInterval        = 15 * time.Minute
	jwksSweepJitter          = time.Minute
	jwksSweepDeadline        = 12 * time.Minute
	jwksSyncInterval         = time.Hour
	jwksClaimTTL             = 30 * time.Second
	jwksManualSyncSpacing    = time.Minute
	configPreconditionFailed = "Concurrency error: Configuration precondition failed"

	jwksOutcomeInvalidDocument     = "invalid_document"
	jwksOutcomeFetchFailed         = "fetch_failed"
	jwksOutcomePrivateKeyPublished = "private_key_published"
	jwksOutcomeDeferred            = "deferred"
)

var (
	errConfigConflict = errors.New("configuration changed")
	errSyncClaimed    = refuseClientKey(http.StatusConflict, "sync_in_progress", "a sync of this source is already running or not yet due")
)

func clientKeySourceConfigKey(tenant string) string { return "clientkey_source_v1." + tenant }
func clientKeyStatusConfigKey(tenant string) string { return "clientkey_source_status_v1." + tenant }

type clientKeySource struct {
	Version       int      `json:"version"`
	JWKSURI       string   `json:"jwks_uri"`
	ClientID      string   `json:"client_id"`
	Scopes        []string `json:"scopes"`
	RevokeMissing bool     `json:"revoke_missing"`
	UpdatedBy     string   `json:"updated_by"`
	UpdatedAt     string   `json:"updated_at"`
}

type jwksSkip struct {
	Kid    string `json:"kid,omitempty"`
	Reason string `json:"reason"`
}

type jwksSyncResult struct {
	At         string     `json:"at"`
	Outcome    string     `json:"outcome"`
	Kids       []string   `json:"kids"`
	ETag       string     `json:"etag,omitempty"`
	Registered []string   `json:"registered,omitempty"`
	Revoked    []string   `json:"revoked,omitempty"`
	Deferred   []string   `json:"deferred,omitempty"`
	Skipped    []jwksSkip `json:"skipped,omitempty"`
}

type jwksSyncStatus struct {
	Version      int             `json:"version"`
	NextDueAt    string          `json:"next_due_at"`
	RunningUntil string          `json:"running_until,omitempty"`
	Last         *jwksSyncResult `json:"last,omitempty"`
}

// --- Core config with revisions -------------------------------------------

func (cp *ControlPlane) configRead(ctx context.Context, key string) (value json.RawMessage, revision string, found bool, err error) {
	response, err := cp.workspaceRequest(ctx).Get("/api/v1/config/" + key)
	if err != nil {
		return nil, "", false, errKeyAuthorityUnavailable
	}
	if response.StatusCode() == http.StatusNotFound {
		return nil, "", false, nil
	}
	var entry struct {
		Key      string          `json:"key"`
		Value    json.RawMessage `json:"value"`
		Revision string          `json:"revision"`
	}
	if response.StatusCode() != http.StatusOK || json.Unmarshal(response.Body(), &entry) != nil || entry.Key != key {
		return nil, "", false, errKeyAuthorityUnavailable
	}
	if _, err := uuid.Parse(entry.Revision); err != nil {
		return nil, "", false, errKeyAuthorityUnavailable
	}
	return entry.Value, entry.Revision, true, nil
}

// configWrite writes key only if it is still at revision ("" means absent).
func (cp *ControlPlane) configWrite(ctx context.Context, key string, value any, actor, revision string) error {
	condition := map[string]string{"kind": "absent"}
	if revision != "" {
		condition = map[string]string{"kind": "revision", "revision": revision}
	}
	response, err := cp.workspaceRequest(ctx).SetBody(map[string]any{
		"key": key, "value": value, "changed_by": actor, "condition": condition,
	}).Post("/api/v1/config/conditional/set")
	if err != nil {
		return errKeyAuthorityUnavailable
	}
	var ack struct {
		Saved bool   `json:"saved"`
		Error string `json:"error"`
	}
	decodeErr := json.Unmarshal(response.Body(), &ack)
	if response.StatusCode() == http.StatusConflict && decodeErr == nil && ack.Error == configPreconditionFailed {
		return errConfigConflict
	}
	if response.StatusCode() != http.StatusOK || decodeErr != nil || !ack.Saved {
		return errKeyAuthorityUnavailable
	}
	return nil
}

func (cp *ControlPlane) configDelete(ctx context.Context, key string) error {
	response, err := cp.workspaceRequest(ctx).Delete("/api/v1/config/" + key)
	if err != nil {
		return errKeyAuthorityUnavailable
	}
	if code := response.StatusCode(); code != http.StatusOK && code != http.StatusNoContent && code != http.StatusNotFound {
		return errKeyAuthorityUnavailable
	}
	return nil
}

// editConfig applies edit to the decoded value under revision CAS; edit
// answers false to leave the record as it is.
func editConfig[T any](ctx context.Context, cp *ControlPlane, key, actor string, edit func(value *T, found bool) (write bool, err error)) error {
	for range 4 {
		raw, revision, found, err := cp.configRead(ctx, key)
		if err != nil {
			return err
		}
		var value T
		if found && json.Unmarshal(raw, &value) != nil {
			return errKeyAuthorityUnavailable
		}
		write, err := edit(&value, found)
		if err != nil || !write {
			return err
		}
		err = cp.configWrite(ctx, key, value, actor, revision)
		if !errors.Is(err, errConfigConflict) {
			return err
		}
	}
	return errConfigConflict
}

type clientKeySourcesIndex struct {
	Version int      `json:"version"`
	Tenants []string `json:"tenants"`
}

func (cp *ControlPlane) indexSource(ctx context.Context, tenant, actor string, add bool) error {
	return editConfig(ctx, cp, clientKeySourcesIndexKey, actor, func(index *clientKeySourcesIndex, _ bool) (bool, error) {
		index.Version = 1
		present := slices.Contains(index.Tenants, tenant)
		switch {
		case add && present, !add && !present:
			return false, nil
		case add && len(index.Tenants) >= clientKeySourcesLimit:
			return false, refuseClientKey(http.StatusConflict, "source_limit", "the platform's JWKS source limit is reached; ask an operator")
		case add:
			index.Tenants = append(index.Tenants, tenant)
			sort.Strings(index.Tenants)
		default:
			index.Tenants = slices.DeleteFunc(index.Tenants, func(t string) bool { return t == tenant })
		}
		return true, nil
	})
}

// --- URL and address checks -------------------------------------------------

func validJWKSURI(raw string) error {
	if raw == "" || len(raw) > jwksMaxURILength {
		return errors.New("jwks_uri must be 1-2048 bytes")
	}
	u, err := url.Parse(raw)
	if err != nil || u.Scheme != schemeHTTPS || u.Host == "" || u.User != nil || u.Fragment != "" || u.Opaque != "" {
		return errors.New("jwks_uri must be an absolute https URL with a host name, no userinfo and no fragment")
	}
	if _, err := netip.ParseAddr(strings.Trim(u.Hostname(), "[]")); err == nil {
		return errors.New("jwks_uri must name a host, not an IP address")
	}
	return nil
}

var deniedPrefixes = func() []netip.Prefix {
	cidrs := []string{"0.0.0.0/8", "100.64.0.0/10", "192.0.0.0/24", "198.18.0.0/15", "240.0.0.0/4",
		"64:ff9b::/96", "2002::/16", "100::/64", "2001:db8::/32", "::/96"}
	prefixes := make([]netip.Prefix, 0, len(cidrs))
	for _, cidr := range cidrs {
		prefixes = append(prefixes, netip.MustParsePrefix(cidr))
	}
	return prefixes
}()

// publicAddress admits only global unicast addresses outside every private,
// shared, reserved and translation range.
func publicAddress(addr netip.Addr) bool {
	addr = addr.Unmap()
	if !addr.IsValid() || !addr.IsGlobalUnicast() || addr.IsPrivate() {
		return false
	}
	for _, prefix := range deniedPrefixes {
		if prefix.Contains(addr) {
			return false
		}
	}
	return true
}

// jwksFetcher resolves the host itself and connects only to an address that
// passes allow. Tests replace resolve, allow and roots; production code never does.
type jwksFetcher struct {
	resolve func(ctx context.Context, host string) ([]netip.Addr, error)
	allow   func(netip.Addr) bool
	roots   *x509.CertPool
}

func newJWKSFetcher() *jwksFetcher {
	return &jwksFetcher{
		resolve: func(ctx context.Context, host string) ([]netip.Addr, error) {
			return net.DefaultResolver.LookupNetIP(ctx, "ip", host)
		},
		allow: publicAddress,
	}
}

var errAddressRefused = errors.New("jwks host resolves to a non-public address")

func (f *jwksFetcher) client() *http.Client {
	dialer := &net.Dialer{Timeout: jwksFetchTimeout}
	transport := &http.Transport{
		Proxy: nil,
		DialContext: func(ctx context.Context, network, address string) (net.Conn, error) {
			host, port, err := net.SplitHostPort(address)
			if err != nil {
				return nil, err
			}
			addrs, err := f.resolve(ctx, host)
			if err != nil || len(addrs) == 0 {
				return nil, fmt.Errorf("resolve %s: %w", host, err)
			}
			for _, addr := range addrs {
				if !f.allow(addr) {
					return nil, errAddressRefused
				}
			}
			return dialer.DialContext(ctx, network, net.JoinHostPort(addrs[0].Unmap().String(), port))
		},
		TLSClientConfig:       &tls.Config{MinVersion: tls.VersionTLS12, RootCAs: f.roots},
		ForceAttemptHTTP2:     true,
		TLSHandshakeTimeout:   jwksFetchTimeout,
		ResponseHeaderTimeout: jwksFetchTimeout,
		DisableKeepAlives:     true,
	}
	return &http.Client{
		Timeout:   jwksFetchTimeout,
		Transport: transport,
		CheckRedirect: func(*http.Request, []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
}

// fetch answers the body, the etag, whether the server said 304, and an
// outcome code on failure.
func (f *jwksFetcher) fetch(ctx context.Context, uri, etag string) (body []byte, responseETag string, notModified bool, outcome string) {
	if validJWKSURI(uri) != nil {
		return nil, "", false, jwksOutcomeInvalidDocument
	}
	ctx, cancel := context.WithTimeout(ctx, jwksFetchTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, uri, http.NoBody)
	if err != nil {
		return nil, "", false, jwksOutcomeFetchFailed
	}
	req.Header.Set("Accept", "application/json")
	if etag != "" {
		req.Header.Set("If-None-Match", etag)
	}
	response, err := f.client().Do(req)
	if err != nil {
		if errors.Is(err, errAddressRefused) {
			return nil, "", false, "address_refused"
		}
		return nil, "", false, jwksOutcomeFetchFailed
	}
	defer closeResponseBody(response)
	if response.StatusCode == http.StatusNotModified && etag != "" {
		return nil, etag, true, ""
	}
	if response.StatusCode != http.StatusOK {
		return nil, "", false, jwksOutcomeFetchFailed
	}
	body, err = io.ReadAll(io.LimitReader(response.Body, jwksMaxBody+1))
	if err != nil {
		return nil, "", false, jwksOutcomeFetchFailed
	}
	if len(body) > jwksMaxBody {
		return nil, "", false, "too_large"
	}
	responseETag = response.Header.Get("ETag")
	if len(responseETag) > 256 {
		responseETag = ""
	}
	return body, responseETag, false, ""
}

// admitJWKS applies the document rules. A key carrying d anywhere fails the
// whole document; other unsuitable keys are skipped and listed.
func admitJWKS(body []byte) (keys map[string]ecJWK, skipped []jwksSkip, outcome string) {
	var document struct {
		Keys []map[string]json.RawMessage `json:"keys"`
	}
	if json.Unmarshal(body, &document) != nil || document.Keys == nil {
		return nil, nil, jwksOutcomeInvalidDocument
	}
	if len(document.Keys) > jwksMaxKeys {
		return nil, nil, jwksOutcomeInvalidDocument
	}
	for _, key := range document.Keys {
		if _, private := key["d"]; private {
			return nil, nil, jwksOutcomePrivateKeyPublished
		}
	}
	admitted := map[string]ecJWK{}
	member := func(key map[string]json.RawMessage, name string) (string, bool) {
		raw, ok := key[name]
		if !ok {
			return "", false
		}
		var value string
		return value, json.Unmarshal(raw, &value) == nil
	}
	for _, key := range document.Keys {
		publisherKid, _ := member(key, "kid")
		if use, ok := member(key, "use"); ok && use != "sig" {
			skipped = append(skipped, jwksSkip{Kid: publisherKid, Reason: "use_not_sig"})
			continue
		}
		if alg, ok := member(key, "alg"); ok && alg != assertionAlg {
			skipped = append(skipped, jwksSkip{Kid: publisherKid, Reason: "alg_not_es256"})
			continue
		}
		jwk, refusal := parsePublicClientJWK(key, true)
		if refusal != nil {
			skipped = append(skipped, jwksSkip{Kid: publisherKid, Reason: "not_p256"})
			continue
		}
		admitted[jwk.thumbprint()] = jwk
	}
	return admitted, skipped, ""
}

func uriDigest(uri string) string {
	sum := sha256.Sum256([]byte(uri))
	return hex.EncodeToString(sum[:])
}

// --- one sync -----------------------------------------------------------------

func sortedKids(keys map[string]ecJWK) []string {
	kids := make([]string, 0, len(keys))
	for kid := range keys {
		kids = append(kids, kid)
	}
	sort.Strings(kids)
	return kids
}

// skipAllowed is VERIFY(skip_allowed): the last sync succeeded completely and
// the source has not changed since.
func skipAllowed(source *clientKeySource, last *jwksSyncResult, notModified bool, kids []string) bool {
	if last == nil || last.Outcome != "ok" || len(last.Deferred) > 0 {
		return false
	}
	updated, err := time.Parse(time.RFC3339Nano, source.UpdatedAt)
	synced, syncErr := time.Parse(time.RFC3339Nano, last.At)
	if err != nil || syncErr != nil || updated.After(synced) {
		return false
	}
	return notModified || slices.Equal(last.Kids, kids)
}

// syncSource runs one sync of tenant's source and answers its result.
func (cp *ControlPlane) syncSource(ctx context.Context, tenant string, source *clientKeySource, last *jwksSyncResult, renew func() error) *jwksSyncResult {
	now := time.Now().UTC()
	result := &jwksSyncResult{At: now.Format(time.RFC3339Nano), Kids: []string{}}
	etag := ""
	if last != nil && last.Outcome == "ok" {
		etag = last.ETag
	}
	body, responseETag, notModified, outcome := cp.jwks.fetch(ctx, source.JWKSURI, etag)
	if outcome != "" {
		result.Outcome = outcome
		return result
	}
	var admitted map[string]ecJWK
	if notModified {
		admitted = map[string]ecJWK{}
		result.Kids = slices.Clone(last.Kids)
	} else {
		admitted, result.Skipped, outcome = admitJWKS(body)
		if outcome != "" {
			result.Outcome = outcome
			return result
		}
		result.Kids = sortedKids(admitted)
	}
	result.ETag = responseETag
	if skipAllowed(source, last, notModified, result.Kids) {
		result.Outcome = "ok"
		return result
	}
	if notModified {
		// A 304 cannot be replayed into keys; fetch the document whole.
		return cp.syncSource(ctx, tenant, source, nil, renew)
	}
	digest := uriDigest(source.JWKSURI)
	a := cp.authClient
	actor := "jwks:" + digest[:16]
	landed, err := a.writeClientKeyEvents(ctx, tenant, clientKeySourceJWKS, func(ledger *clientKeyLedger) ([]clientKeyWrite, error) {
		// Renewed before every write attempt: a sync that lost its claim
		// writes nothing.
		if err := renew(); err != nil {
			return nil, err
		}
		result.Registered, result.Revoked, result.Deferred = nil, nil, nil
		allowance := ledger.automatedAllowance()
		stamp := time.Now().UTC().Format(time.RFC3339)
		var writes []clientKeyWrite
		if source.RevokeMissing && len(admitted) > 0 {
			var missing []string
			for kid, state := range ledger.states {
				if state.usable() && state.record.Source == clientKeySourceJWKS && state.record.SourceURISHA256 == digest {
					if _, listed := admitted[kid]; !listed {
						missing = append(missing, kid)
					}
				}
			}
			sort.Strings(missing)
			for _, kid := range missing {
				if allowance == 0 {
					result.Deferred = append(result.Deferred, kid)
					continue
				}
				allowance--
				result.Revoked = append(result.Revoked, kid)
				writes = append(writes, clientKeyWrite{eventType: clientKeyRevoked, kid: kid, payload: clientKeyRevocation{
					Kid: kid, RevokedAt: stamp, RevokedBy: actor, Source: clientKeySourceJWKS}})
			}
		}
		for _, kid := range sortedKids(admitted) {
			if ledger.states[kid] != nil {
				continue
			}
			if allowance == 0 {
				result.Deferred = append(result.Deferred, kid)
				continue
			}
			record := newClientKeyRecord(tenant, source.ClientID, admitted[kid], source.Scopes, clientKeySourceJWKS, actor)
			record.SourceURISHA256 = digest
			allowance--
			result.Registered = append(result.Registered, kid)
			writes = append(writes, clientKeyWrite{eventType: clientKeyRegistered, kid: kid, payload: record})
		}
		return writes, nil
	})
	result.Registered, result.Revoked = nil, nil
	if errors.Is(err, errSyncClaimed) {
		result.Outcome = "claim_lost"
		return result
	}
	if err == nil {
		for _, write := range landed {
			if write.revocation() {
				result.Revoked = append(result.Revoked, write.kid)
			} else {
				result.Registered = append(result.Registered, write.kid)
			}
		}
	}
	var refusal *clientKeyRefusalError
	switch {
	case err == nil && len(result.Deferred) > 0:
		result.Outcome = jwksOutcomeDeferred
	case err == nil:
		result.Outcome = "ok"
	case errors.As(err, &refusal) && (refusal.code == "key_history_full" || refusal.code == "key_write_rate" || refusal.code == "authority_conflict"):
		result.Outcome = refusal.code
	case errors.Is(err, errKeyAuthorityUnavailable):
		result.Outcome = "authority_unavailable"
	default:
		result.Outcome = "authority_invalid"
	}
	if result.Outcome != "ok" {
		result.ETag = ""
	}
	for _, kid := range result.Registered {
		logClientKeyWrite("registered", tenant, kid, actor)
	}
	for _, kid := range result.Revoked {
		logClientKeyWrite("revoked", tenant, kid, actor)
	}
	return result
}

// runSourceSync claims the tenant through its status record, syncs, and
// records the outcome. due=false runs even before next_due_at (on demand).
func (cp *ControlPlane) runSourceSync(ctx context.Context, tenant string, due bool) (*jwksSyncResult, error) {
	raw, _, found, err := cp.configRead(ctx, clientKeySourceConfigKey(tenant))
	if err != nil {
		return nil, err
	}
	if !found {
		return nil, refuseClientKey(http.StatusNotFound, "not_found", "this tenant has no JWKS source")
	}
	var source clientKeySource
	if json.Unmarshal(raw, &source) != nil {
		return nil, errKeyAuthorityUnavailable
	}
	var last *jwksSyncResult
	claimed := false
	var claimUntil string
	claim := func(status *jwksSyncStatus, _ bool) (bool, error) {
		now := time.Now().UTC()
		if running, err := time.Parse(time.RFC3339Nano, status.RunningUntil); err == nil && now.Before(running) {
			return false, nil
		}
		if next, err := time.Parse(time.RFC3339Nano, status.NextDueAt); due && err == nil && now.Before(next) {
			return false, nil
		}
		status.Version = 1
		status.RunningUntil = now.Add(jwksClaimTTL).Format(time.RFC3339Nano)
		claimUntil = status.RunningUntil
		last = status.Last
		claimed = true
		return true, nil
	}
	if err := editConfig(ctx, cp, clientKeyStatusConfigKey(tenant), "jwks-sync", claim); err != nil {
		return nil, err
	}
	if !claimed {
		return nil, errSyncClaimed
	}
	// renew extends this machine's claim; it fails once another machine
	// has taken the tenant over after a lapse.
	renew := func() error {
		return editConfig(ctx, cp, clientKeyStatusConfigKey(tenant), "jwks-sync", func(status *jwksSyncStatus, _ bool) (bool, error) {
			if status.RunningUntil != claimUntil {
				return false, errSyncClaimed
			}
			status.RunningUntil = time.Now().UTC().Add(jwksClaimTTL).Format(time.RFC3339Nano)
			claimUntil = status.RunningUntil
			return true, nil
		})
	}
	result := cp.syncSource(ctx, tenant, &source, last, renew)
	if result.Outcome == "claim_lost" {
		return nil, errSyncClaimed
	}
	err = editConfig(ctx, cp, clientKeyStatusConfigKey(tenant), "jwks-sync", func(status *jwksSyncStatus, _ bool) (bool, error) {
		if status.RunningUntil != claimUntil {
			return false, errSyncClaimed
		}
		status.Version = 1
		status.RunningUntil = ""
		status.NextDueAt = time.Now().UTC().Add(jwksSyncInterval).Format(time.RFC3339Nano)
		status.Last = result
		return true, nil
	})
	return result, err
}

// --- routes --------------------------------------------------------------------

func (cp *ControlPlane) registerClientKeySourceRoutes(tenants *gin.RouterGroup) {
	tenants.PUT("/:id/client-key-source", MaxBodySize(8*1024), cp.putClientKeySource)
	tenants.GET("/:id/client-key-source", cp.getClientKeySource)
	tenants.DELETE("/:id/client-key-source", cp.deleteClientKeySource)
	tenants.POST("/:id/client-key-source/sync", cp.syncClientKeySource)
}

func (cp *ControlPlane) registerClientKeySourceAdminRoutes(admin *gin.RouterGroup) {
	admin.PUT("/tenants/:id/client-key-source", MaxBodySize(8*1024), cp.operatorPutClientKeySource)
	admin.GET("/tenants/:id/client-key-source", cp.operatorGetClientKeySource)
	admin.DELETE("/tenants/:id/client-key-source", cp.operatorDeleteClientKeySource)
	admin.POST("/tenants/:id/client-key-source/sync", cp.operatorSyncClientKeySource)
}

// clientKeySourceOperatorTenant authorizes an operator route and returns the
// tenant and the actor recorded as updated_by.
func clientKeySourceOperatorTenant(c *gin.Context) (tenant, actor string, ok bool) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return "", "", false
	}
	tenant, ok = clientKeyTenant(c)
	return tenant, "operator:" + operator, ok
}

func (cp *ControlPlane) putClientKeySource(c *gin.Context) {
	if tenant, actor, ok := cp.clientKeyOwner(c); ok {
		cp.writeSource(c, tenant, actor)
	}
}

func (cp *ControlPlane) operatorPutClientKeySource(c *gin.Context) {
	if tenant, actor, ok := clientKeySourceOperatorTenant(c); ok {
		cp.writeSource(c, tenant, actor)
	}
}

func (cp *ControlPlane) writeSource(c *gin.Context, tenant, actor string) {
	var request struct {
		JWKSURI       string   `json:"jwks_uri"`
		ClientID      string   `json:"client_id"`
		Scopes        []string `json:"scopes"`
		RevokeMissing *bool    `json:"revoke_missing"`
	}
	decoder := json.NewDecoder(c.Request.Body)
	decoder.DisallowUnknownFields()
	if decoder.Decode(&request) != nil || decoder.Decode(new(any)) != io.EOF || request.RevokeMissing == nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "body must be {jwks_uri, client_id, scopes, revoke_missing}"})
		return
	}
	if err := validJWKSURI(request.JWKSURI); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_source", "message": err.Error()})
		return
	}
	if refusal := validClientKeyFields(request.ClientID, request.Scopes); refusal != nil {
		clientKeyWriteFailure(c, refusal)
		return
	}
	ctx := c.Request.Context()
	if err := cp.indexSource(ctx, tenant, actor, true); err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	source := clientKeySource{Version: 1, JWKSURI: request.JWKSURI, ClientID: request.ClientID, Scopes: request.Scopes,
		RevokeMissing: *request.RevokeMissing, UpdatedBy: actor, UpdatedAt: time.Now().UTC().Format(time.RFC3339Nano)}
	if err := editConfig(ctx, cp, clientKeySourceConfigKey(tenant), actor, func(value *clientKeySource, _ bool) (bool, error) {
		*value = source
		return true, nil
	}); err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	// A changed source must sync whole: clear the last result and make it due.
	if err := editConfig(ctx, cp, clientKeyStatusConfigKey(tenant), actor, func(status *jwksSyncStatus, _ bool) (bool, error) {
		status.Version, status.Last, status.NextDueAt = 1, nil, source.UpdatedAt
		return true, nil
	}); err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "source": source})
}

func (cp *ControlPlane) sourceAndStatus(c *gin.Context, tenant string) {
	ctx := c.Request.Context()
	raw, _, found, err := cp.configRead(ctx, clientKeySourceConfigKey(tenant))
	if err != nil {
		clientKeyAuthorityFailure(c, err)
		return
	}
	if !found {
		c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "source": nil, "status": nil})
		return
	}
	statusRaw, _, _, err := cp.configRead(ctx, clientKeyStatusConfigKey(tenant))
	if err != nil {
		clientKeyAuthorityFailure(c, err)
		return
	}
	var source clientKeySource
	var status *jwksSyncStatus
	if json.Unmarshal(raw, &source) != nil || (statusRaw != nil && json.Unmarshal(statusRaw, &status) != nil) {
		clientKeyAuthorityFailure(c, errKeyAuthorityUnavailable)
		return
	}
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "source": source, "status": status})
}

func (cp *ControlPlane) removeSource(c *gin.Context, tenant, actor string) {
	ctx := c.Request.Context()
	for _, key := range []string{clientKeySourceConfigKey(tenant), clientKeyStatusConfigKey(tenant)} {
		if err := cp.configDelete(ctx, key); err != nil {
			clientKeyAuthorityFailure(c, err)
			return
		}
	}
	if err := cp.indexSource(ctx, tenant, actor, false); err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "deleted": true})
}

func (cp *ControlPlane) getClientKeySource(c *gin.Context) {
	if tenant, _, ok := cp.clientKeyOwner(c); ok {
		cp.sourceAndStatus(c, tenant)
	}
}

func (cp *ControlPlane) deleteClientKeySource(c *gin.Context) {
	if tenant, actor, ok := cp.clientKeyOwner(c); ok {
		cp.removeSource(c, tenant, actor)
	}
}

func (cp *ControlPlane) operatorGetClientKeySource(c *gin.Context) {
	if tenant, _, ok := clientKeySourceOperatorTenant(c); ok {
		cp.sourceAndStatus(c, tenant)
	}
}

func (cp *ControlPlane) operatorDeleteClientKeySource(c *gin.Context) {
	if tenant, actor, ok := clientKeySourceOperatorTenant(c); ok {
		cp.removeSource(c, tenant, actor)
	}
}

func (cp *ControlPlane) syncClientKeySource(c *gin.Context) {
	if tenant, _, ok := cp.clientKeyOwner(c); ok {
		cp.syncSourceNow(c, tenant)
	}
}

func (cp *ControlPlane) operatorSyncClientKeySource(c *gin.Context) {
	if tenant, _, ok := clientKeySourceOperatorTenant(c); ok {
		cp.syncSourceNow(c, tenant)
	}
}

// syncSourceNow is the on-demand sync; owner and operator share one spacing
// per tenant.
func (cp *ControlPlane) syncSourceNow(c *gin.Context, tenant string) {
	if !cp.jwksManual.allow(tenant, time.Now()) {
		c.JSON(http.StatusTooManyRequests, gin.H{"error": "sync_too_soon", "message": "sync at most once a minute"})
		return
	}
	result, err := cp.runSourceSync(c.Request.Context(), tenant, false)
	if err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	// The answer has the shape of GET's status, with last = this sync.
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "status": jwksSyncStatus{Version: 1,
		NextDueAt: time.Now().UTC().Add(jwksSyncInterval).Format(time.RFC3339Nano), Last: result}})
}

// manualSyncLimiter spaces on-demand syncs per tenant on this machine.
type manualSyncLimiter struct {
	mu   sync.Mutex
	last map[string]time.Time
}

func (l *manualSyncLimiter) allow(tenant string, now time.Time) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.last == nil {
		l.last = map[string]time.Time{}
	}
	if previous, ok := l.last[tenant]; ok && now.Sub(previous) < jwksManualSyncSpacing {
		return false
	}
	for key, at := range l.last {
		if now.Sub(at) >= jwksManualSyncSpacing {
			delete(l.last, key)
		}
	}
	l.last[tenant] = now
	return true
}

// --- schedule ------------------------------------------------------------------

// jwksSync walks the source index on every control-plane machine; the status
// record's claim lets one machine sync a tenant at a time.
type jwksSync struct {
	cp      *ControlPlane
	cancel  context.CancelFunc
	wg      sync.WaitGroup
	running sync.Mutex
}

func (cp *ControlPlane) startJWKSSync(parent context.Context) *jwksSync {
	ctx, cancel := context.WithCancel(parent)
	s := &jwksSync{cp: cp, cancel: cancel}
	s.wg.Add(1)
	go func() {
		defer s.wg.Done()
		for {
			wait := jwksSweepInterval + time.Duration(rand.Int64N(int64(jwksSweepJitter))) //nolint:gosec // jitter, not a secret
			select {
			case <-ctx.Done():
				return
			case <-time.After(wait):
			}
			s.sweep(ctx)
		}
	}()
	return s
}

func (s *jwksSync) stop() {
	s.cancel()
	s.wg.Wait()
}

func (s *jwksSync) sweep(parent context.Context) {
	if !s.running.TryLock() {
		return
	}
	defer s.running.Unlock()
	ctx, cancel := context.WithTimeout(parent, jwksSweepDeadline)
	defer cancel()
	raw, _, found, err := s.cp.configRead(ctx, clientKeySourcesIndexKey)
	if err != nil || !found {
		return
	}
	var index clientKeySourcesIndex
	if json.Unmarshal(raw, &index) != nil {
		return
	}
	order := slices.Clone(index.Tenants)
	rand.Shuffle(len(order), func(i, j int) { order[i], order[j] = order[j], order[i] }) //nolint:gosec // math/rand only orders the sweep; nothing depends on it being unpredictable
	for _, tenant := range order {
		if ctx.Err() != nil {
			return
		}
		if _, err := s.cp.runSourceSync(ctx, tenant, true); err != nil && !errors.Is(err, errSyncClaimed) {
			log.Printf("jwks sync: tenant=%s error=%v", tenant, err) //nolint:gosec // G706: tenant comes from the operator-written index
		}
	}
}
