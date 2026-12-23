# Source this before cross-compiling the Android library.
N=${ANDROID_NDK_HOME:-$(ls -d ${ANDROID_HOME:-$HOME/Android/Sdk}/ndk/* | tail -1)}
export ANDROID_NDK_ROOT=$N
B=$N/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$B/aarch64-linux-android29-clang CXX_aarch64_linux_android=$B/aarch64-linux-android29-clang++
export AR_aarch64_linux_android=$B/llvm-ar CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$B/aarch64-linux-android29-clang
