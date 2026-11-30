#!/bin/bash
# Заголовки musl для статичної збірки zmc-opsbox (SPEC pult-opsbox P-7.1).
#
# C-код залежностей Opsbox (aws-lc-sys у russh, libsqlite3-sys у sqlez) під
# musl компілюється clang'ом, а clang'у для чужої архітектури потрібні
# заголовки libc цієї архітектури. Досить самих заголовків musl: crt-об'єкти й
# libc.a для лінкування Rust приносить сам (self-contained). Скрипт бере архів
# сирців musl з vendor/.musl/ (туди його кладе script/fetch-deps.sh — викликом
# `musl-sysroot.sh --fetch`, єдиним кроком із мережею), звіряє контрольну суму
# й ставить заголовки в target/musl-sysroot/<arch>/include. Збірка мережі не
# потребує.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=1.2.5
SHA256=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
OUT="$ROOT/target/musl-sysroot"
SRC="$ROOT/target/musl-src"
TARBALL="$ROOT/vendor/.musl/musl-$VERSION.tar.gz"
if [[ "${1:-}" == --fetch ]]; then
    mkdir -p "$(dirname "$TARBALL")"
    curl -fsSL "https://musl.libc.org/releases/musl-$VERSION.tar.gz" -o "$TARBALL.part"
    echo "$SHA256  $TARBALL.part" | sha256sum -c --quiet
    mv "$TARBALL.part" "$TARBALL"
    exit 0
fi
if [[ ! -f "$TARBALL" ]]; then
    echo "нема $TARBALL: спершу script/fetch-deps.sh" >&2
    exit 1
fi
mkdir -p "$SRC" "$OUT"
echo "$SHA256  $TARBALL" | sha256sum -c --quiet
rm -rf "$SRC/musl-$VERSION"
tar -xzf "$TARBALL" -C "$SRC"
for arch in x86_64 aarch64; do
    [[ -f "$OUT/$arch/include/stdlib.h" ]] && continue
    make -s -C "$SRC/musl-$VERSION" ARCH="$arch" prefix="$OUT/$arch" install-headers
done
echo "$OUT"
