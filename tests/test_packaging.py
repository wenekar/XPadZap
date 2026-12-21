"""Device-free release checks with fake build tools and fake engines, not a GUI build."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[1]


class Packaging(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for directory in ('app', 'packaging', 'tools/PyInstaller/archive', 'target'):
            (self.root / directory).mkdir(parents=True)
        shutil.copy(ROOT / 'app/xpadzap-gui.spec', self.root / 'app')
        (self.root / 'app/main.py').write_text('APP_VERSION = "1.2.3"\nENGINE_PROTOCOL = 2\n')
        (self.root / 'Cargo.toml').write_text('version = "1.2.3"\n')
        self.script('packaging/check-glibc-floor.sh', '#!/bin/sh\ntest -s "$1"')
        self.script('tools/rustup', '#!/bin/sh\nexit 0')
        self.script('tools/cargo', '''
            #!/usr/bin/env python3
            import pathlib, shutil, sys
            args = sys.argv[1:]
            assert '--no-default-features' in args
            variant = args[args.index('--features') + 1] if '--features' in args else 'readonly'
            dest = pathlib.Path(args[args.index('--target-dir') + 1]) / 'x86_64-unknown-linux-musl/release'
            dest.mkdir(parents=True, exist_ok=True)
            shutil.copy('tools/' + variant, dest / 'xpadzap')
        ''')
        for variant in ('readonly', 'flash'):
            self.engine('tools/' + variant, variant == 'flash')
        # Exercise the real spec's selection of binaries and output location with a minimal archive.
        self.script('tools/PyInstaller/__init__.py', '')
        self.script('tools/PyInstaller/__main__.py', '''
            import os, pathlib, runpy, sys, types
            pathlib.Path('../bundler-called').touch()
            dist = pathlib.Path(sys.argv[sys.argv.index('--distpath') + 1])
            def analysis(*args, binaries, **kwargs):
                bins = [(pathlib.Path(src).name, src, 'BINARY') for src, _ in binaries]
                for lib in ('libxcb-cursor.so.0', 'libxkbcommon.so.0', 'libxkbcommon-x11.so.0'):
                    bins.append((lib, lib, 'BINARY'))
                return types.SimpleNamespace(pure=[], scripts=[], binaries=bins, datas=[])
            def exe(pyz, scripts, bins, *args, name, **kwargs):
                core, = [src for dest, src, _ in bins if dest == 'xpadzap-core']
                content = pathlib.Path(core).read_bytes()
                (dist / name).write_bytes(content + os.environ.get('CORRUPT', '').encode())
            runpy.run_path(sys.argv[-1], init_globals=dict(SPECPATH='.', DISTPATH=dist,
                           Analysis=analysis, EXE=exe, PYZ=lambda pure: None))
        ''')
        self.script('tools/PyInstaller/archive/readers.py', '''
            from pathlib import Path
            class CArchiveReader:
                def __init__(self, file): self.file = Path(file)
                def extract(self, name):
                    assert name == 'xpadzap-core'
                    return self.file.read_bytes()
        ''')

    def script(self, name, content):
        path = self.root / name
        path.write_text(textwrap.dedent(content).lstrip())
        path.chmod(0o755)

    def engine(self, name, enabled, version='1.2.3'):
        self.capabilities(name, json.dumps({'flash_enabled': enabled, 'version': version, 'protocol': 2}))

    def capabilities(self, name, info):
        self.script(name, f'''#!/bin/sh
[ "$*" = capabilities ] || exit 3
echo '{info}'
''')

    def build(self, script, features='', **extra):
        tools = str(self.root / 'tools')
        env = dict(PATH=tools + ':/usr/bin', PYTHONPATH=tools, HOME=str(self.root), FEATURES=features, **extra)
        return subprocess.run(['sh', ROOT / script], cwd=self.root, env=env, capture_output=True, text=True, timeout=15)

    def test_builds_keep_both_engines_and_bundle_identities_separate(self):
        for features in ('flash', ''):
            for script in ('build-linux-static.sh', 'build-gui.sh'):
                result = self.build(script, features)
                self.assertEqual(result.returncode, 0, result.stderr)
        for variant in ('readonly', 'flash'):
            expected = (self.root / 'tools' / variant).read_bytes()
            self.assertEqual((self.root / 'target' / f'xpadzap-{variant}').read_bytes(), expected)
            gui = self.root / 'app/dist' / f'xpadzap-gui-{variant}'
            self.assertEqual(gui.read_bytes(), expected)
            info = json.loads(gui.with_suffix('.engine.json').read_text())
            self.assertIs(info['flash_enabled'], variant == 'flash')
            self.assertEqual(info['version'], '1.2.3')
            self.assertIs(type(info['protocol']), int)
            self.assertEqual(info['protocol'], 2)
            self.assertEqual(info['sha256'], hashlib.sha256(expected).hexdigest())
        self.assertFalse((self.root / 'app/xpadzap-core').exists())

    def test_unknown_feature_selection_is_not_a_build_variant(self):
        for script in ('build-linux-static.sh', 'build-gui.sh'):
            result = self.build(script, 'flash,other')
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn('FEATURES must be empty', result.stderr)

    def test_wrong_capability_or_version_stops_before_bundling(self):
        for features, enabled in [('', True), ('flash', False), ('', 0)]:
            self.engine('target/xpadzap-' + (features or 'readonly'), enabled)
            self.assertNotEqual(self.build('build-gui.sh', features).returncode, 0)
        self.engine('target/xpadzap-readonly', False, '1.2.2')
        self.assertNotEqual(self.build('build-gui.sh').returncode, 0)
        self.assertFalse((self.root / 'bundler-called').exists())

    def test_legacy_and_invalid_protocols_stop_before_bundling(self):
        for features in ('', 'flash'):
            variant = features or 'readonly'
            legacy = json.dumps({'flash_enabled': bool(features), 'version': '1.2.3'})
            for value in (None, 'null', 'true', 'false', '2.0', '"2"', '0', '1', '3', '0,"protocol":2'):
                with self.subTest(variant=variant, protocol=value):
                    info = legacy if value is None else legacy[:-1] + ',"protocol":' + value + '}'
                    self.capabilities('target/xpadzap-' + variant, info)
                    self.assertNotEqual(self.build('build-gui.sh', features).returncode, 0)
            self.assertFalse((self.root / f'app/dist/xpadzap-gui-{variant}.engine.json').exists())
        self.assertFalse((self.root / 'bundler-called').exists())

    def test_engine_protocol_must_match_the_gui(self):
        self.engine('target/xpadzap-readonly', False)
        (self.root / 'app/main.py').write_text('APP_VERSION = "1.2.3"\nENGINE_PROTOCOL = 3\n')
        self.assertNotEqual(self.build('build-gui.sh').returncode, 0)
        self.assertFalse((self.root / 'bundler-called').exists())

    def test_changed_bundled_engine_is_not_released(self):
        self.engine('target/xpadzap-readonly', False)
        result = self.build('build-gui.sh', CORRUPT='changed')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('Bundled engine differs', result.stderr)
        self.assertFalse((self.root / 'app/dist/xpadzap-gui-readonly').exists())


if __name__ == '__main__':
    unittest.main()
