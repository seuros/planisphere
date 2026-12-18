# planisphere: multi-stage build on Debian trixie (same base as postgis-with-extensions).
FROM rust:1.100-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY assets ./assets
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && cp target/release/planisphere /usr/local/bin/planisphere

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home planisphere
COPY --from=build /usr/local/bin/planisphere /usr/local/bin/planisphere
USER planisphere
EXPOSE 8080
ENV PLANISPHERE_CONFIG=/etc/planisphere/planisphere.toml
ENTRYPOINT ["planisphere"]
CMD ["serve"]
