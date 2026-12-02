FROM rust:1-slim-bookworm AS builder

WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src && echo "fn main() {}" > src/main.rs && cargo build --release && rm -rf src

COPY src ./src
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim

WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/smartbedroom-backend /usr/local/bin/smartbedroom-backend

ENV PORT=8080
ENV DATABASE_URL=sqlite:///data/smartbedroom.db?mode=rwc
RUN mkdir -p /data

EXPOSE 8080
CMD ["smartbedroom-backend"]
