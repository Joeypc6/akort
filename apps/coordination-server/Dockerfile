FROM rust:1.100.1-bookworm AS build
WORKDIR /app

# Build dependencies against stub sources first so they stay cached until the manifests change.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo '' > src/lib.rs \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
RUN touch src/lib.rs src/main.rs && cargo build --release --locked

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /app/target/release/coordination-server /usr/local/bin/coordination-server
USER 65532:65532
ENV COORD_BIND=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/coordination-server"]
