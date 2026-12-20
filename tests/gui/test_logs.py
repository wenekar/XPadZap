"""GUI diagnostic files: real permissions and rotation in an isolated, temporary XDG directory."""
import io
import os
from contextlib import redirect_stderr
from pathlib import Path
import stat
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'app'))
import main
from PyQt6.QtWidgets import QApplication


def record_exception():
    captured = io.StringIO()
    try:
        raise RuntimeError('private-error-detail')
    except RuntimeError:
        with redirect_stderr(captured):
            main.log_exception(*sys.exc_info())
    assert 'private-error-detail' not in captured.getvalue()


def check_files(w):
    root = Path(main.xpadzap_data_dir())
    run, rotated, startup, errors = [root / name for name in ('xpadzap.log', 'xpadzap.log.1', 'startup.log', 'gui-error.txt')]
    main.start_run_log()
    main.write_startup_log(app)
    record_exception()
    w.log('Run summary')
    assert not rotated.exists() and 'Run summary' in run.read_text()
    assert 'core=present' in startup.read_text() and 'private-engine-path' not in startup.read_text()
    assert 'private-desktop-path' not in startup.read_text()
    assert 'RuntimeError' in errors.read_text() and 'private-error-detail' not in errors.read_text()
    assert all(stat.S_IMODE(f.stat().st_mode) == 0o600 for f in (run, startup, errors))

    # Repair older, permissive files even if this run has no errors or rotation.
    rotated.write_text('previous run')
    for f in (run, rotated, startup, errors):
        f.chmod(0o644)
    main.start_run_log()
    main.write_startup_log(app)
    assert all(stat.S_IMODE(f.stat().st_mode) == 0o600 for f in (run, rotated, startup, errors))
    run.write_text('x' * 300_001)
    run.chmod(0o666)
    main.start_run_log()
    assert rotated.stat().st_size == 300_001 and 'started' in run.read_text()
    assert all(stat.S_IMODE(f.stat().st_mode) == 0o600 for f in (run, rotated))
    run.chmod(0o644)
    w.log('Append summary')
    assert 'Append summary' in run.read_text() and stat.S_IMODE(run.stat().st_mode) == 0o600
    print('ok    private creation, append, upgrade and rotation under permissive umask')

    # Never chmod, append to or truncate an unrelated file via a link.
    unrelated = root / 'unrelated'
    unrelated.write_text('unchanged')
    unrelated.chmod(0o644)
    for f in (run, startup, rotated, errors):
        f.unlink()
        f.symlink_to(unrelated)
    main.start_run_log()
    main.write_startup_log(app)
    record_exception()
    w.log('Not written')
    run.unlink()
    os.link(unrelated, run)
    w.log('Still not written')
    assert unrelated.read_text() == 'unchanged' and stat.S_IMODE(unrelated.stat().st_mode) == 0o644
    print('ok    linked files are not used as GUI logs')


with tempfile.TemporaryDirectory(prefix='xpadzap-gui-logs-') as data, \
     patch.dict(os.environ, QT_QPA_PLATFORM='offscreen', XDG_DATA_HOME=data, XDG_CURRENT_DESKTOP='/private-desktop-path'), \
     patch.object(main, 'core_path', return_value='/private-engine-path/core'), \
     patch.object(main.XPadZapApp, 'install_signal_guard'), patch.object(main.XPadZapApp, 'poll_status'), \
     patch.object(main.XPadZapApp, 'refresh_catalogue'):
    app = QApplication([])
    window = main.XPadZapApp()
    window.timer.stop()
    original = os.umask(0)
    try:
        check_files(window)
    finally:
        os.umask(original)
        window.close()
