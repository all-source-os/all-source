"""Rotation and self-revocation proofs (ADR-022 section 2) match the shared fixture.

The Rust, TypeScript and Go suites and the gateway's interop test read the same
file.
"""

import base64
import json
from pathlib import Path
from typing import Any, Dict

import pytest
from pytest_httpx import HTTPXMock

pytest.importorskip("cryptography")

from cryptography.hazmat.primitives import hashes  # noqa: E402
from cryptography.hazmat.primitives.asymmetric import ec  # noqa: E402
from cryptography.hazmat.primitives.asymmetric.utils import encode_dss_signature  # noqa: E402

from allsource_client import (  # noqa: E402
    AllSourceAsyncClient,
    AllSourceClient,
    AllSourceError,
    Es256AssertionProvider,
    KEY_PROOF_HEADER,
    SuccessorKey,
)

FIXTURES = Path(__file__).resolve().parents[2] / "rust" / "tests" / "fixtures"
FIXTURE: Dict[str, Any] = json.loads((FIXTURES / "client_key_proofs.json").read_text())
PARENT_PEM = (FIXTURES / FIXTURE["parent"]["key"]).read_bytes()
SUCCESSOR_PEM = (FIXTURES / FIXTURE["successor"]["key"]).read_bytes()
BASE_URL = "http://gateway.test"


def _b64url_decode(part: str) -> bytes:
    return base64.urlsafe_b64decode(part + "=" * (-len(part) % 4))


def segment(token: str, index: int) -> Dict[str, Any]:
    data: Dict[str, Any] = json.loads(_b64url_decode(token.split(".")[index]))
    return data


def verify(token: str, jwk: Dict[str, str]) -> None:
    public = ec.EllipticCurvePublicNumbers(
        int.from_bytes(_b64url_decode(jwk["x"]), "big"),
        int.from_bytes(_b64url_decode(jwk["y"]), "big"),
        ec.SECP256R1(),
    ).public_key()
    header, claims, signature = token.split(".")
    raw = _b64url_decode(signature)
    der = encode_dss_signature(int.from_bytes(raw[:32], "big"), int.from_bytes(raw[32:], "big"))
    public.verify(der, f"{header}.{claims}".encode("ascii"), ec.ECDSA(hashes.SHA256()))


def parent() -> Es256AssertionProvider:
    return Es256AssertionProvider.from_pkcs8_pem(
        PARENT_PEM,
        FIXTURE["client_id"],
        FIXTURE["tenant"],
        FIXTURE["parent"]["kid"],
        FIXTURE["audience"],
    )


def successor() -> SuccessorKey:
    return SuccessorKey.from_pkcs8_pem(SUCCESSOR_PEM)


class TestFixture:
    def test_the_committed_proofs_verify_with_the_named_public_keys(self) -> None:
        rotation, revoke = FIXTURE["rotation"], FIXTURE["revoke"]
        body = rotation["request"]["body"]
        verify(body["parent_proof"], FIXTURE["parent"]["jwk"])
        verify(body["successor_proof"], FIXTURE["successor"]["jwk"])
        assert segment(body["parent_proof"], 1) == rotation["claims"]
        assert segment(body["successor_proof"], 1) == rotation["claims"]
        proof = revoke["request"]["headers"][KEY_PROOF_HEADER]
        verify(proof, FIXTURE["parent"]["jwk"])
        assert segment(proof, 1) == revoke["claims"]

    def test_the_sdk_derives_both_kids_and_the_successor_jwk(self) -> None:
        assert successor().kid == FIXTURE["successor"]["kid"]
        assert successor().public_jwk() == FIXTURE["successor"]["jwk"]
        assert SuccessorKey.from_pkcs8_pem(PARENT_PEM).kid == FIXTURE["parent"]["kid"]

    def test_the_sdk_mints_the_committed_headers_and_claims(self) -> None:
        rotation, revoke = FIXTURE["rotation"], FIXTURE["revoke"]
        body = parent().rotation_body_at(
            successor(), rotation["scopes"], rotation["revoke_self"], rotation["jti"], FIXTURE["iat"]
        )
        assert body["jwk"] == rotation["request"]["body"]["jwk"]
        assert segment(body["parent_proof"], 0) == rotation["header_parent"]
        assert segment(body["successor_proof"], 0) == rotation["header_successor"]
        assert segment(body["parent_proof"], 1) == rotation["claims"]
        assert segment(body["successor_proof"], 1) == rotation["claims"]
        verify(body["successor_proof"], FIXTURE["successor"]["jwk"])

        proof = parent().revoke_proof_at(revoke["jti"], FIXTURE["iat"])
        assert segment(proof, 0) == revoke["header"]
        assert segment(proof, 1) == revoke["claims"]

    def test_a_rotation_needs_a_scope(self) -> None:
        with pytest.raises(ValueError):
            parent().rotation_body(successor(), [])


