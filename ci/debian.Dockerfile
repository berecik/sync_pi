# Build environment for the Debian / Ubuntu tarballs.
#   docker build -f ci/debian.Dockerfile --build-arg BASE=debian:12 -t sync-pi-build:debian-12 ci
#   docker run --rm -u "$(id -u):$(id -g)" -v "$PWD":/src -w /src sync-pi-build:debian-12 \
#     ci/package.sh debian-x86_64 12 x86_64 -G Ninja
ARG BASE=debian:12
FROM ${BASE}
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      build-essential cmake ninja-build git curl ca-certificates \
      libwxgtk3.2-dev libgl-dev rapidjson-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rust CARGO_HOME=/opt/rust PATH=/opt/rust/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path && chmod -R a+rwX /opt/rust
