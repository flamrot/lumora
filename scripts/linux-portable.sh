#!/bin/sh
# Builds Linux x86_64 binaries that run on any distro with glibc 2.31 or newer
# (Debian 11, Ubuntu 20.04, Fedora 32, SteamOS 3, Bazzite, ...). A binary built
# on a new distro needs that distro's glibc, so build inside Debian 11 instead.
# Needs Docker. Works on x86_64 and ARM hosts (ARM cross-compiles, no emulation).
#   scripts/linux-portable.sh      -> target/linux-portable/lumora-linux-x86_64.tar.gz
set -eu
cd "$(dirname "$0")/.."

OUT=target/linux-portable
mkdir -p "$OUT"

docker run --rm \
  -v "$PWD":/src -w /src \
  -v lumora-linux-cargo:/root/.cargo/registry \
  -v lumora-linux-rustup:/root/.rustup \
  -e RUSTUP_TOOLCHAIN=stable \
  -e CARGO_TARGET_DIR=/src/target/linux-portable/build \
  debian:bullseye sh -eu -c '
    # Debian 11 is out of support; its packages now live on archive.debian.org.
    printf "%s\n" "deb http://archive.debian.org/debian bullseye main" \
      "deb http://archive.debian.org/debian bullseye-updates main" \
      "deb http://archive.debian.org/debian-security bullseye-security main" > /etc/apt/sources.list
    rm -f /etc/apt/sources.list.d/*
    apt-get -o Acquire::Check-Valid-Until=false update -qq
    if [ "$(uname -m)" = x86_64 ]; then
      apt-get install -y -qq curl ca-certificates gcc libc6-dev pkg-config >/dev/null
    else
      apt-get install -y -qq curl ca-certificates gcc gcc-x86-64-linux-gnu libc6-dev-amd64-cross pkg-config >/dev/null
      export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
    fi
    [ -x /root/.cargo/bin/rustup ] || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none >/dev/null
    . /root/.cargo/env
    rustup toolchain install stable --profile minimal --target x86_64-unknown-linux-gnu >/dev/null
    cargo build --release --locked --target x86_64-unknown-linux-gnu
  '

B=$OUT/build/x86_64-unknown-linux-gnu/release
rm -rf "$OUT/lumora" && mkdir -p "$OUT/lumora"
cp "$B/lumora" "$B/lumora-cli" "$OUT/lumora/"
tar -C "$OUT" -czf "$OUT/lumora-linux-x86_64.tar.gz" lumora
echo "Built $OUT/lumora-linux-x86_64.tar.gz"
