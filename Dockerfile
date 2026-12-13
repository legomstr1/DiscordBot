FROM rust:1.91-bookworm AS build
WORKDIR /app
COPY . .
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /app/target/release/discord-bot /usr/local/bin/discord-bot
ENV DATA_DIR=/data
USER 1000
CMD ["discord-bot"]
