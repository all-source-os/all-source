package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"sync"
	"sync/atomic"
	"time"
)

// Read-model commit caps the worker's state flush splits on.
const (
	commitMaxChanges = 500
	commitMaxBytes   = 192 * 1024
)

// StateEntry is one row a projection worker flushes to its read model.
type StateEntry struct {
	EntityID string
	State    any
}

// ProjectionWorkerConfig configures NewProjectionWorker.
type ProjectionWorkerConfig[S any] struct {
	// Name is the durable consumer id, and the read model's name when
	// StateFlush is set (then 1..64 of [A-Za-z0-9_-], not starting with
	// view_). Required.
	Name string
	// EventTypes are prefix filters such as "asset.", applied by Core during
	// replay and live delivery.
	EventTypes []string
	// Reducer runs once per event in WAL order. An error stops the worker.
	// Required.
	Reducer func(state *S, event *Event) error
	// CheckpointInterval saves a checkpoint after this many replay events.
	// Default 100.
	CheckpointInterval int
	// StateFlush maps state to the rows upserted into the read model named
	// Name, so other processes can read projected state without running the
	// reducer. It runs under the state's read lock; keep it cheap. Rows it
	// stops returning are not deleted. Off when nil.
	StateFlush func(state *S) []StateEntry
	// StateFlushEvery also flushes after this many replay events. Zero: time
	// only.
	StateFlushEvery int
	// StateFlushInterval flushes at most this often. Default 5s.
	StateFlushInterval time.Duration
	// Logger receives the worker's reconnect and flush messages. Default
	// slog.Default().
	Logger *slog.Logger
}

// ProjectionWorker subscribes to Core's event stream, runs a reducer on each
// event and keeps a server-tracked cursor, so a restart replays only the
// events since the last checkpoint.
type ProjectionWorker[S any] struct {
	client *Client
	cfg    ProjectionWorkerConfig[S]
	log    *slog.Logger

	mu          sync.RWMutex
	state       S
	lastVersion map[string]int

	position atomic.Int64
	caughtUp atomic.Bool
}

// NewProjectionWorker validates cfg and returns a worker bound to c.
func NewProjectionWorker[S any](c *Client, cfg ProjectionWorkerConfig[S]) (*ProjectionWorker[S], error) {
	if cfg.Name == "" {
		return nil, errors.New("allsource: ProjectionWorker requires a name")
	}
	if cfg.Reducer == nil {
		return nil, errors.New("allsource: ProjectionWorker requires a reducer")
	}
	if cfg.CheckpointInterval <= 0 {
		cfg.CheckpointInterval = 100
	}
	if cfg.StateFlushInterval <= 0 {
		cfg.StateFlushInterval = 5 * time.Second
	}
	log := cfg.Logger
	if log == nil {
		log = slog.Default()
	}
	return &ProjectionWorker[S]{
		client:      c,
		cfg:         cfg,
		log:         log.With("worker", cfg.Name),
		lastVersion: map[string]int{},
	}, nil
}

// Name is the worker's consumer id.
func (w *ProjectionWorker[S]) Name() string { return w.cfg.Name }

// ReadState calls fn with the in-memory state under a read lock.
func (w *ProjectionWorker[S]) ReadState(fn func(state *S)) {
	w.mu.RLock()
	defer w.mu.RUnlock()
	fn(&w.state)
}

// ItemSource yields stream items; io.EOF ends it. *EventStream is one.
type ItemSource interface {
	Next() (StreamItem, error)
}

// progress counts what one connection has applied since its last
// checkpoint and flush.
type progress struct {
	sinceCheckpoint int
	sinceFlush      int
	lastReplay      *int64
}

// apply reduces one event with per-entity version dedup. It reports false
// for an event at or below the entity's last applied version.
func (w *ProjectionWorker[S]) apply(ev *Event) (bool, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if last, ok := w.lastVersion[ev.EntityID]; ok && ev.Version > 0 && ev.Version <= last {
		return false, nil
	}
	if err := w.cfg.Reducer(&w.state, ev); err != nil {
		return false, err
	}
	if ev.Version > 0 {
		w.lastVersion[ev.EntityID] = ev.Version
	}
	return true, nil
}

// reducerError marks an error the reducer returned, which stops the worker
// instead of reconnecting.
type reducerError struct{ err error }

func (e *reducerError) Error() string { return e.err.Error() }
func (e *reducerError) Unwrap() error { return e.err }

