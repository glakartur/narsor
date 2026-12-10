# The development OIDC issuer (deploy/kind/dev-oidc.py) as an image, for the
# kind smoke test of the Helm charts only. Not for production.
#
#   docker build -f deploy/kind/dev-oidc.Dockerfile -t <name> deploy/kind
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3 python3-cryptography \
    && rm -rf /var/lib/apt/lists/*
COPY dev-oidc.py /opt/dev-oidc/dev-oidc.py
USER 65532:65532
ENTRYPOINT ["python3", "/opt/dev-oidc/dev-oidc.py"]
