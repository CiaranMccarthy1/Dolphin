#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
case "$(uname -m)" in
    x86_64) ;;
    *) echo "The Linux release currently targets x86_64." >&2; exit 1 ;;
esac
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target/package}"
destination="$root/target/dist"
desktop=io.github.CiaranMccarthy1.Dolphin.desktop
version=$(awk -F '"' '/^version = / { print $2; exit }' Cargo.toml)
appdir=$(mktemp -d)
trap 'rm -rf -- "$appdir"' EXIT

mkdir -p "$destination"
desktop-file-validate "packaging/$desktop"
cargo build --locked --release
cargo deb --no-build --locked --output "$destination/dolphin-sql_${version}_amd64.deb"

install -Dm755 "$CARGO_TARGET_DIR/release/dolphin" "$appdir/usr/bin/dolphin-sql"
strip --strip-unneeded "$appdir/usr/bin/dolphin-sql"
install -Dm644 LICENSE "$appdir/usr/share/doc/dolphin-sql/LICENSE"
install -Dm644 "packaging/$desktop" "$appdir/$desktop"
install -Dm644 packaging/dolphin-sql.png "$appdir/dolphin-sql.png"
ln -s dolphin-sql.png "$appdir/.DirIcon"
# AppRun uses a relative path to the executable inside the mounted image.
ln -s usr/bin/dolphin-sql "$appdir/AppRun"
ARCH=x86_64 VERSION="$version" /opt/appimagetool/AppRun \
    --runtime-file /opt/appimage-runtime "$appdir" "$destination/Dolphin-SQL-${version}-x86_64.AppImage"

cd "$destination"
sha256sum "dolphin-sql_${version}_amd64.deb" "Dolphin-SQL-${version}-x86_64.AppImage" > SHA256SUMS
