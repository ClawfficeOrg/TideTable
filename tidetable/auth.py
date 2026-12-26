"""Dashboard assertions. The browser never holds a hub credential."""
from __future__ import annotations

import base64
import hashlib
import hmac
import json
import os
import re
import time
from dataclasses import dataclass


@dataclass(frozen=True)
class DashboardIdentity:
    principal: str
    expires: int
    projects: tuple[str, ...] = ()


def verify_dashboard(proof: str, target: str, body: bytes | None = None) -> DashboardIdentity | None:
    """Authenticate a short-lived proxy request bound to the exact target and optional POST body."""
    key = os.getenv("TK_DASHBOARD_KEY", "")
    issuers = {os.getenv("AUTHENTIK_ISSUER", "")} - {""}
    pool = os.getenv("TK_TIDEPOOL_URL", "")
    if pool.startswith("https://"):
        issuers.add("tidepool:" + pool)
    if len(key) < 32 or not issuers or len(proof) > 4096:
        return None
    payload, _, signature = proof.partition(".")
    if not re.fullmatch(r"[A-Za-z0-9_-]+", payload) or not re.fullmatch(r"[a-f0-9]{64}", signature):
        return None
    message = f"GET\n{target}\n{payload}" if body is None else (
        f"POST\n{target}\n{payload}\n{hashlib.sha256(body).hexdigest()}")
    expected = hmac.digest(key.encode(), message.encode(), "sha256")
    if not hmac.compare_digest(expected.hex(), signature):
        return None
    try:
        claims = json.loads(base64.urlsafe_b64decode(payload + "==="))
        expires = claims["exp"]
        principal = claims["sub"]
        now = int(time.time())
        if (claims["iss"] not in issuers or claims["aud"] != "tidetable-hub"
                or type(expires) is not int or not now < expires <= now + 30
                or not isinstance(principal, str) or not re.fullmatch("[a-f0-9]{64}", principal)):
            return None
        return DashboardIdentity(principal, expires)
    except (KeyError, TypeError, ValueError):
        return None
