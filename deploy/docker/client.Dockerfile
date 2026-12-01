# 試験用の端末（Linux. デーモン stitid と CLI stiti）. TUN を使うので NET_ADMIN と /dev/net/tun が要る
FROM rust:1.95-slim-trixie AS build
WORKDIR /src
COPY client/ .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked -p stiti-daemon -p stiti-cli && \
    cp target/release/stitid target/release/stiti /usr/local/bin/

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates iproute2 iputils-ping && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/stitid /usr/local/bin/stiti /usr/local/bin/
# 試験なので平文の http・ws を許す（本番では使わない）
ENV STITI_ALLOW_HTTP=1
CMD ["stitid", "--state", "/var/lib/stiti/state.json"]
