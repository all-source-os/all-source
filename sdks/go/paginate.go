package allsource

import (
	"context"
	"fmt"
)

// DefaultPageSize is the per-page count a paginator uses when the options
// set no Limit.
const DefaultPageSize = 100

// noProgress is the error for a page that starts with the previous page's
// first item: a Core older than the offset fix answers every request with
// page one and has_more true, and a paginator would loop forever.
func noProgress(what string, offset int, head string) error {
	return &ProtocolError{Message: fmt.Sprintf(
		"server ignored offset=%d: this page of %s starts at %q again, the same item the previous page started at. "+
			"Core applies offset on the list endpoints since the fix for issue #250; an older Core drops it and serves page one forever. "+
			"Upgrade Core, or narrow the query so one page covers it.", offset, what, head)}
}

// EventPaginator walks Query with limit/offset. Every page carries one
// ReadID. Paging is exact for an ascending scan; a descending scan of a
// stream still taking writes can shift.
type EventPaginator struct {
	client    *Client
	opts      QueryOptions
	pageSize  int
	offset    int
	exhausted bool
	lastHead  string
}

// QueryPaged returns a paginator over Query. opts.Limit (default
// DefaultPageSize) is the page size and opts.Offset the starting offset.
// opts.ReadID, or a new one, is sent on every page.
func (c *Client) QueryPaged(opts QueryOptions) *EventPaginator {
	size := opts.Limit
	if size <= 0 {
		size = DefaultPageSize
	}
	if opts.ReadID == "" {
		opts.ReadID = NewReadID()
	}
	return &EventPaginator{client: c, opts: opts, pageSize: size, offset: max(opts.Offset, 0)}
}

// PageSize is the limit sent on each request.
func (p *EventPaginator) PageSize() int { return p.pageSize }

// Offset is where the next page starts: the count consumed so far.
func (p *EventPaginator) Offset() int { return p.offset }

// Exhausted reports whether every page has been consumed.
func (p *EventPaginator) Exhausted() bool { return p.exhausted }

// ReadID is the id sent on every page of this walk.
func (p *EventPaginator) ReadID() ReadID { return p.opts.ReadID }

// NextPage fetches the next page; it returns nil, nil once the results are
// exhausted.
func (p *EventPaginator) NextPage(ctx context.Context) ([]Event, error) {
	if p.exhausted {
		return nil, nil
	}
	opts := p.opts
	opts.Limit = p.pageSize
	opts.Offset = p.offset
	el, hasMore, err := p.client.query(ctx, opts)
	if err != nil {
		return nil, err
	}
	if len(el.Events) > 0 {
		head := el.Events[0].ID
		if opts.Offset > 0 && head == p.lastHead {
			p.exhausted = true
			return nil, noProgress("events", opts.Offset, head)
		}
		p.lastHead = head
	}
	fetched := len(el.Events)
	p.offset += fetched
	// An older Core sends no has_more; a short page then ends the walk, at
	// the cost of one empty request on an exact boundary.
	if (hasMore != nil && !*hasMore) || fetched < p.pageSize {
		p.exhausted = true
	}
	if fetched == 0 {
		return nil, nil
	}
	return el.Events, nil
}

// CollectAll drains every remaining page into one slice, holding the whole
// result set in memory.
func (p *EventPaginator) CollectAll(ctx context.Context) ([]Event, error) {
	var all []Event
	for {
		page, err := p.NextPage(ctx)
		if err != nil {
			return all, err
		}
		if page == nil {
			return all, nil
		}
		all = append(all, page...)
	}
}

// EntityPaginator walks ListEntities with limit/offset.
type EntityPaginator struct {
	client    *Client
	opts      ListEntitiesOptions
	pageSize  int
	offset    int
	exhausted bool
	lastHead  string
}

// ListEntitiesPaged returns a paginator over ListEntities. opts.Limit
// (default DefaultPageSize) is the page size and opts.Offset the starting
// offset.
func (c *Client) ListEntitiesPaged(opts ListEntitiesOptions) *EntityPaginator {
	size := opts.Limit
	if size <= 0 {
		size = DefaultPageSize
	}
	return &EntityPaginator{client: c, opts: opts, pageSize: size, offset: max(opts.Offset, 0)}
}

// PageSize is the limit sent on each request.
func (p *EntityPaginator) PageSize() int { return p.pageSize }

// Offset is where the next page starts: the count consumed so far.
func (p *EntityPaginator) Offset() int { return p.offset }

// Exhausted reports whether every page has been consumed.
func (p *EntityPaginator) Exhausted() bool { return p.exhausted }

// NextPage fetches the next page; it returns nil, nil once the results are
// exhausted.
func (p *EntityPaginator) NextPage(ctx context.Context) ([]EntitySummary, error) {
	if p.exhausted {
		return nil, nil
	}
	opts := p.opts
	opts.Limit = p.pageSize
	opts.Offset = p.offset
	resp, err := p.client.ListEntities(ctx, opts)
	if err != nil {
		return nil, err
	}
	if len(resp.Entities) > 0 {
		head := resp.Entities[0].EntityID
		if opts.Offset > 0 && head == p.lastHead {
			p.exhausted = true
			return nil, noProgress("entities", opts.Offset, head)
		}
		p.lastHead = head
	}
	fetched := len(resp.Entities)
	p.offset += fetched
	if !resp.HasMore || fetched < p.pageSize {
		p.exhausted = true
	}
	if fetched == 0 {
		return nil, nil
	}
	return resp.Entities, nil
}

// CollectAll drains every remaining page into one slice.
func (p *EntityPaginator) CollectAll(ctx context.Context) ([]EntitySummary, error) {
	var all []EntitySummary
	for {
		page, err := p.NextPage(ctx)
		if err != nil {
			return all, err
		}
		if page == nil {
			return all, nil
		}
		all = append(all, page...)
	}
}
