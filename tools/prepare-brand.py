"""Export tracked sources to a new private build tree with authorized brand icons only."""
import argparse
import base64
import hashlib
from pathlib import Path
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1]
MARK = "editor-ui/studio-mark.png"
ICONS = (MARK, "editor/icons/icon.ico", "editor/icons/tray.png")


def prepare(archive, dest):
    dest = dest.resolve()
    if dest == ROOT or ROOT in dest.parents:
        raise ValueError("Use a new private directory outside the source checkout")
    with zipfile.ZipFile(archive) as z:
        art = {}
        for key in ICONS:
            member = "private-build-asset-overlay/" + key
            if z.namelist().count(member) != 1 or z.getinfo(member).file_size > 2097152:
                raise ValueError("Missing, duplicate or oversized icon: " + key)
            data = z.read(member)
            header = b"\x00\x00\x01\x00" if key.endswith(".ico") else b"\x89PNG\r\n\x1a\n"
            if not data.startswith(header):
                raise ValueError("Invalid icon: " + key)
            art[key] = data
    page = "editor-ui/index.html"
    old = base64.b64encode((ROOT / MARK).read_bytes())
    html = (ROOT / page).read_bytes()
    tag = rb'(<img class="brand-mark"[^>]*?src="data:image/png;base64,)' + re.escape(old)
    html, count = re.subn(tag, lambda match: match[1] + base64.b64encode(art[MARK]), html)
    if count != 1:
        raise ValueError("Embedded neutral brand mismatch")
    files = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0")
    dest.mkdir(parents=True, exist_ok=False)
    for name in filter(None, files):
        source = ROOT / name
        if not source.is_file() or ROOT not in source.resolve().parents:
            raise ValueError("Invalid source file: " + name)
        output = dest / name
        output.parent.mkdir(exist_ok=True, parents=True)
        data = html if name == page else art[name] if name in art else source.read_bytes()
        output.write_bytes(data)
    for name in ICONS:
        print(hashlib.sha256((dest / name).read_bytes()).hexdigest(), name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("dest", type=Path)
    args = parser.parse_args()
    prepare(args.archive, args.dest)
