# The donor image ships the shim @cloudflare/sandbox runs in the container; keep its tag equal to the package version.
FROM docker.io/cloudflare/sandbox:1.0.3 AS sandbox-tools

FROM alpine:3.22
COPY --from=sandbox-tools /usr/local/bin/sandbox-shim /usr/local/bin/sandbox-shim
CMD ["sleep", "infinity"]