// handle applies one item: replay events advance the checkpoint and flush
// counters; replay_complete flushes and checkpoints.
func (w *ProjectionWorker[S]) handle(ctx context.Context, item StreamItem, p *progress) error {
	switch item.Kind {
	case StreamItemEvent:
		applied, err := w.apply(&item.Event.Event)
		if err != nil {
			return &reducerError{err: err}
		}
		if !applied || item.Event.Mode != StreamReplay {
			return nil
		}
		if item.Event.Position != nil {
			pos := *item.Event.Position
			p.lastReplay = &pos
			w.position.Store(pos)
		}
		p.sinceCheckpoint++
		p.sinceFlush++
		if w.cfg.StateFlushEvery > 0 && p.sinceFlush >= w.cfg.StateFlushEvery {
			w.flush(ctx)
			p.sinceFlush = 0
		}
		if p.sinceCheckpoint >= w.cfg.CheckpointInterval && p.lastReplay != nil {
			if err := w.client.SaveCheckpoint(ctx, w.cfg.Name, *p.lastReplay); err != nil {
				return err
			}
			p.sinceCheckpoint = 0
		}
	case StreamItemReplayComplete:
		w.flush(ctx)
		p.sinceFlush = 0
		if p.lastReplay != nil {
			if err := w.client.SaveCheckpoint(ctx, w.cfg.Name, *p.lastReplay); err != nil {
				return err
			}
			p.sinceCheckpoint = 0
		}
		w.log.Info("replay complete, entering live mode", "replayed", item.Replayed)
		w.caughtUp.Store(true)
	case StreamItemLagged:
		w.log.Warn("server broadcast lagged; events may have been dropped", "missed", item.Missed)
	}
	return nil
}

// RunWithStream applies every item of src until it ends, then flushes. It
// returns the reducer's error, a stream error, or a checkpoint failure. Start
// is the production entry point; this one drives the loop from any source.
func (w *ProjectionWorker[S]) RunWithStream(ctx context.Context, src ItemSource) error {
	var p progress
	for {
		item, err := src.Next()
		if errors.Is(err, io.EOF) {
			w.flush(ctx)
			return nil
		}
		if err != nil {
			return err
		}
		if err := w.handle(ctx, item, &p); err != nil {
			var re *reducerError
			if errors.As(err, &re) {
				return re.err
			}
			return err
		}
	}
}

// flush upserts StateFlush's rows into the read model. A failure is logged,
// not returned: the next flush retries.
func (w *ProjectionWorker[S]) flush(ctx context.Context) {
	if w.cfg.StateFlush == nil {
		return
	}
	w.mu.RLock()
	entries := w.cfg.StateFlush(&w.state)
	w.mu.RUnlock()
	if len(entries) == 0 {
		return
	}
	if err := upsertReadModelRows(ctx, w.client, w.cfg.Name, entries); err != nil {
		w.log.Error("state flush to Core failed; will retry next interval", "error", err, "entries", len(entries))
		return
	}
	w.log.Debug("state flushed to Core", "entries", len(entries))
}

// Start registers the durable consumer, then runs the worker on its own
// goroutine: it connects, applies events, and reconnects with exponential
// backoff (100ms doubling to 30s) after a stream failure. Call Stop on the
// returned handle.
func (w *ProjectionWorker[S]) Start(ctx context.Context) (*ProjectionHandle[S], error) {
	if _, err := w.client.RegisterConsumer(ctx, w.cfg.Name, w.cfg.EventTypes); err != nil {
		return nil, err
	}
	runCtx, cancel := context.WithCancel(context.WithoutCancel(ctx))
	h := &ProjectionHandle[S]{worker: w, cancel: cancel, done: make(chan struct{})}
	go func() {
		defer close(h.done)
		h.err = w.runForever(runCtx)
	}()
	return h, nil
}

func (w *ProjectionWorker[S]) runForever(ctx context.Context) error {
	backoff := 0
	for ctx.Err() == nil {
		w.caughtUp.Store(false)
		stream, err := w.client.EventStreamClient().Connect(ctx, w.cfg.Name, w.cfg.EventTypes)
		if err == nil {
			backoff = 0
			err = w.runConnection(ctx, stream)
			stream.Close()
			var re *reducerError
			switch {
			case ctx.Err() != nil:
				return nil
			case errors.As(err, &re):
				w.log.Error("reducer error; worker stopping", "error", re.err)
				return re.err
			case err == nil:
				w.log.Warn("event stream closed by server; reconnecting")
			default:
				w.log.Warn("stream error; reconnecting", "error", err)
			}
		} else if ctx.Err() == nil {
			w.log.Warn("event stream connect failed; backing off", "error", err)
		}
		backoff++
		delay := min(100*time.Millisecond<<min(backoff-1, 20), 30*time.Second)
		select {
		case <-ctx.Done():
		case <-time.After(delay):
		}
	}
	return nil
}

type itemResult struct {
	item StreamItem
	err  error
}

// runConnection applies one connection's items until it ends (nil), fails,
// or ctx is cancelled, in which case it flushes and checkpoints first.
func (w *ProjectionWorker[S]) runConnection(ctx context.Context, stream *EventStream) error {
	items := make(chan itemResult)
	readerDone := make(chan struct{})
	defer close(readerDone)
	go func() {
		for {
			item, err := stream.Next()
			select {
			case items <- itemResult{item, err}:
			case <-readerDone:
				return
			}
			if err != nil {
				return
			}
		}
	}()

	var tick <-chan time.Time
	if w.cfg.StateFlush != nil {
		ticker := time.NewTicker(w.cfg.StateFlushInterval)
		defer ticker.Stop()
		tick = ticker.C
	}
	var p progress
	for {
		select {
		case <-ctx.Done():
			final, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
			defer cancel()
			w.flush(final)
			if p.lastReplay != nil {
				if err := w.client.SaveCheckpoint(final, w.cfg.Name, *p.lastReplay); err != nil {
					w.log.Warn("final checkpoint failed", "error", err)
				}
			}
			return nil
		case <-tick:
			w.flush(ctx)
			p.sinceFlush = 0
		case r := <-items:
			if errors.Is(r.err, io.EOF) {
				w.flush(ctx)
				return nil
			}
			if r.err != nil {
				return r.err
			}
			if err := w.handle(ctx, r.item, &p); err != nil {
				return err
			}
		}
	}
}

