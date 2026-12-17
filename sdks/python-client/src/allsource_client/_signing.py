"""Approval-gated signing (ADR-026): requests, results and refusals, shared by both clients.

A request key files a signature request over a payload's digest; an approve
key, used only from a human session, resends the exact payload and receives
the signature. Keys and grants are changed only by `tooling/signing-admin`.
"""

from __future__ import annotations

import base64
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional

import httpx

from allsource_client import _protocol as proto
from allsource_client.types import AllSourceError

RATE_LIMITED = "signing_rate_limited"
DEFAULT_RATE_LIMIT_WAIT = 1.0


class SigningError(AllSourceError):
    """A signing refusal: `code` is the `error` code, `retry_after` the wait the answer asked for."""

    def __init__(
        self,
        code: str,
        message: str,
        status_code: int,
        retry_after: Optional[float] = None,
        body: Any = None,
    ) -> None:
        super().__init__(code=code, message=message, status_code=status_code, body=body)
        self.retry_after = retry_after


@dataclass(frozen=True)
class SignatureRequest:
    """A request as every signing route returns it; `state` is pending, issued, rejected,
    cancelled or expired. `signature` and `public_key` are standard base64 once issued."""

    request_id: str
    state: str
    key_alias: str
    key_id: str
    purpose: str
    subject: str
    payload_digest: str
    payload_size: int
    requester: Dict[str, str]
    on_behalf_of: Dict[str, str]
    expires_at: str
    requested_at: str
    client_request_id: Optional[str] = None
    decided_at: Optional[str] = None
    approver: Optional[Dict[str, str]] = None
    reason: Optional[str] = None
    signature: Optional[str] = None
    public_key: Optional[str] = None
    history: List[Dict[str, Any]] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> SignatureRequest:
        return cls(
            request_id=str(data["request_id"]),
            state=str(data["state"]),
            key_alias=str(data["key_alias"]),
            key_id=str(data["key_id"]),
            purpose=str(data["purpose"]),
            subject=str(data["subject"]),
            payload_digest=str(data["payload_digest"]),
            payload_size=int(data["payload_size"]),
            requester=dict(data["requester"]),
            on_behalf_of=dict(data["on_behalf_of"]),
            expires_at=str(data["expires_at"]),
            requested_at=str(data["requested_at"]),
            client_request_id=data.get("client_request_id"),
            decided_at=data.get("decided_at"),
            approver=data.get("approver"),
            reason=data.get("reason"),
            signature=data.get("signature"),
            public_key=data.get("public_key"),
            history=list(data.get("history") or []),
        )


@dataclass(frozen=True)
class FiledSignatureRequest:
    """`created` is False for an idempotent hit on a pending request with the same client_request_id."""

    request: SignatureRequest
    created: bool


@dataclass(frozen=True)
class SignatureRequestPage:
    requests: List[SignatureRequest]
    next: Optional[str]


@dataclass(frozen=True)
class SigningKey:
    key_id: str
    alias: str
    algorithm: str
    status: str
    origin: str
    public_key: str
    created_by: str
    created_at: str

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> SigningKey:
        return cls(**{name: str(data[name]) for name in cls.__dataclass_fields__})


class SingleUseAuth(httpx.Auth):
    """Sends one fixed bearer: a signing write's own assertion."""

    def __init__(self, bearer: str) -> None:
        self._bearer = bearer

    def auth_flow(self, request: httpx.Request) -> Any:
        request.headers["Authorization"] = f"Bearer {self._bearer}"
        yield request


def single_use_auth(credential: Any, method: str) -> Any:
    """For a signing write, a fresh assertion from a provider that can mint one.

    Core spends a client assertion on its first signing write (ADR-026) and
    refuses a reused `jti` with `assertion_replayed`, so a write never takes the
    provider's cached assertion. Reads, static keys and providers without
    `single_use_bearer` keep the client's own auth (`httpx.USE_CLIENT_DEFAULT`).
    """
    mint = getattr(credential, "single_use_bearer", None)
    if method == "GET" or not callable(mint):
        return httpx.USE_CLIENT_DEFAULT
    return SingleUseAuth(mint())


def _approver(subject: str, display: str, session_kind: str) -> Dict[str, str]:
    return {"subject": subject, "display": display, "session_kind": session_kind}


