# The Rust server. Build from the repository root:
#   docker build -f cyberfriend-server/Dockerfile .
#
# The console is compiled in a stage of its own, which keeps node out of the image.
FROM node:22-slim AS console
WORKDIR /console
COPY console/package.json console/package-lock.json ./
RUN npm ci
COPY console/ ./
RUN npm run build

FROM rust:1-slim-bookworm AS server
# aws-lc, the TLS and signature library, compiles C.
RUN apt-get update && apt-get install -y --no-install-recommends cmake make gcc g++ libc6-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY cyberfriend-server/ ./
# rust-toolchain.toml decides the version, whatever the base image has.
RUN cargo build --release --locked -p cyberfriend-server --bin cyberfriend
# Fail the build rather than the deployment.
RUN ./target/release/cyberfriend --version

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 app
WORKDIR /app
COPY --from=server /src/target/release/cyberfriend /usr/local/bin/cyberfriend
# The path ADMIN_CONSOLE_DIR names.
COPY --from=console /console/dist ./console
# No secrets are baked in; all configuration arrives as runtime environment.
USER app
ENTRYPOINT ["cyberfriend"]
CMD ["ingest"]
