#!/usr/bin/env bash
# The container image's health check (the Dockerfile's HEALTHCHECK and compose.yaml): asks
# the server in the container for GET /api/v1/server/ready with `sparkles server ready` and succeeds on 200.
# /api/v1/server/ready answers 503 while the server starts and once it shuts down, and it needs no
# credentials with --auth-config. `sparkles server ready` tries plain HTTP and then HTTPS, so the
# check works with --tls-cert too. It accepts any certificate on the loopback address,
# which the server's certificate does not name. With --tls-client-auth required, it needs
# SPARKLES_TLS_IDENTITY, a PEM file with a client certificate and its key. SPARKLES_HEALTHCHECK_PORT names the port
# when `serve` listens on another one than 3030, and SPARKLES_HEALTHCHECK_URL replaces the
# whole target (a URL, or HOST:PORT).
set -euo pipefail

port=${SPARKLES_HEALTHCHECK_PORT:-3030}
exec sparkles server ready --quiet --timeout 4 --server "${SPARKLES_HEALTHCHECK_URL:-127.0.0.1:$port}"
