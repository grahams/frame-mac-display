#!/bin/sh
# Build frame-display-camgrab, Frame Display's camera helper (main.c), into ../../target/camgrab/.
# It's small and rarely changes, because a rebuild loses the permission it needs (see
# packaging/frame/camera-permission.sh); install.sh replaces the installed copy only when it differs.
set -e
cd "$(dirname "$0")"
out=../../target/camgrab
mkdir -p "$out"
${CC:-cc} -std=gnu11 -O2 -Wall -Wextra -Wno-unused-parameter -Wno-sign-compare \
    -D_FORTIFY_SOURCE=2 -fstack-protector-strong -fPIE -pie -Wl,-z,relro,-z,now \
    -o "$out/frame-display-camgrab" main.c vendor/xrcams.c vendor/tp.c
echo "$out/frame-display-camgrab"
