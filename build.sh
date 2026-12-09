#!/bin/sh
# Compile les exécutables Linux et Windows depuis Linux, dans dist/.
#
# Prérequis (une seule fois) :
#   - Rust (rustup) et la cible Windows :  rustup target add x86_64-pc-windows-gnu
#   - cargo-zigbuild :                      cargo install --locked cargo-zigbuild
#   - zig (sans droits root) :              python3 -m venv .venv && .venv/bin/pip install ziglang
# La version macOS se compile sur un Mac (voir build-macos.sh) ou via GitHub
# Actions (.github/workflows/build.yml).
set -eu
cd "$(dirname "$0")"

# zig installé par pip dans le venv du projet (.venv), s'il existe
if [ -f .venv/bin/activate ]; then
    . .venv/bin/activate
fi

# Linux : on vise glibc 2.28 (Debian 10, Ubuntu 20.04 et plus récents) pour
# que le binaire tourne aussi sur des distributions anciennes.
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.28
cargo zigbuild --release --target x86_64-pc-windows-gnu

mkdir -p dist
cp target/x86_64-unknown-linux-gnu/release/external-backup dist/sauvegarde-linux
cp target/x86_64-pc-windows-gnu/release/external-backup.exe dist/sauvegarde-windows.exe
ls -la dist
