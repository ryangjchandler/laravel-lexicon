# The Lexicon server. Build it from the repository root, which holds the Cargo workspace:
#
#     docker build -f server/Dockerfile -t lexicon-server .

FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p lexicon-server \
    && cp target/release/lexicon-server /usr/local/bin/lexicon-server

FROM debian:bookworm-slim
# S3's HTTPS needs the system's certificates.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /data --no-create-home lexicon \
    && mkdir /data \
    && chown lexicon /data
COPY --from=build /usr/local/bin/lexicon-server /usr/local/bin/lexicon-server
USER lexicon
WORKDIR /data
# Without LEXICON_STORAGE, indexes live in /data, which a deploy loses unless it's a volume. Set
# LEXICON_STORAGE=s3://bucket/prefix in production.
ENV LEXICON_STORAGE=file:///data/indexes \
    PORT=7700
EXPOSE 7700
ENTRYPOINT ["/usr/local/bin/lexicon-server"]