// ProjectionHandle controls a started worker.
type ProjectionHandle[S any] struct {
	worker *ProjectionWorker[S]
	cancel context.CancelFunc
	done   chan struct{}
	err    error
}

// ReadState calls fn with the in-memory reduced state under a read lock.
func (h *ProjectionHandle[S]) ReadState(fn func(state *S)) { h.worker.ReadState(fn) }

// CurrentPosition is the last WAL position applied during replay. Live
// events carry none, so it stays at the replay end once live.
func (h *ProjectionHandle[S]) CurrentPosition() int64 { return h.worker.position.Load() }

// IsCaughtUp is true once Core sent replay_complete, and false again while
// reconnecting.
func (h *ProjectionHandle[S]) IsCaughtUp() bool { return h.worker.caughtUp.Load() }

// GetState decodes one entity's flushed row from the read model named after
// the worker into out. It reports false until a flush has written the row.
// ReadState is the cheaper in-process read.
func (h *ProjectionHandle[S]) GetState(ctx context.Context, entityID string, out any) (bool, error) {
	row, ok, err := readModelRow(ctx, h.worker.client, h.worker.cfg.Name, entityID)
	if err != nil || !ok {
		return false, err
	}
	b, err := json.Marshal(row)
	if err != nil {
		return false, err
	}
	if err := json.Unmarshal(b, out); err != nil {
		return false, fmt.Errorf("decode read model row: %w", err)
	}
	return true, nil
}

// Done is closed when the worker goroutine has exited.
func (h *ProjectionHandle[S]) Done() <-chan struct{} { return h.done }

// Err is the reducer error that stopped the worker, nil otherwise. Read it
// after Done is closed.
func (h *ProjectionHandle[S]) Err() error {
	select {
	case <-h.done:
		return h.err
	default:
		return nil
	}
}

// Stop signals shutdown and waits for the worker to flush state and save a
// final checkpoint, or for ctx to end.
func (h *ProjectionHandle[S]) Stop(ctx context.Context) error {
	h.cancel()
	select {
	case <-h.done:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// commitChunks splits entries so each slice fits one read-model commit.
func commitChunks(entries []StateEntry) [][]StateEntry {
	var chunks [][]StateEntry
	start, bytes := 0, 0
	for i, e := range entries {
		encoded, _ := json.Marshal(e.State)
		size := len(e.EntityID) + len(encoded) + 8
		if i > start && (i-start >= commitMaxChanges || bytes+size > commitMaxBytes) {
			chunks = append(chunks, entries[start:i])
			start, bytes = i, 0
		}
		bytes += size
	}
	if start < len(entries) {
		chunks = append(chunks, entries[start:])
	}
	return chunks
}

// upsertReadModelRows writes entries into the read model name. The
// checkpoint is the feed head read before the first commit: the worker
// tracks its position through its consumer, so the checkpoint only has to
// stay inside the current feed generation. A model last committed in an
// older epoch is reset first, and a stale revision is re-read and the commit
// retried once.
func upsertReadModelRows(ctx context.Context, c *Client, name string, entries []StateEntry) error {
	model := c.ReadModel(name)
	feed, err := c.Feed(ctx, FeedOptions{Limit: 1})
	if err != nil {
		return err
	}
	head := feed.Head
	for _, chunk := range commitChunks(entries) {
		for retried := false; ; retried = true {
			current, err := model.Page(ctx, ReadModelPageOptions{Limit: 1})
			if err != nil {
				return err
			}
			changes := make(map[string]any, len(chunk))
			for _, e := range chunk {
				changes[e.EntityID] = e.State
			}
			_, err = model.Commit(ctx, ReadModelCommit{
				ExpectedRevision: current.Revision,
				Checkpoint:       head,
				Ready:            true,
				Reset:            current.Checkpoint != nil && current.Checkpoint.Epoch != head.Epoch,
				Changes:          changes,
			})
			var conflict *VersionConflictError
			if err == nil {
				break
			}
			if !errors.As(err, &conflict) || retried {
				return err
			}
		}
	}
	return nil
}

// readModelRow reads one row of the read model name. The exact key sorts
// first among the keys it prefixes.
func readModelRow(ctx context.Context, c *Client, name, key string) (any, bool, error) {
	page, err := c.ReadModel(name).Page(ctx, ReadModelPageOptions{Prefix: key, Limit: 1})
	if err != nil {
		return nil, false, err
	}
	row, ok := page.Rows[key]
	return row, ok, nil
}
