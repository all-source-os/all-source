"""Core spends a client assertion on its first signing write (ADR-026 invariant 7),
so two signing writes inside the assertion cache window carry two different
assertions, while reads keep the cached one."""

import base64
import json
from pathlib import Path
from typing import List

from pytest_httpx import HTTPXMock

from allsource_client import AllSourceClient
from allsource_client.assertion import Es256AssertionProvider

KEY = (Path(__file__).resolve().parents[2] / "rust/tests/fixtures/es256_interop_test_key.pem").read_bytes()
REQUEST = {
    "request_id": "r1",
    "state": "pending",
    "key_alias": "k",
    "key_id": "id",
    "purpose": "p",
    "subject": "s",
    "payload_digest": "d",
    "payload_size": 1,
    "requester": {"client_id": "c", "thumbprint": "t"},
    "on_behalf_of": {"subject": "u", "kind": "agent"},
    "expires_at": "2026-12-19T12:00:00Z",
    "requested_at": "2026-12-16T12:00:00Z",
    "history": [],
}


def _jti(authorization: str) -> str:
    payload = authorization.removeprefix("Bearer ").split(".")[1]
    return str(json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))["jti"])


def test_every_signing_write_carries_a_fresh_assertion(httpx_mock: HTTPXMock) -> None:
    for _ in range(6):
        httpx_mock.add_response(status_code=201, json=REQUEST)
    provider = Es256AssertionProvider.from_pkcs8_pem(KEY, "longhand-control-plane", "asserted-tenant", "kid-1")
    with AllSourceClient(base_url="http://localhost:3902", credential_provider=provider) as client:
        filing = dict(
            key_alias="k",
            payload_digest="d",
            payload_size=1,
            purpose="p",
            subject="s",
            on_behalf_of={"subject": "u", "kind": "agent"},
        )
        client.file_signature_request(**filing)  # type: ignore[arg-type]
        client.file_signature_request(**filing)  # type: ignore[arg-type]
        client.cancel_signature_request("r1")
        client.approve_signature_request("r1", payload_digest="d", payload=b"x", subject="a", display="a")
        client.get_signature_request("r1")
        client.get_signature_request("r1")

    jtis: List[str] = [_jti(r.headers["Authorization"]) for r in httpx_mock.get_requests()]
    assert len(jtis) == 6
    assert len(set(jtis[:4])) == 4, jtis
    assert jtis[4] == jtis[5], "reads reuse the cached assertion"
    assert jtis[4] not in jtis[:4], "a write's assertion is never cached"
