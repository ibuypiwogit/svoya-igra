FROM rust:1-slim AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release

FROM debian:bookworm-slim
COPY --from=build /app/target/release/svoya-igra-rs /usr/local/bin/svoya-igra
ENV PORT=8080
EXPOSE 8080
CMD ["svoya-igra"]