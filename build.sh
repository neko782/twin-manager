#!/bin/bash
# Builds everything into dist/. Usage: ./build.sh [linux] [windows] [android]   (default: all)
set -euo pipefail
cd "$(dirname "$0")"
root=$PWD
mkdir -p dist target/tmp
export TMPDIR=$root/target/tmp   # the C code is large; /tmp is often a small RAM disk
# Keep this computer's folder names out of the released files.
hide=(--config "target.'cfg(all())'.rustflags=['--remap-path-prefix=$HOME=/build']")
for t in x86_64_unknown_linux_gnu x86_64_pc_windows_gnu aarch64_linux_android; do
    export "CFLAGS_$t=-ffile-prefix-map=$HOME=/build" "CXXFLAGS_$t=-ffile-prefix-map=$HOME=/build"
done
[ $# -gt 0 ] || set -- linux windows android

linux() {
    CARGO_TARGET_DIR=target/lin cargo build "${hide[@]}" --release -p twin-manager
    # Replaced, not overwritten: it may be running.
    cp --remove-destination target/lin/release/twin-manager dist/twin-manager-linux
}
windows() {
    CARGO_TARGET_DIR=target/win cargo build "${hide[@]}" --release --target x86_64-pc-windows-gnu -p twin-manager
    cp target/win/x86_64-pc-windows-gnu/release/twin-manager.exe dist/twin-manager-windows.exe
}
android() {
    . ./build-env.sh
    CARGO_TARGET_DIR=target/and cargo build "${hide[@]}" --release --target aarch64-linux-android -p twin-android -p twin-android-server
    mkdir -p android/{app,server}/src/main/jniLibs/arm64-v8a
    cp target/and/aarch64-linux-android/release/libtwin_android.so android/app/src/main/jniLibs/arm64-v8a/
    cp target/and/aarch64-linux-android/release/libtwin_android_server.so android/server/src/main/jniLibs/arm64-v8a/
    if [ ! -f android/release.keystore ]; then
        pw=$(head -c 24 /dev/urandom | base64 | tr -dc A-Za-z0-9)
        (umask 077; echo "password=$pw" > android/signing.properties)
        keytool -genkeypair -keystore android/release.keystore -alias twin -keyalg EC -groupname secp384r1 -validity 20000 \
            -dname "CN=Twin Manager" -storepass "$pw" -keypass "$pw"
    fi
    (cd android && ANDROID_HOME=${ANDROID_HOME:-$HOME/Android/Sdk} ./gradlew -q assembleRelease)
    cp android/app/build/outputs/apk/release/app-release.apk dist/twin-manager-android.apk
    cp android/server/build/outputs/apk/release/server-release.apk dist/twin-manager-server-android.apk
}
for t in "$@"; do "$t"; done
ls -lh dist
