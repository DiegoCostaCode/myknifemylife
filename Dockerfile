# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
WORKDIR /app

COPY Cargo.toml Cargo.lock* ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && cargo build --release && rm -rf src

COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --shell /usr/sbin/nologin appuser

WORKDIR /app
COPY --from=builder /app/target/release/my-knife-my-life /usr/local/bin/my-knife-my-life
RUN mkdir -p /app/data && chown -R appuser:appuser /app

USER appuser
ENV SEEN_STORE_PATH=/app/data/seen_listings.json
ENTRYPOINT ["my-knife-my-life"]
CMD ["watch"]
