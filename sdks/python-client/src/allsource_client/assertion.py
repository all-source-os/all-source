"""ES256 client assertions for a gateway that holds this client's registered public key.

Needs the optional `cryptography` dependency: ``pip install 'allsource-client[assertion]'``.
"""

from __future__ import annotations

import base64
import hashlib
import json
import threading
import time
import uuid
from typing import Any, Callable, Dict, Optional, Sequence, Tuple, Union

from allsource_client import _protocol as proto

try:
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature
except ImportError as exc:  # pragma: no cover - exercised only without the extra
    raise ImportError(
        "Es256AssertionProvider needs the 'cryptography' package: "
        "pip install 'allsource-client[assertion]'"
    ) from exc

ASSERTION_LIFETIME_SECS = 60
"""Lifetime of each assertion. The gateway refuses anything longer than 60s."""

ASSERTION_REFRESH_SECS = 15
"""A cached assertion is replaced this long before it expires."""

DEFAULT_AUDIENCE = "https://api.all-source.xyz"

KEY_PROOF_HEADER = "AllSource-Key-Proof"
"""The header that carries a self-revocation proof."""

_P256_COORDINATE_BYTES = 32


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _compact_json(value: Dict[str, Any]) -> bytes:
    return json.dumps(value, separators=(",", ":")).encode("utf-8")


def public_jwk(public_key: ec.EllipticCurvePublicKey) -> Dict[str, str]:
    """The P-256 public JWK the gateway registers: `kty`, `crv`, `x`, `y` only."""
    if not isinstance(public_key.curve, ec.SECP256R1):
        raise ValueError("client signing key must be on the P-256 curve")
    numbers = public_key.public_numbers()
    return {
        "kty": "EC",
        "crv": "P-256",
        "x": _b64url(numbers.x.to_bytes(_P256_COORDINATE_BYTES, "big")),
        "y": _b64url(numbers.y.to_bytes(_P256_COORDINATE_BYTES, "big")),
    }


def jwk_thumbprint(public_key: ec.EllipticCurvePublicKey) -> str:
    """RFC 7638 thumbprint of a P-256 public key: the `kid` the gateway registers."""
    jwk = public_jwk(public_key)
    canonical = f'{{"crv":"P-256","kty":"EC","x":"{jwk["x"]}","y":"{jwk["y"]}"}}'
    return _b64url(hashlib.sha256(canonical.encode("ascii")).digest())


def _sign(key: ec.EllipticCurvePrivateKey, kid: str, claims: Dict[str, Any]) -> str:
    header = {"typ": "JWT", "alg": "ES256", "kid": kid}
    signing_input = f"{_b64url(_compact_json(header))}.{_b64url(_compact_json(claims))}"
    der = key.sign(signing_input.encode("ascii"), ec.ECDSA(hashes.SHA256()))
    r, s = decode_dss_signature(der)
    signature = r.to_bytes(_P256_COORDINATE_BYTES, "big") + s.to_bytes(
        _P256_COORDINATE_BYTES, "big"
    )
    return f"{signing_input}.{_b64url(signature)}"


def _load_p256(pem: Union[bytes, str], what: str) -> ec.EllipticCurvePrivateKey:
    data = pem.encode("ascii") if isinstance(pem, str) else pem
    try:
        key = serialization.load_pem_private_key(data, password=None)
    except (ValueError, TypeError) as exc:
        raise ValueError(f"{what} is not a P-256 PKCS#8 PEM: {exc}") from exc
    if not isinstance(key, ec.EllipticCurvePrivateKey) or not isinstance(
        key.curve, ec.SECP256R1
    ):
        raise ValueError(f"{what} is not a P-256 PKCS#8 PEM")
    return key


class SuccessorKey:
    """The key a client rotates to.

    Its `kid` is the RFC 7638 thumbprint of its public half, computed here,
    because the gateway refuses any other.
    """

    def __init__(self, private_key: ec.EllipticCurvePrivateKey) -> None:
        if not isinstance(private_key, ec.EllipticCurvePrivateKey) or not isinstance(
            private_key.curve, ec.SECP256R1
        ):
            raise ValueError("successor key must be a P-256 private key")
        self._key = private_key
        self._kid = jwk_thumbprint(private_key.public_key())

    @classmethod
    def from_pkcs8_pem(cls, pem: Union[bytes, str]) -> SuccessorKey:
        return cls(_load_p256(pem, "successor key"))

    @property
    def kid(self) -> str:
        return self._kid

    def public_jwk(self) -> Dict[str, str]:
        return public_jwk(self._key.public_key())

    def __repr__(self) -> str:
        return f"SuccessorKey(kid={self._kid!r})"


