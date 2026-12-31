FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY migrations ./migrations
COPY src ./src
COPY why/contracts/ingest/*.schema.json ./why/contracts/ingest/
# The release version, which the release workflow passes; other builds have none.
ARG LEDGER_VERSION
RUN cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /src/target/release/ledger /usr/local/bin/ledger
# The user nonroot of the base image. Kubernetes checks runAsNonRoot only against a number.
USER 65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/ledger"]
