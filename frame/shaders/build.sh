#!/bin/sh
set -e
cd "$(dirname "$0")"
for s in *.vert *.frag; do glslc -O "$s" -o "$s.spv"; done
