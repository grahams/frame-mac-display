#!/usr/bin/env python3
"""Add (or update) Frame Display as a non-Steam game in the Steam library, with artwork.

    python3 steam_shortcut.py USERDATA_CONFIG_DIR EXE ART_DIR ICON [--remove]

USERDATA_CONFIG_DIR is ~/.local/share/Steam/userdata/<id>/config. Steam must NOT be running:
it rewrites shortcuts.vdf when it exits. ART_DIR holds capsule/wide/hero/logo.png from
packaging/icon/make_steam_art.py; they are copied into config/grid under the shortcut's id.
"""

import binascii
import shutil
import struct
import sys
from pathlib import Path

NAME = "Frame Display"


# --- binary VDF (shortcuts.vdf) -------------------------------------------------------------
def read_vdf(b, i=0):
    out = {}
    while True:
        t = b[i]
        i += 1
        if t == 0x08:
            return out, i
        end = b.index(b"\0", i)
        key = b[i:end].decode("utf-8", "replace")
        i = end + 1
        if t == 0x00:
            out[key], i = read_vdf(b, i)
        elif t == 0x01:
            end = b.index(b"\0", i)
            out[key] = b[i:end].decode("utf-8", "replace")
            i = end + 1
        elif t == 0x02:
            out[key] = struct.unpack_from("<i", b, i)[0]
            i += 4
        else:
            raise ValueError(f"unknown VDF type {t:#x} at {i}")


def write_vdf(d):
    out = bytearray()
    for k, v in d.items():
        kb = k.encode() + b"\0"
        if isinstance(v, dict):
            out += b"\x00" + kb + write_vdf(v)
        elif isinstance(v, int):
            out += b"\x02" + kb + struct.pack("<i", v)
        else:
            out += b"\x01" + kb + str(v).encode() + b"\0"
    return bytes(out) + b"\x08"


def shortcut_id(exe_quoted, name):
    """Steam's id for a non-Steam game: CRC32 of exe + name with the top bit set."""
    return (binascii.crc32((exe_quoted + name).encode()) & 0xFFFFFFFF) | 0x80000000


def main():
    cfg, exe, art, icon = (Path(a) for a in sys.argv[1:5])
    remove = "--remove" in sys.argv
    path = cfg / "shortcuts.vdf"
    data = {"shortcuts": {}}
    if path.exists():
        data, _ = read_vdf(path.read_bytes())
    entries = [v for v in data.get("shortcuts", {}).values() if v.get("AppName", v.get("appname")) != NAME]

    exe_q = f'"{exe}"'
    sid = shortcut_id(exe_q, NAME)
    grid = cfg / "grid"
    if not remove:
        entries.append({
            "appid": struct.unpack("<i", struct.pack("<I", sid))[0],
            "AppName": NAME,
            "Exe": exe_q,
            "StartDir": f'"{exe.parent}/"',
            "icon": str(icon),
            "ShortcutPath": "",
            # `launch` opens the screens, or closes them if they are open (like the dashboard entry)
            "LaunchOptions": "launch",
            "IsHidden": 0,
            "AllowDesktopConfig": 1,
            "AllowOverlay": 1,
            "OpenVR": 0,
            "Devkit": 0,
            "DevkitGameID": "",
            "DevkitOverrideAppID": 0,
            "LastPlayTime": 0,
            "FlatpakAppID": "",
            "tags": {},
        })
        grid.mkdir(exist_ok=True)
        for src, dst in [("capsule", f"{sid}p"), ("wide", f"{sid}"), ("hero", f"{sid}_hero"), ("logo", f"{sid}_logo")]:
            shutil.copyfile(art / f"{src}.png", grid / f"{dst}.png")
        shutil.copyfile(icon, grid / f"{sid}_icon.png")
    else:
        for f in grid.glob(f"{sid}*"):
            f.unlink()
    data["shortcuts"] = {str(i): e for i, e in enumerate(entries)}
    tmp = path.with_suffix(".vdf.tmp")
    tmp.write_bytes(write_vdf(data))  # root map: ends in 08 08 like Steam's own file
    # check it reads back before replacing
    back, _ = read_vdf(tmp.read_bytes())
    assert len(back["shortcuts"]) == len(entries)
    tmp.replace(path)
    print(f"{'removed' if remove else 'added'} \"{NAME}\" (shortcut id {sid}); {len(entries)} non-Steam entries")


if __name__ == "__main__":
    main()
