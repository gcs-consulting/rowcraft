#!/bin/sh
# Build the Windows installer (dist/Rowcraft-Setup-<version>.exe) from macOS or Linux.
# Needs: rustup target add x86_64-pc-windows-gnu; MinGW-w64 and NSIS
# (on macOS: brew install mingw-w64 nsis).
set -e
cd "$(dirname "$0")/../.."
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
cargo build --release --target x86_64-pc-windows-gnu
mkdir -p dist
# makensis 3.x on macOS aborts (std::bad_alloc) without a UTF-8 locale.
LC_ALL=en_US.UTF-8 LANG=en_US.UTF-8 makensis -V2 \
  -DVERSION="$VERSION" \
  -DEXE="$PWD/target/x86_64-pc-windows-gnu/release/rowcraft.exe" \
  -DOUTFILE="$PWD/dist/Rowcraft-Setup-$VERSION.exe" \
  installer/windows/rowcraft.nsi
echo "Built dist/Rowcraft-Setup-$VERSION.exe"