def file_request(
    *,
    key_alias: str,
    payload_digest: str,
    payload_size: int,
    purpose: str,
    subject: str,
    on_behalf_of: Dict[str, str],
    expires_in_seconds: Optional[int] = None,
    client_request_id: Optional[str] = None,
) -> proto.Request:
    body: Dict[str, Any] = {
        "key_alias": key_alias,
        "payload_digest": payload_digest,
        "payload_size": payload_size,
        "purpose": purpose,
        "subject": subject,
        "on_behalf_of": on_behalf_of,
    }
    if expires_in_seconds is not None:
        body["expires_in_seconds"] = expires_in_seconds
    if client_request_id is not None:
        body["client_request_id"] = client_request_id
    return proto.Request("POST", "/api/v1/signing/requests", body=body)


def request_path(request_id: str, action: Optional[str] = None) -> str:
    path = "/api/v1/signing/requests/" + proto.segment(request_id)
    return f"{path}/{action}" if action else path


def list_request(
    *,
    state: Optional[str] = None,
    purpose: Optional[str] = None,
    limit: Optional[int] = None,
    after: Optional[str] = None,
) -> proto.Request:
    params: Dict[str, str] = {}
    if state is not None:
        params["state"] = state
    if purpose is not None:
        params["purpose"] = purpose
    if limit is not None:
        params["limit"] = str(limit)
    if after is not None:
        params["after"] = after
    return proto.Request("GET", "/api/v1/signing/requests", params=params)


def approve_request(
    request_id: str, *, payload_digest: str, payload: bytes, subject: str, display: str, session_kind: str
) -> proto.Request:
    return proto.Request(
        "POST",
        request_path(request_id, "approve"),
        body={
            "payload_digest": payload_digest,
            "payload": base64.b64encode(payload).decode("ascii"),
            "approver": _approver(subject, display, session_kind),
        },
    )


def reject_request(
    request_id: str, *, payload_digest: str, reason: str, subject: str, display: str, session_kind: str
) -> proto.Request:
    return proto.Request(
        "POST",
        request_path(request_id, "reject"),
        body={
            "payload_digest": payload_digest,
            "reason": reason,
            "approver": _approver(subject, display, session_kind),
        },
    )


def raise_for_status(response: httpx.Response) -> None:
    if response.status_code < 400:
        return
    try:
        body = response.json() if response.content else None
    except ValueError:
        body = None
    code = str(body.get("error")) if isinstance(body, dict) and body.get("error") else f"http_{response.status_code}"
    message = str(body.get("message") or code) if isinstance(body, dict) else code
    retry_after = proto.parse_retry_after(response.headers.get("Retry-After"))
    raise SigningError(code, message, response.status_code, retry_after, body)


def rate_limit_wait(response: httpx.Response) -> Optional[float]:
    """The wait before resending a filing, or None when it is not `signing_rate_limited`."""
    if response.status_code != 429:
        return None
    try:
        body = response.json() if response.content else None
    except ValueError:
        return None
    if not isinstance(body, dict) or body.get("error") != RATE_LIMITED:
        return None
    wait = proto.parse_retry_after(response.headers.get("Retry-After"))
    return DEFAULT_RATE_LIMIT_WAIT if wait is None else wait


def parse_request(response: httpx.Response) -> SignatureRequest:
    raise_for_status(response)
    return SignatureRequest.from_dict(proto.parse_json(response))


def parse_filed(response: httpx.Response) -> FiledSignatureRequest:
    return FiledSignatureRequest(parse_request(response), response.status_code == 201)


def parse_page(response: httpx.Response) -> SignatureRequestPage:
    raise_for_status(response)
    body = proto.parse_json(response) or {}
    return SignatureRequestPage(
        requests=[SignatureRequest.from_dict(r) for r in body.get("requests") or []],
        next=body.get("next"),
    )


def parse_key(response: httpx.Response) -> SigningKey:
    raise_for_status(response)
    return SigningKey.from_dict(proto.parse_json(response))


def parse_keys(response: httpx.Response) -> List[SigningKey]:
    raise_for_status(response)
    body = proto.parse_json(response) or {}
    return [SigningKey.from_dict(k) for k in body.get("keys") or []]
