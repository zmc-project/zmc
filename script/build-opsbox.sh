#!/bin/bash
# Статична збірка zmc-opsbox і zmc-cmd під musl для кожної архітектури
# хоста (doc/SPEC-zmc.md §30 P-7.1; zmc-cmd — для скриптів на хості,
# DR-116):
#
#   script/build-opsbox.sh [--release] [x86_64|aarch64 ...]
#
# C-код залежностей компілює clang із заголовками musl (script/musl-sysroot.sh),
# лінкує rust-lld із crt і libc.a, які Rust приносить сам: крос-тулчейн не
# потрібен. Результат — target/<ціль>/<профіль>/{zmc-opsbox,zmc-cmd}.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
PROFILE=debug
ARGS=()
# Бінарники для хостів — без налагоджувальної інформації (SPEC P-4.4a, DR-441,
# DR-531): їх копіює на хост кожна нова збірка, а з нею вони в рази більші.
export CARGO_PROFILE_DEV_DEBUG=false CARGO_PROFILE_DEV_STRIP=symbols
export CARGO_PROFILE_RELEASE_DEBUG=false CARGO_PROFILE_RELEASE_STRIP=symbols
if [[ "${1:-}" == "--release" ]]; then
    PROFILE=release
    ARGS+=(--release)
    shift
fi
ARCHES=("$@")
[[ ${#ARCHES[@]} -eq 0 ]] && ARCHES=(x86_64 aarch64)
# Прапорці C машини збирання тут чужі: dpkg-buildpackage виставляє hardening
# для x86 (-fcf-protection), і clang під aarch64 на ньому падає. Цілі musl
# отримують свої прапорці нижче, в CFLAGS_<ціль>.
unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS
SYSROOT=$("$ROOT/script/musl-sysroot.sh")
LLD="$(dirname "$(rustc --print target-libdir)")/bin/rust-lld"
for arch in "${ARCHES[@]}"; do
    target="$arch-unknown-linux-musl"
    var=${target//-/_}
    VAR=${var^^}
    export "CC_$var=clang"
    export "CFLAGS_$var=--target=$arch-linux-musl --sysroot=$SYSROOT/$arch"
    export "CARGO_TARGET_${VAR}_LINKER=$LLD"
    export "CARGO_TARGET_${VAR}_RUSTFLAGS=-C linker-flavor=ld.lld -C link-self-contained=yes -C symbol-mangling-version=v0 --cfg tokio_unstable"
    cargo build --offline --locked "${ARGS[@]}" -p zmc_opsbox -p zmc_cmd --target "$target"
    echo "$ROOT/target/$target/$PROFILE/zmc-opsbox"
done
