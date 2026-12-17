package allsource

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
	"time"
)

// Approval-gated signing (ADR-026): a request key files a signature request
// over a payload's digest; an approve key, used only from a human session,
// resends the exact payload and receives the signature. Keys and grants are
// changed only by tooling/signing-admin.

// SigningPrincipal is a registered client key as Core sees it.
type SigningPrincipal struct {
	ClientID   string `json:"client_id"`
	Thumbprint string `json:"thumbprint"`
}

// SigningApprover is the approve key and the human the consumer asserted.
type SigningApprover struct {
	ClientID    string `json:"client_id"`
	Thumbprint  string `json:"thumbprint"`
	Subject     string `json:"subject"`
	Display     string `json:"display"`
	SessionKind string `json:"session_kind"`
}

// OnBehalfOf names who a request was filed for; Kind is "agent" or "human".
type OnBehalfOf struct {
	Subject string `json:"subject"`
	Kind    string `json:"kind"`
}

// SignatureRequestEvent is one entry of a request's history, oldest first.
type SignatureRequestEvent struct {
	Type string          `json:"type"`
	At   string          `json:"at"`
	By   json.RawMessage `json:"by"`
}

// SignatureRequest is a request as every signing route returns it. State is
// pending, issued, rejected, cancelled or expired.
type SignatureRequest struct {
	RequestID       string                  `json:"request_id"`
	State           string                  `json:"state"`
	KeyAlias        string                  `json:"key_alias"`
	KeyID           string                  `json:"key_id"`
	Purpose         string                  `json:"purpose"`
	Subject         string                  `json:"subject"`
	PayloadDigest   string                  `json:"payload_digest"`
	PayloadSize     int64                   `json:"payload_size"`
	ClientRequestID *string                 `json:"client_request_id"`
	Requester       SigningPrincipal        `json:"requester"`
	OnBehalfOf      OnBehalfOf              `json:"on_behalf_of"`
	ExpiresAt       string                  `json:"expires_at"`
	RequestedAt     string                  `json:"requested_at"`
	DecidedAt       string                  `json:"decided_at,omitempty"`
	Approver        *SigningApprover        `json:"approver,omitempty"`
	Reason          string                  `json:"reason,omitempty"`
	Signature       string                  `json:"signature,omitempty"`
	PublicKey       string                  `json:"public_key,omitempty"`
	History         []SignatureRequestEvent `json:"history"`
}

// SigningKey is a signing key's public record.
type SigningKey struct {
	KeyID     string `json:"key_id"`
	Alias     string `json:"alias"`
	Algorithm string `json:"algorithm"`
	Status    string `json:"status"`
	Origin    string `json:"origin"`
	PublicKey string `json:"public_key"`
	CreatedBy string `json:"created_by"`
	CreatedAt string `json:"created_at"`
}

// FileSignatureRequestParams are the fields of a filing. PayloadDigest is
// lowercase hex SHA-256 of the payload bytes.
type FileSignatureRequestParams struct {
	KeyAlias         string
	PayloadDigest    string
	PayloadSize      int64
	Purpose          string
	Subject          string
	OnBehalfOf       OnBehalfOf
	ExpiresInSeconds int64
	ClientRequestID  string
}

// FiledSignatureRequest is a filing's answer. Created is false for an
// idempotent hit on a pending request with the same ClientRequestID.
type FiledSignatureRequest struct {
	Request SignatureRequest
	Created bool
}

// ListSignatureRequestsParams filter and page a list; After is a Next value.
type ListSignatureRequestsParams struct {
	State   string
	Purpose string
	Limit   int
	After   string
}

// SignatureRequestPage is one page, oldest requested_at first.
type SignatureRequestPage struct {
	Requests []SignatureRequest `json:"requests"`
	Next     *string            `json:"next"`
}

