ARG BUILD_FROM
FROM rust:1.83-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /build
COPY Cargo.toml .
COPY src ./src
RUN cargo build --release

FROM $BUILD_FROM
COPY --from=builder /build/target/release/wyoming-voice-cache /usr/local/bin/
CMD ["/usr/local/bin/wyoming-voice-cache"]