"""AllSource Event Store Python SDK."""

from typing import TYPE_CHECKING, Any

from allsource_client.client import AllSourceClient, ReadModel
from allsource_client.async_client import AllSourceAsyncClient, AsyncReadModel
from allsource_client.credentials import AsyncCredentialProvider, CredentialProvider
from allsource_client.fold import EventFolder, fold_events
from allsource_client.queue import Job, Queue
from allsource_client.async_queue import AsyncJob, AsyncQueue
from allsource_client._queue_core import QueueEnqueued, QueuePage, QueueRow, SweepResult
from allsource_client.types import (
    LEGACY_KEY_SUNSET,
    AllSourceError,
    AlreadyEnqueued,
    EventRejected,
    InvalidQueueInput,
    ItemNotOpen,
    LeaseLost,
    OutcomeUnknown,
    PayloadTooLarge,
    QueueDefinitionMismatch,
    QueueError,
    QuotaExceeded,
    ViewNotDefined,
    ViewsDisabled,
    EntityState,
    EpochChangedError,
    Event,
    EventList,
    FeedCursor,
    FeedPage,
    InvalidViewError,
    LegacyKeySunsetError,
    NotModified,
    PrimeProjection,
    PrimeProjectionAck,
    PrimeProvenance,
    PrimeSnapshot,
    RateLimitedError,
    ReadModelCommit,
    ReadModelPage,
    SyncCheckpoint,
    SyncDelete,
    SyncItem,
    SyncReset,
    SyncUpsert,
    VersionConflictError,
    ViewChanges,
    ViewEntitiesPage,
    ViewInfo,
    ViewLatest,
    ViewNotFound,
    ViewResetError,
    ViewRow,
    ViewSummary,
)

__all__ = [
    "AllSourceClient",
    "AllSourceAsyncClient",
    "ReadModel",
    "AsyncReadModel",
    "EventFolder",
    "fold_events",
    "AllSourceError",
    "EntityState",
    "EpochChangedError",
    "Event",
    "EventList",
    "FeedCursor",
    "FeedPage",
    "InvalidViewError",
    "NotModified",
    "PrimeProjection",
    "PrimeProjectionAck",
    "PrimeProvenance",
    "PrimeSnapshot",
    "RateLimitedError",
    "ReadModelCommit",
    "ReadModelPage",
    "SyncCheckpoint",
    "SyncDelete",
    "SyncItem",
    "SyncReset",
    "SyncUpsert",
    "VersionConflictError",
    "ViewChanges",
    "ViewEntitiesPage",
    "ViewInfo",
    "ViewLatest",
    "ViewNotFound",
    "ViewResetError",
    "ViewRow",
    "ViewSummary",
    "CredentialProvider",
    "AsyncCredentialProvider",
    "LegacyKeySunsetError",
    "LEGACY_KEY_SUNSET",
    "Queue",
    "AsyncQueue",
    "Job",
    "AsyncJob",
    "QueueEnqueued",
    "QueuePage",
    "QueueRow",
    "SweepResult",
    "QueueError",
    "InvalidQueueInput",
    "PayloadTooLarge",
    "AlreadyEnqueued",
    "QueueDefinitionMismatch",
    "ViewsDisabled",
    "ViewNotDefined",
    "LeaseLost",
    "ItemNotOpen",
    "OutcomeUnknown",
    "QuotaExceeded",
    "EventRejected",
]

if TYPE_CHECKING:
    from allsource_client.assertion import Es256AssertionProvider as Es256AssertionProvider
    from allsource_client.assertion import jwk_thumbprint as jwk_thumbprint
    from allsource_client.assertion import KEY_PROOF_HEADER as KEY_PROOF_HEADER
    from allsource_client.assertion import SuccessorKey as SuccessorKey

_ASSERTION_EXPORTS = ("Es256AssertionProvider", "jwk_thumbprint", "KEY_PROOF_HEADER", "SuccessorKey")


def __getattr__(name: str) -> Any:
    # The signer needs the optional `cryptography` extra; import it only on use.
    if name in _ASSERTION_EXPORTS:
        from allsource_client import assertion

        return getattr(assertion, name)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")

# Read from the installed distribution metadata so this can never drift from
# the version in pyproject.toml. It previously hard-coded "0.1.0" while the
# package shipped as 0.22.0 — the kind of wrong answer that gets baked into a
# release and then quoted back at you in bug reports.
from importlib.metadata import PackageNotFoundError, version as _pkg_version

try:
    __version__ = _pkg_version("allsource-client")
except PackageNotFoundError:  # running from a source checkout, not installed
    __version__ = "0.0.0+local"