// Approver is the human the consumer asserts made a decision. SessionKind
// must be "human".
type Approver struct {
	Subject     string `json:"subject"`
	Display     string `json:"display"`
	SessionKind string `json:"session_kind"`
}

// SigningError is a refusal of a signing call. Code is the error code, such
// as digest_mismatch or signing_rate_limited; RetryAfter is the wait the
// answer asked for, if any.
type SigningError struct {
	Code       string
	Message    string
	RetryAfter time.Duration
	API        *APIError
}

func (e *SigningError) Error() string {
	return fmt.Sprintf("allsource: signing refused: %s: %s", e.Code, e.Message)
}

func (e *SigningError) Unwrap() error { return e.API }

// FileSignatureRequest files a request with a request key. It honours
// Retry-After once on signing_rate_limited.
func (c *Client) FileSignatureRequest(ctx context.Context, p FileSignatureRequestParams) (*FiledSignatureRequest, error) {
	body := map[string]any{
		"key_alias":      p.KeyAlias,
		"payload_digest": p.PayloadDigest,
		"payload_size":   p.PayloadSize,
		"purpose":        p.Purpose,
		"subject":        p.Subject,
		"on_behalf_of":   p.OnBehalfOf,
	}
	if p.ExpiresInSeconds > 0 {
		body["expires_in_seconds"] = p.ExpiresInSeconds
	}
	if p.ClientRequestID != "" {
		body["client_request_id"] = p.ClientRequestID
	}
	resp, err := c.signingSend(ctx, http.MethodPost, "/api/v1/signing/requests", body, true)
	if err != nil {
		return nil, err
	}
	var request SignatureRequest
	if err := json.Unmarshal(resp.body, &request); err != nil {
		return nil, fmt.Errorf("decode signature request: %w", err)
	}
	return &FiledSignatureRequest{Request: request, Created: resp.status == http.StatusCreated}, nil
}

// GetSignatureRequest reads one request of the caller's tenant.
func (c *Client) GetSignatureRequest(ctx context.Context, id string) (*SignatureRequest, error) {
	return c.signingRequest(ctx, http.MethodGet, requestPath(id, ""), nil)
}

// ListSignatureRequests pages through the tenant's requests.
func (c *Client) ListSignatureRequests(ctx context.Context, p ListSignatureRequestsParams) (*SignatureRequestPage, error) {
	q := url.Values{}
	if p.State != "" {
		q.Set("state", p.State)
	}
	if p.Purpose != "" {
		q.Set("purpose", p.Purpose)
	}
	if p.Limit > 0 {
		q.Set("limit", strconv.Itoa(p.Limit))
	}
	if p.After != "" {
		q.Set("after", p.After)
	}
	path := "/api/v1/signing/requests"
	if len(q) > 0 {
		path += "?" + q.Encode()
	}
	resp, err := c.signingSend(ctx, http.MethodGet, path, nil, false)
	if err != nil {
		return nil, err
	}
	var page SignatureRequestPage
	if err := json.Unmarshal(resp.body, &page); err != nil {
		return nil, fmt.Errorf("decode signature request page: %w", err)
	}
	if page.Requests == nil {
		page.Requests = []SignatureRequest{}
	}
	return &page, nil
}

// ApproveSignatureRequest approves with an approve key, from a human
// session only, resending the exact payload. Never retried.
func (c *Client) ApproveSignatureRequest(ctx context.Context, id, payloadDigest string, payload []byte, approver Approver) (*SignatureRequest, error) {
	return c.signingRequest(ctx, http.MethodPost, requestPath(id, "approve"), map[string]any{
		"payload_digest": payloadDigest,
		"payload":        base64.StdEncoding.EncodeToString(payload),
		"approver":       approver,
	})
}

// RejectSignatureRequest rejects with an approve key. Never retried.
func (c *Client) RejectSignatureRequest(ctx context.Context, id, payloadDigest, reason string, approver Approver) (*SignatureRequest, error) {
	return c.signingRequest(ctx, http.MethodPost, requestPath(id, "reject"), map[string]any{
		"payload_digest": payloadDigest,
		"reason":         reason,
		"approver":       approver,
	})
}