def _rotated() -> Dict[str, Any]:
    return {
        "kid": FIXTURE["successor"]["kid"],
        "tenant_id": FIXTURE["tenant"],
        "client_id": FIXTURE["client_id"],
        "source": "key",
        "revoked_kid": FIXTURE["parent"]["kid"],
    }


def _check_rotation(request: Any) -> None:
    expected = FIXTURE["rotation"]["request"]
    assert request.method == expected["method"]
    assert request.url.path == expected["path"]
    bearer = request.headers["authorization"].removeprefix("Bearer ")
    assert segment(bearer, 0)["kid"] == FIXTURE["parent"]["kid"]
    body = json.loads(request.content)
    assert sorted(body) == ["jwk", "parent_proof", "successor_proof"]
    assert body["jwk"] == expected["body"]["jwk"]
    claims = segment(body["parent_proof"], 1)
    assert claims["revoke_self"] is True
    assert claims["scopes"] == FIXTURE["rotation"]["scopes"]


class TestClient:
    def test_rotation_sends_both_proofs_under_the_parent_bearer(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(status_code=201, json=_rotated())
        with AllSourceClient(api_key="static-key-not-used", base_url=BASE_URL) as client:
            rotated = client.rotate_client_key(
                parent(), successor(), FIXTURE["rotation"]["scopes"], revoke_self=True
            )
        assert rotated["kid"] == FIXTURE["successor"]["kid"]
        assert rotated["revoked_kid"] == FIXTURE["parent"]["kid"]
        _check_rotation(httpx_mock.get_requests()[0])

    async def test_async_rotation_sends_the_same_request(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(status_code=201, json=_rotated())
        async with AllSourceAsyncClient(api_key="static-key-not-used", base_url=BASE_URL) as client:
            await client.rotate_client_key(
                parent(), successor(), FIXTURE["rotation"]["scopes"], revoke_self=True
            )
        _check_rotation(httpx_mock.get_requests()[0])

    def test_self_revocation_sends_the_key_proof_header(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(json={"kid": FIXTURE["parent"]["kid"], "cascaded": []})
        with AllSourceClient(api_key="static-key-not-used", base_url=BASE_URL) as client:
            revoked = client.revoke_own_client_key(parent())
        assert revoked["kid"] == FIXTURE["parent"]["kid"]

        request = httpx_mock.get_requests()[0]
        assert request.method == "DELETE"
        assert request.url.path == FIXTURE["revoke"]["request"]["path"]
        bearer = request.headers["authorization"].removeprefix("Bearer ")
        assert segment(bearer, 0)["kid"] == FIXTURE["parent"]["kid"]
        claims = segment(request.headers[KEY_PROOF_HEADER], 1)
        unpinned = ("jti", "iat", "exp")
        expected = {k: v for k, v in FIXTURE["revoke"]["claims"].items() if k not in unpinned}
        assert {k: v for k, v in claims.items() if k not in unpinned} == expected

    def test_a_refusal_raises_with_the_gateway_code(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(
            status_code=409, json={"error": "successor_exists", "message": "has a successor"}
        )
        with AllSourceClient(api_key="k", base_url=BASE_URL) as client:
            with pytest.raises(AllSourceError) as refused:
                client.rotate_client_key(parent(), successor(), ["events:read"])
        assert refused.value.status_code == 409
        assert refused.value.body["error"] == "successor_exists"
