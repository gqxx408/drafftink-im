# 校本 IM 服务端容器：WSS + Protobuf + 内嵌网页控制台。
# 只编译 im-server，不带上 Tauri 桌面端与前端构建链。

ARG RUST_IMAGE=rust:1.99-slim-bookworm
ARG RUNTIME_IMAGE=debian:bookworm-slim

# 使用随仓库携带的 CA bundle，避免构建阶段依赖 apt 或在线证书安装。
FROM ${RUST_IMAGE} AS builder
COPY deploy/ca-bundle.crt /etc/ssl/certs/ca-certificates.crt
ENV CARGO_HTTP_CAINFO=/etc/ssl/certs/ca-certificates.crt
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
ENV CURL_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt
ENV CARGO_NET_RETRY=10
ENV CARGO_HTTP_MULTIPLEXING=false
WORKDIR /app

# workspace 会解析全部成员清单，因此保留 desktop-tauri 的清单与源码入口，
# 但不参与编译；.dockerignore 已排除它的构建产物与前端节点依赖。
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY apps/desktop-tauri ./apps/desktop-tauri
# Cargo.toml 用 path = "../drafftink-contracts"，从 /app 解析为 /drafftink-contracts。
# CI/本地构建前需把契约仓库放到 context 的 .ci-contracts/（见 ci.yml）。
COPY .ci-contracts /drafftink-contracts

RUN cargo build --release -p im-server --locked

FROM ${RUNTIME_IMAGE}
COPY deploy/ca-bundle.crt /etc/ssl/certs/ca-certificates.crt
RUN groupadd --system im \
    && useradd --system --gid im im

COPY --from=builder /app/target/release/im-server /usr/local/bin/im-server

USER im
ENV IM_SERVER_ADDR=0.0.0.0:9443
EXPOSE 9443 9444

ENTRYPOINT ["im-server"]
