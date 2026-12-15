package allsource

import (
	"context"
	"net/http"
	"net/url"
	"strconv"
)

// ConsumerState is a durable consumer as Core reports it. CursorPosition is
// the WAL offset acked so far; nil for a fresh consumer, which replays from
// the beginning on its next connection.
type ConsumerState struct {
	ConsumerID       string   `json:"consumer_id"`
	EventTypeFilters []string `json:"event_type_filters"`
	CursorPosition   *int64   `json:"cursor_position"`
}

// ConsumerEvent is a polled event and the WAL offset to ack it at. Core sends
// the event's fields flattened next to position.
type ConsumerEvent struct {
	Position int64 `json:"position"`
	Event
}

// RegisterConsumer registers a durable consumer. Reconnecting to the event
// stream with its id replays every event since the last ack before live
// delivery.
func (c *Client) RegisterConsumer(ctx context.Context, consumerID string, eventTypeFilters []string) (*ConsumerState, error) {
	if eventTypeFilters == nil {
		eventTypeFilters = []string{}
	}
	body := map[string]any{"consumer_id": consumerID, "event_type_filters": eventTypeFilters}
	var out ConsumerState
	if err := c.doDecoded(ctx, http.MethodPost, "/api/v1/consumers", body, "consumer", &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// GetConsumer reads a consumer's cursor position and filters.
func (c *Client) GetConsumer(ctx context.Context, consumerID string) (*ConsumerState, error) {
	var out ConsumerState
	if err := c.getDecoded(ctx, "/api/v1/consumers/"+pathSegment(consumerID), "consumer", &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// PollConsumerEvents returns events since the consumer's last ack, the pull
// alternative to the event stream. limit caps the batch; zero leaves Core's
// default of 100. The cursor moves only on AckConsumer, so an unacked poll
// returns the same events again.
func (c *Client) PollConsumerEvents(ctx context.Context, consumerID string, limit int) ([]ConsumerEvent, error) {
	params := url.Values{}
	if limit > 0 {
		params.Set("limit", strconv.Itoa(limit))
	}
	var out struct {
		Events []ConsumerEvent `json:"events"`
	}
	path := withQuery("/api/v1/consumers/"+pathSegment(consumerID)+"/events", params)
	if err := c.getDecoded(ctx, path, "consumer events", &out); err != nil {
		return nil, err
	}
	return out.Events, nil
}

// AckConsumer advances the consumer's cursor to position; a reconnect then
// replays from position+1.
func (c *Client) AckConsumer(ctx context.Context, consumerID string, position int64) error {
	_, _, err := c.do(ctx, http.MethodPost, "/api/v1/consumers/"+pathSegment(consumerID)+"/ack", map[string]any{"position": position})
	return err
}

// SaveCheckpoint stores a projection worker's checkpoint. It is AckConsumer:
// a checkpoint is the WAL offset the worker has committed to.
func (c *Client) SaveCheckpoint(ctx context.Context, workerName string, position int64) error {
	return c.AckConsumer(ctx, workerName, position)
}

// LoadCheckpoint returns a worker's last checkpoint, nil for a fresh worker.
func (c *Client) LoadCheckpoint(ctx context.Context, workerName string) (*int64, error) {
	state, err := c.GetConsumer(ctx, workerName)
	if err != nil {
		return nil, err
	}
	return state.CursorPosition, nil
}
