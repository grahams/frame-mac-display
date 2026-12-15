#!/bin/bash
# Give Frame Display's camera helper the permission it needs to borrow the Arcturus colour
# cameras' pictures from SteamVR, for window zones. It asks for your password (sudo).
#
#   camera-permission.sh            give it (again after the helper changes: install.sh says so)
#   camera-permission.sh --remove   take it back
#   camera-permission.sh --status
#
# The helper, frame-display-camgrab, reads the buffers SteamVR's XRService fills for Room View
# and the kernel's note of which one is new. That takes three capabilities: CAP_SYS_PTRACE
# (pidfd_getfd of XRService's buffers), CAP_PERFMON (the v4l2_dqbuf tracepoint) and
# CAP_DAC_READ_SEARCH (the tracepoint's format file). They are set on that one file, in your
# home folder; nothing outside it changes. The helper gives them up as soon as it has the
# buffers, and the kernel takes them off the file if it is ever rewritten.
set -euo pipefail
helper="$HOME/.local/share/frame-mac-display/bin/frame-display-camgrab"
caps='cap_sys_ptrace,cap_perfmon,cap_dac_read_search=ep'

has_caps() { getcap "$helper" 2>/dev/null | grep -q cap_sys_ptrace; }
plain_file() {
    # setcap follows links: a link there would hand the permission to whatever it points at
    [[ -f $helper && ! -L $helper && $(stat -c %u "$helper") == "$(id -u)" ]]
}

case ${1:-give} in
give)
    plain_file || { echo "No camera helper at $helper: install Frame Display first (install.sh)."; exit 1; }
    if has_caps; then
        echo "The camera helper already has its permission."
        exit 0
    fi
    echo "Giving $helper its camera permission (sudo asks for your password)."
    sudo setcap "$caps" "$helper"
    getcap "$helper"
    echo "Done. Window zones can show the colour cameras now."
    ;;
--remove)
    if has_caps; then
        sudo setcap -r "$helper"
    fi
    echo "The camera helper has no permission."
    ;;
--status)
    if has_caps; then echo "The camera helper has its permission."; else echo "The camera helper has no permission."; fi
    ;;
*)
    echo "usage: $0 [--remove|--status]" >&2
    exit 2
    ;;
esac
