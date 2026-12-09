#!/usr/bin/env python3
"""Minimal OIDC issuer for a local Narsor test. Not for production.

Narsor accepts a plain-HTTP issuer only on loopback, so this listens on
127.0.0.1. It serves the discovery document and the JWKS, and mints RS256
access tokens signed with a key kept in the state directory.

  dev-oidc.py serve STATE_DIR [--port 5556]
  dev-oidc.py mint  STATE_DIR --out TOKEN_FILE [--port 5556] [--hours 12]

Requires the `cryptography` package.
"""

import argparse
import base64
import json
import os
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa

AUDIENCE = "narsor-api"
SUBJECT = "kind-owner"
KEY_ID = "dev-1"


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def int_b64url(value: int) -> str:
    return b64url(value.to_bytes((value.bit_length() + 7) // 8, "big"))


def load_key(state: Path):
    path = state / "oidc-key.pem"
    if not path.exists():
        state.mkdir(parents=True, exist_ok=True)
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        pem = key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as file:
            file.write(pem)
    return serialization.load_pem_private_key(path.read_bytes(), password=None)


def issuer(port: int) -> str:
    return f"http://127.0.0.1:{port}"


def serve(state: Path, port: int) -> None:
    numbers = load_key(state).public_key().public_numbers()
    jwks = {
        "keys": [
            {
                "kty": "RSA",
                "use": "sig",
                "alg": "RS256",
                "kid": KEY_ID,
                "n": int_b64url(numbers.n),
                "e": int_b64url(numbers.e),
            }
        ]
    }
    discovery = {
        "issuer": issuer(port),
        "jwks_uri": f"{issuer(port)}/jwks",
        "id_token_signing_alg_values_supported": ["RS256"],
    }
    routes = {
        "/.well-known/openid-configuration": discovery,
        "/jwks": jwks,
    }

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            body = routes.get(self.path)
            if body is None:
                self.send_error(404)
                return
            data = json.dumps(body).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    print(f"OIDC issuer {issuer(port)} (audience {AUDIENCE}, subject {SUBJECT})")
    HTTPServer(("127.0.0.1", port), Handler).serve_forever()


def mint(state: Path, port: int, out: Path, hours: int) -> None:
    key = load_key(state)
    now = int(time.time())
    header = {"alg": "RS256", "typ": "JWT", "kid": KEY_ID}
    claims = {
        "iss": issuer(port),
        "sub": SUBJECT,
        "aud": AUDIENCE,
        "iat": now,
        "nbf": now,
        "exp": now + hours * 3600,
    }
    signing_input = (
        b64url(json.dumps(header).encode()) + "." + b64url(json.dumps(claims).encode())
    )
    signature = key.sign(signing_input.encode(), padding.PKCS1v15(), hashes.SHA256())
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as file:
        file.write(signing_input + "." + b64url(signature) + "\n")
    print(f"Token written to {out} (valid {hours} h)")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["serve", "mint"])
    parser.add_argument("state", type=Path)
    parser.add_argument("--port", type=int, default=5556)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--hours", type=int, default=12)
    args = parser.parse_args()
    if args.command == "serve":
        serve(args.state, args.port)
    else:
        if args.out is None:
            parser.error("mint needs --out")
        mint(args.state, args.port, args.out, args.hours)


if __name__ == "__main__":
    main()
