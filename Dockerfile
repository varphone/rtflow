# syntax=docker/dockerfile:1
# rtflow-server container image (used by deploy/helm/rtflow-ha).
# Build: docker build -t ghcr.io/varphone/rtflow-server:0.13.0 .

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
# No --locked: this repository does not commit Cargo.lock (see the
# version pins in the workspace manifest, which keep resolution on
# known-good releases).
RUN cargo build --release -p rtflow-server

FROM debian:bookworm-slim AS runtime
# hadolint ignore=DL3008 (runtime CA bundle: prefer distro security updates over a pinned version)
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd -r -g 10001 rtflow \
 && useradd -r -u 10001 -g rtflow -d /work rtflow \
 && mkdir -p /work/state \
 && chown -R rtflow:rtflow /work
COPY --from=build /src/target/release/rtflow-server /usr/local/bin/rtflow-server
WORKDIR /work
USER rtflow
EXPOSE 8554 1935 13080 18088 9000/udp
ENTRYPOINT ["rtflow-server"]
CMD ["--config", "/work/rtflow.toml"]
