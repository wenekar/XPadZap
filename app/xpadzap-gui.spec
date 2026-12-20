# -*- mode: python ; coding: utf-8 -*-
# One-file build of the XPadZap window.
#
# The goal is a file that starts on as many Linux systems as possible. Two rules make that work:
#  1. Libraries that every desktop already has (GTK, glib, the C++ runtime, X11, fontconfig, Mesa ...) are NOT bundled:
#     the copies on a build machine are newer than many users' systems and would raise the minimum glibc version.
#     PyInstaller found them through Qt's GTK theme plugin (libqgtk3.so), which is left out too.
#     Exception: libxkbcommon and libxkbcommon-x11 are bundled TOGETHER. The x11 part uses the other's internals, so a bundled
#     x11 part on top of a newer system libxkbcommon crashes (seen on the Steam Deck, TEST-21). Never split the pair.
#  2. What Qt's X11 plugin needs and many systems lack (the xcb-util libraries, libxcb-cursor) IS bundled.
#     libxcb-cursor comes from packaging/vendor (Debian 12 build, needs glibc 2.8) instead of the build machine's copy.
# packaging/check-glibc-floor.sh then proves the result (see build-gui.sh).
import os

HERE = os.path.abspath(SPECPATH)
VENDOR = os.path.join(HERE, '..', 'packaging', 'vendor')

HOST_LIBS = (
    'libqgtk3.so',
    'libgtk-3', 'libgdk-3', 'libgdk_pixbuf', 'libatk', 'libatspi', 'libcairo', 'libpango', 'libharfbuzz',
    'libglib-2.0', 'libgio-2.0', 'libgobject-2.0', 'libgmodule-2.0', 'libgthread-2.0',
    'libfontconfig', 'libfreetype', 'libstdc++', 'libgcc_s', 'libsystemd', 'libselinux', 'libdbus-1',
    'libmount', 'libblkid', 'libcap', 'libkrb5', 'libk5crypto', 'libgssapi_krb5', 'libcom_err', 'libkeyutils',
    'libgcrypt', 'libgpg-error',
    'libX11', 'libXext', 'libXrender', 'libXi.', 'libXrandr', 'libXfixes', 'libXcursor', 'libXcomposite',
    'libXdamage', 'libXinerama', 'libXau', 'libXdmcp',
    'libxcb.so', 'libwayland', 'libepoxy', 'libGL', 'libEGL', 'libdrm',
    'libexpat', 'libzstd', 'liblzma', 'liblz4', 'libbz2', 'libpcre2', 'libffi', 'libpng16', 'libjpeg', 'libpixman',
    'libfribidi', 'libthai', 'libdatrie', 'libgraphite2', 'libbsd', 'libmd', 'libbrotli',
)


def keep(entry):
    dest, src, _kind = entry
    name = os.path.basename(dest)
    if name == 'libqgtk3.so':
        return False
    if 'PyQt6/Qt6/' in dest.replace('\\', '/'):
        return True          # Qt itself, from the PyQt6 wheel (built for glibc 2.34)
    return not name.startswith(HOST_LIBS)


a = Analysis(
    ['main.py'],
    pathex=[],
    binaries=[(os.environ['XPADZAP_BUNDLE_CORE'], '.')],
    datas=[],
    hiddenimports=[],
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=['PyQt6.QtNetwork', 'PyQt6.QtSql', 'PyQt6.QtQml', 'PyQt6.QtQuick', 'PyQt6.QtPdf'],
    noarchive=False,
    optimize=0,
)

bins = [b for b in a.binaries if keep(b)]
# Libraries taken from packaging/vendor (old Debian builds) instead of the build machine's copies, which need a newer glibc.
# libxkbcommon and libxkbcommon-x11 are a pair and must both come from there (and both be bundled).
VENDORED = ('libxcb-cursor.so.0', 'libxkbcommon.so.0', 'libxkbcommon-x11.so.0')
names = {os.path.basename(d) for (d, s, t) in bins}
missing = [v for v in VENDORED if v not in names]
if missing:
    raise SystemExit('expected these in the bundle but they were not found: %s' % missing)
bins = [(d, os.path.join(VENDOR, os.path.basename(d)), t) if os.path.basename(d) in VENDORED else (d, s, t) for (d, s, t) in bins]
a.binaries = type(a.binaries)(bins)

# a list of exactly which files go into the app, for the glibc check
os.makedirs(DISTPATH, exist_ok=True)
with open(os.path.join(DISTPATH, 'bundle-binaries.txt'), 'w') as f:
    for (d, s, t) in a.binaries:
        f.write(f'{d}\t{s}\n')

pyz = PYZ(a.pure)

exe = EXE(
    pyz,
    a.scripts,
    a.binaries,
    a.datas,
    [],
    name='xpadzap-gui',
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    upx_exclude=[],
    runtime_tmpdir=None,
    console=True,
    disable_windowed_traceback=False,
    argv_emulation=False,
    target_arch=None,
    codesign_identity=None,
    entitlements_file=None,
)
