FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN cargo build --locked --release -p openmix-call-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin openmix
COPY --from=build /src/target/release/openmix-call-server /usr/local/bin/
USER openmix
ENV CALL_BIND_ADDR=0.0.0.0:8910
EXPOSE 8910
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["curl", "--fail", "--silent", "--output", "/dev/null", "http://127.0.0.1:8910/healthz"]
ENTRYPOINT ["/usr/local/bin/openmix-call-server"]