// CancelSignatureRequest cancels a pending request this client filed. Never
// retried.
func (c *Client) CancelSignatureRequest(ctx context.Context, id string) (*SignatureRequest, error) {
	return c.signingRequest(ctx, http.MethodPost, requestPath(id, "cancel"), nil)
}

// GetSigningKey reads one key by alias.
func (c *Client) GetSigningKey(ctx context.Context, alias string) (*SigningKey, error) {
	resp, err := c.signingSend(ctx, http.MethodGet, "/api/v1/signing/keys/"+url.PathEscape(alias), nil, false)
	if err != nil {
		return nil, err
	}
	var key SigningKey
	if err := json.Unmarshal(resp.body, &key); err != nil {
		return nil, fmt.Errorf("decode signing key: %w", err)
	}
	return &key, nil
}

// ListSigningKeys lists the tenant's signing keys.
func (c *Client) ListSigningKeys(ctx context.Context) ([]SigningKey, error) {
	resp, err := c.signingSend(ctx, http.MethodGet, "/api/v1/signing/keys", nil, false)
	if err != nil {
		return nil, err
	}
	var out struct {
		Keys []SigningKey `json:"keys"`
	}
	if err := json.Unmarshal(resp.body, &out); err != nil {
		return nil, fmt.Errorf("decode signing keys: %w", err)
	}
	if out.Keys == nil {
		out.Keys = []SigningKey{}
	}
	return out.Keys, nil
}

func requestPath(id, action string) string {
	path := "/api/v1/signing/requests/" + url.PathEscape(id)
	if action != "" {
		path += "/" + action
	}
	return path
}

func (c *Client) signingRequest(ctx context.Context, method, path string, body any) (*SignatureRequest, error) {
	resp, err := c.signingSend(ctx, method, path, body, false)
	if err != nil {
		return nil, err
	}
	var request SignatureRequest
	if err := json.Unmarshal(resp.body, &request); err != nil {
		return nil, fmt.Errorf("decode signature request: %w", err)
	}
	return &request, nil
}

// signingSend sends without retries and without the circuit breaker. Only a
// filing (retryRateLimitOnce) is resent, once, after Retry-After on
// signing_rate_limited; approve, reject and cancel must never repeat. Every
// write carries a fresh assertion: Core spends one per signing write and
// refuses a reused jti with assertion_replayed.
func (c *Client) signingSend(ctx context.Context, method, path string, body any, retryRateLimitOnce bool) (*response, error) {
	opts := sendOptions{}
	if single, ok := c.cred.(SingleUseCredentialProvider); ok && method != http.MethodGet {
		opts.mint = func(ctx context.Context) (mintedAttempt, error) {
			bearer, err := single.SingleUseBearer(ctx)
			if err == nil && bearer == "" {
				err = ErrNoCredential
			}
			return mintedAttempt{bearer: bearer, body: body}, err
		}
	}
	retried := false
	for {
		resp, err := c.attempt(ctx, method, path, body, nil, opts)
		if err == nil {
			return resp, nil
		}
		var apiErr *APIError
		if !errors.As(err, &apiErr) {
			return resp, err
		}
		serr := &SigningError{Code: apiErr.Code, Message: apiErr.Message, RetryAfter: apiErr.RetryAfter, API: apiErr}
		if retryRateLimitOnce && !retried && apiErr.StatusCode == http.StatusTooManyRequests && apiErr.Code == "signing_rate_limited" {
			retried = true
			delay := apiErr.RetryAfter
			if delay <= 0 {
				delay = time.Second
			}
			if err := c.searchPause(ctx, delay); err != nil {
				return &response{}, err
			}
			continue
		}
		return resp, serr
	}
}
