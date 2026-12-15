# Build stage: compiles a static musl binary with the pinned toolchain.
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p rustgraphile

# Runtime stage: the binary and nothing else.
FROM alpine:3
COPY --from=build /src/target/release/rustgraphile /usr/local/bin/rustgraphile
# Listen on all interfaces so the port is reachable from outside the container.
ENV HOST=0.0.0.0 PORT=5678
EXPOSE 5678
USER nobody
ENTRYPOINT ["rustgraphile"]
