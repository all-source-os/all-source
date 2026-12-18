package clients

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"
)

// Core's tenant event feed and read models (docs/contracts/latest-state
// §3). The service principal (admin of tenant "system") may name any tenant.

// ErrFeedEpochChanged is a 409 version_conflict from the feed: Core minted a
// new feed generation and the caller must restart from position 0.
var ErrFeedEpochChanged = errors.New("core: feed epoch changed")

// ErrReadModelConflict is a 409 on a read-model commit: the revision moved.
var ErrReadModelConflict = errors.New("core: read model revision conflict")

// ErrReadModelRejected is a 400 on a read-model commit, e.g. a regressing
// checkpoint sent without reset.
var ErrReadModelRejected = errors.New("core: read model commit rejected")

// FeedCursor is a feed position within one epoch.
type FeedCursor struct {
	Epoch    uint64 `json:"epoch"`
	Position uint64 `json:"position"`
}

// FeedEvent is one event on the feed.
type FeedEvent struct {
	ID        string         `json:"id"`
	EventType string         `json:"event_type"`
	EntityID  string         `json:"entity_id"`
	Payload   map[string]any `json:"payload"`
	Timestamp time.Time      `json:"timestamp"`
}

// FeedPage is one feed response. Cursor is where the next read starts, also
// when every scanned event was filtered out.
type FeedPage struct {
	Cursor    FeedCursor  `json:"cursor"`
	Head      FeedCursor  `json:"head"`
	Events    []FeedEvent `json:"events"`
	Positions []uint64    `json:"positions"`
	CaughtUp  bool        `json:"caught_up"`
}

// FeedRequest reads a tenant's feed from From, or from the start of the
// current epoch when From is nil.
type FeedRequest struct {
	TenantID string
	Prefixes []string
	From     *FeedCursor
	Limit    int
}

// ReadModelPage is the first page of a read model. A model that does not
// exist yet reads as revision 0 with no checkpoint.
type ReadModelPage struct {
	Revision   uint64                     `json:"revision"`
	Checkpoint *FeedCursor                `json:"checkpoint"`
	Rows       map[string]json.RawMessage `json:"rows"`
}

// ReadModelCommit is a revision-CAS write to a read model.
type ReadModelCommit struct {
	ExpectedRevision uint64         `json:"expected_revision"`
	Checkpoint       FeedCursor     `json:"checkpoint"`
	Ready            bool           `json:"ready"`
	Reset            bool           `json:"reset,omitempty"`
	Changes          map[string]any `json:"changes"`
}

// CoreFeed reads the event feed and reads and commits read models.
type CoreFeed interface {
	EventFeed(ctx context.Context, req FeedRequest) (*FeedPage, error)
	ReadModel(ctx context.Context, tenantID, name string) (*ReadModelPage, error)
	CommitReadModel(ctx context.Context, tenantID, name string, commit ReadModelCommit) (uint64, error)
}

// AsCoreFeed returns the feed side of a Core client built by this package.
func AsCoreFeed(c CoreClient) (CoreFeed, bool) {
	feed, ok := c.(CoreFeed)
	return feed, ok
}

func (c *coreClient) EventFeed(ctx context.Context, req FeedRequest) (*FeedPage, error) {
	var page FeedPage
	r := c.request(ctx).
		SetQueryParam("tenant_id", req.TenantID).
		SetQueryParam("limit", strconv.Itoa(req.Limit))
	if len(req.Prefixes) > 0 {
		r.SetQueryParam("prefixes", strings.Join(req.Prefixes, ","))
	}
	if req.From != nil {
		r.SetQueryParam("epoch", strconv.FormatUint(req.From.Epoch, 10))
		r.SetQueryParam("position", strconv.FormatUint(req.From.Position, 10))
	}
	resp, err := r.Get("/api/v1/event-feed")
	if err != nil {
		return nil, fmt.Errorf("core event feed: %w", err)
	}
	switch resp.StatusCode() {
	case http.StatusOK:
		if err := json.Unmarshal(resp.Body(), &page); err != nil {
			return nil, fmt.Errorf("core event feed: %w", err)
		}
		return &page, nil
	case http.StatusConflict:
		return nil, ErrFeedEpochChanged
	default:
		return nil, fmt.Errorf("core event feed: status %d", resp.StatusCode())
	}
}

func (c *coreClient) ReadModel(ctx context.Context, tenantID, name string) (*ReadModelPage, error) {
	var page ReadModelPage
	resp, err := c.request(ctx).
		SetQueryParam("tenant_id", tenantID).
		Get("/api/v1/read-models/" + name)
	if err != nil {
		return nil, fmt.Errorf("core read model: %w", err)
	}
	switch resp.StatusCode() {
	case http.StatusOK:
		if err := json.Unmarshal(resp.Body(), &page); err != nil {
			return nil, fmt.Errorf("core read model: %w", err)
		}
		return &page, nil
	case http.StatusNotFound:
		return &ReadModelPage{}, nil
	default:
		return nil, fmt.Errorf("core read model: status %d", resp.StatusCode())
	}
}

func (c *coreClient) CommitReadModel(ctx context.Context, tenantID, name string, commit ReadModelCommit) (uint64, error) {
	var ack struct {
		Revision uint64 `json:"revision"`
	}
	resp, err := c.request(ctx).SetBody(commit).
		SetQueryParam("tenant_id", tenantID).
		Put("/api/v1/read-models/" + name)
	if err != nil {
		return 0, fmt.Errorf("core read model commit: %w", err)
	}
	switch resp.StatusCode() {
	case http.StatusOK:
		if err := json.Unmarshal(resp.Body(), &ack); err != nil {
			return 0, fmt.Errorf("core read model commit: %w", err)
		}
		return ack.Revision, nil
	case http.StatusConflict:
		return 0, ErrReadModelConflict
	case http.StatusBadRequest:
		return 0, ErrReadModelRejected
	default:
		return 0, fmt.Errorf("core read model commit: status %d", resp.StatusCode())
	}
}
