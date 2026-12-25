FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY assets assets
COPY src src
RUN cargo build --release --locked

FROM node:24-bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends git python3 ca-certificates ripgrep procps \
    && rm -rf /var/lib/apt/lists/*
RUN npm install -g @anthropic-ai/claude-code @earendil-works/pi-coding-agent
COPY --from=build /src/target/release/pairfit /usr/local/bin/
RUN mkdir /out && chown node /out
USER node
WORKDIR /out
ENTRYPOINT ["pairfit"]
