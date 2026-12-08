FROM rust:1.79 AS builder
WORKDIR /app

# Declared inside the stage so build.rs sees them as environment variables
ARG CANISTER_META_NAME
ARG CANISTER_META_DESC
ARG CANISTER_META_EMAIL
ARG CANISTER_META_COPYRIGHT
ARG CANISTER_API_ENDPOINT

ADD . .
RUN cargo build --release -p api

FROM gcr.io/distroless/cc-debian12
COPY --from=builder /app/target/release/api /
CMD ["./api"]

EXPOSE 3000
