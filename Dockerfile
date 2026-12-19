# Multi-stage minimal Rust build + FFmpeg + Chromium runtime for scalable cloud deployment
FROM rust:1.86-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ffmpeg \
    ca-certificates \
    curl \
    chromium \
    nodejs \
    npm \
    && rm -rf /var/lib/apt/lists/*

ENV CHROME_PATH=/usr/bin/chromium
ENV PUPPETEER_EXECUTABLE_PATH=/usr/bin/chromium
ENV PD_FX_HOST=0.0.0.0
ENV PD_FX_PORT=3080

WORKDIR /app
COPY --from=builder /build/target/release/pd-fx /usr/local/bin/pd-fx

VOLUME ["/app/workspaces"]
EXPOSE 3080

CMD ["pd-fx", "serve"]
