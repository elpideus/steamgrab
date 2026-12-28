#!/bin/sh
# Builds the programs to share, on Linux: dist/steamgrab and dist/steamgrab.exe.
# The compiler notes the folders of the source files in a program. Those of this computer,
# and with them the user name, are replaced.
set -eu
cd "$(dirname "$0")/.."
flags="target.'cfg(all())'.rustflags=['--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo','--remap-path-prefix=$PWD=.','--remap-path-prefix=$HOME=~']"
mkdir -p dist
cargo build --release --config "$flags"
cp target/release/steamgrab dist/
cargo xwin build --release --target x86_64-pc-windows-msvc --config "$flags"
cp target/x86_64-pc-windows-msvc/release/steamgrab.exe dist/
ls -l dist
