#!/usr/bin/env bash
# Завантажує сирці всіх залежностей у vendor/. Збірка бере їх лише звідти — без
# мережі й без ~/.cargo (.cargo/config.toml):
#   - Zed — цілим репозиторієм на прибитому коміті у vendor/.git-sources/zed і
#     підключається [patch] за шляхом: його крейти посилаються на файли
#     репозиторію відносними шляхами (`../../zed/RELEASE_CHANNEL`, `../../assets`)
#     і пласко не збираються. Каталог із крапкою cargo у vendor/ пропускає.
#   - емулятор термінала: `alacritty_terminal` (форк Zed, коміт з кореневого
#     Cargo.toml) і `vte` (тег) — так само репозиторіями у vendor/.git-sources/
#     з нашими латками patches/alacritty/, patches/vte/ і [patch] за шляхом
#     (bigjob terminal, TM-5.3).
#   - решта (crates.io і інші git-залежності) — пласко, `cargo vendor`.
#   - сирці musl (заголовки статичного Opsbox) — архівом у vendor/.musl/.
# Запускати після зміни Cargo.lock чи прибитого коміту Zed (тоді ще й оновити
# коміт у Cargo.toml, `[source]` і `[patch]` .cargo/config.toml і ZED_REV нижче).
# Кеш завантаження — тимчасовий, у target/, щоб нічого не лишалося в ~/.cargo.
# Старий vendor/ лежить у .vendor.old, поки новий не готовий: невдале
# завантаження повертає його, і офлайн-збірка лишається.
set -euo pipefail
cd "$(dirname "$0")/.."
ZED_REPO=https://github.com/zed-industries/zed
ZED_REV=c982733897f7f8dcde4a69938bd62e35f445a756
ALACRITTY_REPO=https://github.com/zed-industries/alacritty
ALACRITTY_REV=$(sed -n 's/^alacritty_terminal = {.*rev = "\([0-9a-f]*\)".*/\1/p' Cargo.toml)
VTE_REPO=https://github.com/alacritty/vte
VTE_TAG=v0.15.0
home="$PWD/target/cargo-home"
rm -rf "$home" .vendor.old
[ -d vendor ] && mv vendor .vendor.old
restore() {
    if [ -d .vendor.old ]; then
        rm -rf vendor
        mv .vendor.old vendor
        echo "завантаження не вдалося — повернуто попередній vendor/" >&2
    fi
}
trap restore EXIT
mkdir -p "$home" vendor/.git-sources/zed
zed=vendor/.git-sources/zed
git -C "$zed" init -q
git -C "$zed" remote add origin "$ZED_REPO"
git -C "$zed" fetch -q --depth 1 origin "$ZED_REV"
git -C "$zed" checkout -q FETCH_HEAD
# Наші латки (patches/<крейт>/*.patch) — мінімальні гачки, логіка в наших
# сирцях. Не лягла — скрипт падає: латку треба оновити під новий коміт.
apply_patches() {
    local dir=$1 patch
    for patch in "$2"/*.patch; do
        [ -e "$patch" ] || continue
        git -C "$dir" apply --verbose "$PWD/$patch"
    done
}
apply_patches "$zed" patches/zed
# Репозиторій на коміті чи тегу з латками: каталог, адреса, посилання, латки.
checkout() {
    local dir=vendor/.git-sources/$1
    mkdir -p "$dir"
    git -C "$dir" init -q
    git -C "$dir" remote add origin "$2"
    git -C "$dir" fetch -q --depth 1 origin "$3"
    git -C "$dir" checkout -q FETCH_HEAD
    apply_patches "$dir" "$4"
}
[ -n "$ALACRITTY_REV" ] || { echo "у Cargo.toml нема коміту alacritty_terminal" >&2; exit 1; }
checkout alacritty "$ALACRITTY_REPO" "$ALACRITTY_REV" patches/alacritty
checkout vte "$VTE_REPO" "refs/tags/$VTE_TAG" patches/vte
# `cargo vendor` типово ігнорує [source] з .cargo/config.toml, тож качає з мережі;
# --no-delete — не стерти щойно покладений checkout Zed.
CARGO_HOME="$home" cargo vendor --locked --no-delete vendor > target/vendor-sources.toml
rm -rf "$home"
# Сирці musl для заголовків статичного Opsbox (script/musl-sysroot.sh).
# Каталог із крапкою — cargo його не бачить.
script/musl-sysroot.sh --fetch
rm -rf .vendor.old
echo "vendor/ — $(ls vendor | wc -l) крейтів, Zed $(git -C "$zed" log -1 --format=%h), alacritty $(git -C vendor/.git-sources/alacritty log -1 --format=%h), vte $VTE_TAG"
