#!/bin/sh
# Builds the one-file graphical app (PyQt6 + the static engine), the same way WinZapGo is packaged.
# Needs: python3, pip install PyQt6 pyinstaller, and on the build machine the xcb-util libraries (libxcb-cursor0, libxcb-icccm4,
# libxcb-image0, libxcb-keysyms1, libxcb-render-util0, libxkbcommon-x11-0) so Qt's xcb plugin gets bundled.
# libxcb-cursor itself is taken from packaging/vendor. The one-file app is built by app/xpadzap-gui.spec.
# Run ./build-linux-static.sh first, with the same FEATURES setting (default: read-only).
set -eu
case ${FEATURES:-} in
  '') variant=readonly ;;
  flash) variant=flash ;;
  *) echo 'FEATURES must be empty (read-only) or flash' >&2; exit 2 ;;
esac
# one version number everywhere
APPV=$(sed -n 's/^APP_VERSION = "\(.*\)"/\1/p' app/main.py)
PROTOCOL=$(sed -n 's/^ENGINE_PROTOCOL = \([0-9][0-9]*\)$/\1/p' app/main.py)
CARGOV=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$APPV" ] && [ "$APPV" = "$CARGOV" ] || { echo "version mismatch: app/main.py $APPV, Cargo.toml $CARGOV"; exit 1; }
# Check and bundle the same private copy. Never leave a write-capable core next to app/main.py.
mkdir -p app/build app/dist
work=$(mktemp -d "$PWD/app/build/$variant.XXXXXX")
trap 'rm -rf "$work"' EXIT
core="$work/xpadzap-core"
cp "target/xpadzap-$variant" "$core"
python3 - "$core" "$variant" "$APPV" "$PROTOCOL" > "$work/engine.json" <<'PY'
import hashlib, json, pathlib, subprocess, sys
core, variant, version, protocol = sys.argv[1:]

def fields(pairs):
    info = dict(pairs)
    if len(info) != len(pairs):
        raise SystemExit('Duplicate engine capability field')
    return info

info = json.loads(subprocess.check_output([core, 'capabilities'], timeout=10), object_pairs_hook=fields)
if (info.get('flash_enabled') is not (variant == 'flash') or info.get('version') != version
        or type(info.get('protocol')) is not int or str(info['protocol']) != protocol):
    raise SystemExit(f'Expected a {variant} engine, version {version}, protocol {protocol}; got {info}')
info['sha256'] = hashlib.sha256(pathlib.Path(core).read_bytes()).hexdigest()
print(json.dumps(info, sort_keys=True))
PY
(
  cd app
  XPADZAP_BUNDLE_CORE="$core" python3 -m PyInstaller --noconfirm --workpath "$work/build" --distpath "$work/dist" xpadzap-gui.spec
)
./packaging/check-glibc-floor.sh "$work/dist/bundle-binaries.txt" 2.34 3.4.29
# Confirm the archive contains the exact engine whose capability was checked.
python3 - "$work" <<'PY'
import hashlib, json, pathlib, sys
from PyInstaller.archive.readers import CArchiveReader
work = pathlib.Path(sys.argv[1])
engine = CArchiveReader(str(work / 'dist/xpadzap-gui')).extract('xpadzap-core')
if hashlib.sha256(engine).hexdigest() != json.loads((work / 'engine.json').read_text())['sha256']:
    raise SystemExit('Bundled engine differs from the checked engine')
PY
out="app/dist/xpadzap-gui-$variant"
mv "$work/dist/bundle-binaries.txt" "app/dist/bundle-binaries-$variant.txt"
mv "$work/engine.json" "$out.engine.json"
mv "$work/dist/xpadzap-gui" "$out"
ls -l "$out" "$out.engine.json"