class Es256AssertionProvider:
    """Mints a 60-second ES256 assertion and reuses it until 15 seconds before it expires.

    `client_id` becomes `iss`, `tenant` becomes `sub`, `kid` names the
    registered key and defaults to the RFC 7638 thumbprint of the key's public
    half, and `audience` must equal the gateway's `ALLSOURCE_ASSERTION_AUDIENCE`.
    Safe to share between threads. Pass it as `credential_provider`.
    """

    def __init__(
        self,
        private_key: ec.EllipticCurvePrivateKey,
        client_id: str,
        tenant: str,
        kid: Optional[str] = None,
        audience: str = DEFAULT_AUDIENCE,
        *,
        clock: Callable[[], float] = time.time,
    ) -> None:
        if not isinstance(private_key, ec.EllipticCurvePrivateKey) or not isinstance(
            private_key.curve, ec.SECP256R1
        ):
            raise ValueError("client signing key must be a P-256 private key")
        resolved_kid = jwk_thumbprint(private_key.public_key()) if kid is None else kid
        if not client_id or not tenant or not resolved_kid or not audience:
            raise ValueError("client_id, tenant, kid and audience are all required")
        self._key = private_key
        self._client_id = client_id
        self._tenant = tenant
        self._kid = resolved_kid
        self._audience = audience
        self._clock = clock
        self._lock = threading.Lock()
        self._cached: Optional[Tuple[str, int]] = None
        self._mint(self._now())

    @classmethod
    def from_pkcs8_pem(
        cls,
        pem: Union[bytes, str],
        client_id: str,
        tenant: str,
        kid: Optional[str] = None,
        audience: str = DEFAULT_AUDIENCE,
        *,
        clock: Callable[[], float] = time.time,
    ) -> Es256AssertionProvider:
        """Build a provider from a PKCS#8 PEM P-256 private key.

        A key that cannot sign ES256 is refused here rather than on the first request.
        """
        key = _load_p256(pem, "client signing key")
        return cls(key, client_id, tenant, kid, audience, clock=clock)

    @property
    def kid(self) -> str:
        return self._kid

    @property
    def tenant(self) -> str:
        return self._tenant

    def rotation_body(
        self, successor: SuccessorKey, scopes: Sequence[str], revoke_self: bool = False
    ) -> Dict[str, Any]:
        """The body of a key-authenticated rotation, `{jwk, parent_proof, successor_proof}`.

        One claim set signed once by this key and once by `successor`. `scopes`
        must be a non-empty subset of this key's; with `revoke_self` the gateway
        revokes this key in the same write. Each call mints a new `jti`.
        """
        return self.rotation_body_at(
            successor, scopes, revoke_self, str(uuid.uuid4()), self._now()
        )

    def rotation_body_at(
        self,
        successor: SuccessorKey,
        scopes: Sequence[str],
        revoke_self: bool,
        jti: str,
        iat: int,
    ) -> Dict[str, Any]:
        """`rotation_body` with a pinned `jti` and issue time, for fixtures."""
        if not scopes:
            raise ValueError("a successor needs at least one scope")
        claims: Dict[str, Any] = {
            "iss": self._client_id,
            "sub": self._tenant,
            "aud": f"{self._audience}/client-keys/rotate",
            "parent_kid": self._kid,
            "successor_kid": successor.kid,
            "scopes": list(scopes),
            "revoke_self": revoke_self,
            "jti": jti,
            "iat": iat,
            "exp": iat + ASSERTION_LIFETIME_SECS,
        }
        return {
            "jwk": successor.public_jwk(),
            "parent_proof": _sign(self._key, self._kid, claims),
            "successor_proof": _sign(successor._key, successor.kid, claims),
        }

    def revoke_proof(self) -> str:
        """The `AllSource-Key-Proof` value for revoking this key with its own credential."""
        return self.revoke_proof_at(str(uuid.uuid4()), self._now())

    def revoke_proof_at(self, jti: str, iat: int) -> str:
        """`revoke_proof` with a pinned `jti` and issue time, for fixtures."""
        return _sign(
            self._key,
            self._kid,
            {
                "iss": self._client_id,
                "sub": self._tenant,
                "aud": f"{self._audience}/client-keys/revoke",
                "kid": self._kid,
                "jti": jti,
                "iat": iat,
                "exp": iat + ASSERTION_LIFETIME_SECS,
            },
        )

    def __repr__(self) -> str:
        return (
            f"Es256AssertionProvider(client_id={self._client_id!r}, tenant={self._tenant!r}, "
            f"kid={self._kid!r}, audience={self._audience!r})"
        )

    def _now(self) -> int:
        return int(self._clock())

    def _mint(self, iat: int) -> Tuple[str, int]:
        exp = iat + ASSERTION_LIFETIME_SECS
        claims = {
            "iss": self._client_id,
            "sub": self._tenant,
            "aud": self._audience,
            "iat": iat,
            "exp": exp,
            "jti": str(uuid.uuid4()),
        }
        return _sign(self._key, self._kid, claims), exp

    def mint_at(self, iat: int) -> str:
        """An uncached assertion issued at `iat` (Unix seconds), for fixtures that pin the clock."""
        return self._mint(iat)[0]

    def bearer(self) -> str:
        """The current assertion, minting a new one within 15 seconds of expiry."""
        now = self._now()
        with self._lock:
            if self._cached is not None:
                token, exp = self._cached
                if now + ASSERTION_REFRESH_SECS < exp:
                    return token
            token, exp = self._mint(now)
            self._cached = (token, exp)
            return token

    def single_use_bearer(self) -> str:
        """A fresh assertion that is never cached, so no later request reuses its `jti`."""
        return self._mint(self._now())[0]

    def __call__(self) -> str:
        return self.bearer()


def rotation_request(
    parent: Es256AssertionProvider,
    successor: SuccessorKey,
    scopes: Sequence[str],
    revoke_self: bool,
) -> proto.Request:
    """`POST /api/v1/tenants/{tenant}/client-keys` under `parent`'s own bearer."""
    return proto.Request(
        "POST",
        f"/api/v1/tenants/{proto.segment(parent.tenant)}/client-keys",
        body=parent.rotation_body(successor, scopes, revoke_self),
        headers={"Authorization": f"Bearer {parent.bearer()}"},
    )


def revoke_request(key: Es256AssertionProvider) -> proto.Request:
    """`DELETE /api/v1/tenants/{tenant}/client-keys/{kid}` under `key`'s own bearer."""
    return proto.Request(
        "DELETE",
        f"/api/v1/tenants/{proto.segment(key.tenant)}/client-keys/{proto.segment(key.kid)}",
        headers={
            "Authorization": f"Bearer {key.bearer()}",
            KEY_PROOF_HEADER: key.revoke_proof(),
        },
    )
