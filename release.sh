#!/bin/bash
# Publishes a new version to everyone. Usage: ./release.sh VERSION "What changed"
# Needs the update signing key and the Android key; both exist only on the maintainer's computer.
set -euo pipefail
cd "$(dirname "$0")"
v=${1:?version} notes=${2:?notes}
key=${TWIN_MANAGER_KEY:-$HOME/.local/share/twin-manager-release/update.key}
files=(twin-manager-linux twin-manager-windows.exe twin-manager-android.apk twin-manager-server-android.apk)

[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "The version must look like 1.2.3"; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "Commit or remove your changes first"; exit 1; }
[ -f "$key" ] && [ -f android/release.keystore ] || { echo "A signing key is missing"; exit 1; }
! git rev-parse -q --verify "refs/tags/v$v" >/dev/null || { echo "v$v exists already"; exit 1; }

sed -i "0,/^version = .*/s//version = \"$v\"/" Cargo.toml
CARGO_TARGET_DIR=target/lin cargo test -p twin-core
./build.sh
[ "$(dist/twin-manager-linux --version)" = "$v" ]
python3 notices.py > dist/THIRD-PARTY.txt
CARGO_TARGET_DIR=target/lin cargo run -q -p twin-core --example release -- sign "$key" "$v" "$notes" dist "${files[@]}"

git add Cargo.toml Cargo.lock
git diff --cached --quiet || git commit -m "Version $v"
git tag "v$v"
git push origin HEAD "v$v"
# A draft first, so that nobody is offered a half uploaded version.
(cd dist && gh release create "v$v" --draft --verify-tag --title "Twin Manager $v" --notes "$notes" "${files[@]}" update.json update.sig THIRD-PARTY.txt)
gh release edit "v$v" --draft=false --latest
# What everyone now downloads must pass the check inside the apps.
sleep 5
CARGO_TARGET_DIR=target/lin cargo test -q -p twin-core --lib -- --ignored
