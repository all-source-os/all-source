package allsource

import "fmt"

// InvalidQueueInputError is a queue input that breaks a rule; nothing was
// sent.
type InvalidQueueInputError struct {
	Field string
}

func (e *InvalidQueueInputError) Error() string {
	return fmt.Sprintf("allsource: invalid queue input %q", e.Field)
}

// PayloadTooLargeError is an event payload over the queue's byte limit;
// nothing was sent.
type PayloadTooLargeError struct {
	Bytes int
	Limit int
}

func (e *PayloadTooLargeError) Error() string {
	return fmt.Sprintf("queue payload is %d bytes, over the %d-byte limit; store the document elsewhere and pass its id as ref", e.Bytes, e.Limit)
}

// AlreadyEnqueuedError is a 409 on an enqueue: the item's entity already
// exists.
type AlreadyEnqueuedError struct {
	ID string
}

func (e *AlreadyEnqueuedError) Error() string {
	return fmt.Sprintf("allsource: queue item %s already exists", e.ID)
}

// QueueDefinitionMismatchError is a stored queue view that differs from the
// SDK's definition, or whose generation moved during MigrateView.
type QueueDefinitionMismatchError struct {
	View             string
	StoredGeneration int64
}

func (e *QueueDefinitionMismatchError) Error() string {
	return fmt.Sprintf("allsource: view %s (generation %d) is not this SDK's queue definition; run MigrateView deliberately", e.View, e.StoredGeneration)
}

// ViewsDisabledError is view info answering 404 views_disabled.
type ViewsDisabledError struct {
	View string
	API  *APIError
}

func (e *ViewsDisabledError) Error() string {
	return fmt.Sprintf("allsource: views are disabled on this Core; queue view %s cannot exist", e.View)
}

func (e *ViewsDisabledError) Unwrap() error { return e.API }

// ViewNotDefinedError is a missing queue view while NoDefineView is set.
type ViewNotDefinedError struct {
	View string
	API  *APIError
}

func (e *ViewNotDefinedError) Error() string {
	return fmt.Sprintf("allsource: queue view %s is not defined", e.View)
}

func (e *ViewNotDefinedError) Unwrap() error { return e.API }

// LeaseLostError is a job write refused because the job no longer holds its
// item: another writer moved the item, or the job already settled.
type LeaseLostError struct {
	ID string
}

func (e *LeaseLostError) Error() string {
	return fmt.Sprintf("allsource: lease on queue item %s lost", e.ID)
}

// ItemNotOpenError is a Dismiss refused after its one recovery retry.
type ItemNotOpenError struct {
	ID string
}

func (e *ItemNotOpenError) Error() string {
	return fmt.Sprintf("allsource: queue item %s is not open", e.ID)
}

// OutcomeUnknownError is an append whose outcome could not be resolved.
type OutcomeUnknownError struct {
	ID  string
	Err error
}

func (e *OutcomeUnknownError) Error() string {
	return fmt.Sprintf("allsource: outcome of the append to queue item %s is unknown: %v", e.ID, e.Err)
}

func (e *OutcomeUnknownError) Unwrap() error { return e.Err }

// QuotaExceededError is a 402 or a 429 quota_exceeded: the tenant's quota is
// spent and nothing was resent.
type QuotaExceededError struct {
	Status int
	API    *APIError
}

func (e *QuotaExceededError) Error() string {
	return fmt.Sprintf("allsource: quota exceeded (status %d)", e.Status)
}

func (e *QuotaExceededError) Unwrap() error { return e.API }

// EventRejectedError is a 422 schema_violation on a queue append.
type EventRejectedError struct {
	Detail string
	API    *APIError
}

func (e *EventRejectedError) Error() string {
	return "allsource: queue event rejected: " + e.Detail
}

func (e *EventRejectedError) Unwrap() error { return e.API }
