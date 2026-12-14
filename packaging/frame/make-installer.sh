#!/bin/bash
# Build the one-file Steam Frame installer: a short script with the release tarball after it.
#   make-installer.sh PACKAGE.tar.gz OUT.sh
# Users run:  bash Frame-Display-…-installer.sh   (it unpacks to a temp folder and runs install.sh)
set -euo pipefail
tarball="$1" out="$2"
top="$(set +o pipefail; tar tzf "$tarball" | head -1 | cut -d/ -f1)"
cat > "$out" <<HEAD
#!/bin/bash
# Frame Display installer for the Steam Frame. Run:  bash "\$0"
#   --uninstall [--purge]   remove it instead
set -euo pipefail
tmp="\$(mktemp -d)"
trap 'rm -rf "\$tmp"' EXIT
line=\$(awk '/^__PAYLOAD__\$/ { print NR + 1; exit }' "\$0")
tail -n +"\$line" "\$0" | tar xz -C "\$tmp"
bash "\$tmp/$top/packaging/frame/install.sh" "\$@"
exit \$?
__PAYLOAD__
HEAD
cat "$tarball" >> "$out"
chmod +x "$out"
