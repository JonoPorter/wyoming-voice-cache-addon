ARG BUILD_FROM=alpine:3.20
FROM rust:1.83-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /build
COPY Cargo.toml .
COPY src ./src
RUN cargo build --release

FROM $BUILD_FROM
COPY --from=builder /build/target/release/wyoming-voice-cache /usr/local/bin/
CMD ["/usr/local/bin/wyoming-voice-cache"]