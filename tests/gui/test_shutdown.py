"""Drive the installed signal handlers, real Qt processes and fake, delayed cleanup. No USB or firmware."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

with patch.object(sys, 'path', [str(Path(__file__).resolve().parents[2] / 'app'), *sys.path]):
    import main
from PyQt6.QtCore import QProcess, QTimer
from PyQt6.QtWidgets import QApplication, QMessageBox


# A fake flash waits for EOF, like the real confirmation reader. Never record the input.
ENGINE = '''
from pathlib import Path
import signal, sys, time
root = Path(__file__).parent
command = sys.argv[1]
if command == 'status':
    print((root / 'status').read_text())
    sys.exit(0)
assert command in ('version', 'flash')
signal.signal(signal.SIGTERM, lambda *_: (root / 'stop').touch())
if command == 'flash':
    (root / 'reader').touch()
    data = sys.stdin.buffer.read(97)
    outcome = {b'ab' * 48: 'confirmed', b'ab' * 48 + b'!': 'invalidated', b'': 'empty'}
    (root / outcome.get(data, 'unexpected')).touch()
(root / 'running').touch()
deadline = time.monotonic() + 6
while not (root / 'release').exists():
    if time.monotonic() > deadline:
        sys.exit(2)
    time.sleep(.01)
(root / 'restored').touch()
print('{"ok":false,"restored":true,"error":"fake stop"}')
sys.exit(1)
'''


# A successful old-style probe says nothing about the actual invocation. On
# success run the real pipe-holder command, so its lifetime is observable.
INHIBITOR = '''
from pathlib import Path
import subprocess, sys, time
root = Path(__file__).parent
if sys.argv[-1] == 'true':
    sys.exit(0)
(root / 'acquiring').touch()
deadline = time.monotonic() + 6
while not (root / 'allow').exists():
    if time.monotonic() > deadline:
        sys.exit(2)
    time.sleep(.01)
if (root / 'refuse').exists():
    sys.exit(1)
result = subprocess.run(sys.argv[-3:])
(root / 'unlocked').touch()
sys.exit(result.returncode)
'''


class Shutdown(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with patch.dict(os.environ, QT_QPA_PLATFORM='offscreen'):
            cls.app = QApplication.instance() or QApplication([])

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='xpadzap-shutdown-')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        engine = self.root / 'engine'
        engine.write_text(f'#!{sys.executable}\n' + ENGINE)
        engine.chmod(0o700)
        offer = dict(version='5.23.6', file=main.ONE_S_FILES['5.23.6'], downloaded=True, corrupt=False, direction='upgrade')
        self.device = dict(bus=1, address=2, vid='045e', pid='02ea', name='One S', code='CRET', level='verified',
                           firmware='3.1', driver_missing=False, readable=True, offers=[offer])
        (self.root / 'status').write_text(json.dumps(dict(devices=[self.device], fw_dir=tmp.name,
            version=main.APP_VERSION, protocol=2, flash_enabled=True, interrupted=None)))
        for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            self.addCleanup(signal.signal, sig, signal.getsignal(sig))
        calls = self.calls = []
        inhibitor = self.helper = self.root / 'inhibit'
        inhibitor.write_text(f'#!{sys.executable}\n' + INHIBITOR)
        inhibitor.chmod(0o700)
        with patch.object(main.shutil, 'which', return_value=str(inhibitor)):
            self.prefix = main.inhibit_prefix()

        class ObservedProcess(QProcess):
            def start(self, program, args):
                calls.append('inhibit' if program == str(inhibitor) else args[0])
                super().start(program, args)

        self.enterContext(patch.dict(os.environ, XPADZAP_CORE=str(engine), XDG_DATA_HOME=tmp.name))
        self.enterContext(patch.object(main, 'QProcess', ObservedProcess))
        self.enterContext(patch.object(main.XPadZapApp, 'refresh_catalogue'))
        self.enterContext(patch.object(main, 'battery_state', return_value=(None, None)))
        self.inhibit = self.enterContext(patch.object(main, 'inhibit_prefix', return_value=[]))
        self.warning = self.enterContext(patch.object(QMessageBox, 'warning'))
        self.critical = self.enterContext(patch.object(QMessageBox, 'critical'))
        self.real_kill = os.kill
        self.kill = self.enterContext(patch.object(os, 'kill'))
        self.w = main.XPadZapApp()
        self.w.show()
        self.addCleanup(self.cleanup_window)
        self.wait(lambda: self.w.can_check_firmware(self.w.current_device()))
        self.calls.clear()

    def wait(self, done):
        deadline = time.monotonic() + 4
        while not done():
            self.assertLess(time.monotonic(), deadline, 'GUI or fake engine stalled')
            self.app.processEvents()
            time.sleep(.005)

    def cleanup_window(self):
        (self.root / 'allow').touch()
        (self.root / 'release').touch()
        self.wait(lambda: self.w.check_proc is None and self.w.flash_proc is None and self.w.sleep_lock is None)
        self.w.close()
        self.w.deleteLater()

    def ready(self):
        self.w.exact[main.dev_key(self.device)] = dict(version='3.1.1221', unfinished=False, restored=True,
            address=2, identity='ab' * 48, parts=[dict(stage=2, version='3.1.1221'),
            dict(stage=4, version='3.1.152'), dict(stage=3, version='3.1.1221')])
        self.w.check_ready_state()
        self.w.ack_cb.click()
        self.assertTrue(self.w.requirements()[0])

    def install(self):
        self.ready()
        with patch.object(QMessageBox, 'question', return_value=QMessageBox.StandardButton.Yes) as question:
            self.w.start_install()
        return question

    def closed(self, *expected):
        self.wait(lambda: not self.w.isVisible())
        self.assertIsNone(self.w.check_proc)
        self.assertIsNone(self.w.flash_proc)
        self.assertIsNone(self.w.pending_confirmation)
        self.assertIsNone(self.w.sleep_lock)
        self.assertEqual(self.calls, list(expected))
        self.warning.assert_not_called()
        self.critical.assert_not_called()
        if expected:
            self.assertTrue((self.root / 'restored').exists())

    def test_shutdown_in_confirmation_dialog(self):
        self.ready()
        # Enter the real nested Qt event loop. A shutdown must dismiss it without another dialog.
        watchdog = QTimer(self.w)
        watchdog.setSingleShot(True)
        watchdog.timeout.connect(lambda: self.app.activeModalWidget().reject())
        watchdog.start(2000)
        QTimer.singleShot(0, lambda: signal.raise_signal(signal.SIGTERM))
        self.inhibit.return_value = self.prefix
        with patch.object(self.w, 'start_sleep_lock') as acquire:
            self.w.start_install()
        self.assertTrue(watchdog.isActive(), 'shutdown did not dismiss confirmation')
        watchdog.stop()
        acquire.assert_not_called()
        self.closed()

    def test_shutdown_before_inhibit_despite_yes(self):
        self.ready()
        self.inhibit.return_value = self.prefix
        with patch.object(self.w, 'start_sleep_lock') as acquire, patch.object(QMessageBox, 'question', side_effect=lambda *_: (
                signal.raise_signal(signal.SIGHUP) or QMessageBox.StandardButton.Yes)):
            self.w.start_install()
        acquire.assert_not_called()
        self.closed()

    def test_shutdown_during_helper_lookup_blocks_confirmation_reentry_and_launch(self):
        self.inhibit.side_effect = lambda: signal.raise_signal(signal.SIGTERM) or []
        self.install().assert_not_called()
        self.assertTrue(self.w.isVisible())  # no Qt close from the signal handler
        self.w.start_install()
        self.w.read_exact_now()
        self.w.poll_status()
        self.inhibit.assert_called_once()
        self.closed()

    def test_shutdown_after_confirmation_before_start(self):
        with patch.object(main.QProcess, 'setStandardErrorFile', side_effect=lambda *_: signal.raise_signal(signal.SIGINT)):
            self.install()
        self.inhibit.assert_called_once()
        self.closed()

    def test_shutdown_in_starting_waits_for_pid_without_sending_proof(self):
        self.install()
        p = self.w.flash_proc
        self.assertEqual(p.state(), QProcess.ProcessState.Starting)
        with patch.object(p, 'processId', return_value=0):
            signal.raise_signal(signal.SIGTERM)
            self.w.sig_timer.timeout.emit()
            self.wait(lambda: (self.root / 'running').exists())
            self.kill.assert_not_called()
        self.assertTrue((self.root / 'empty').exists())
        self.assertTrue(self.w.isVisible())
        signal.raise_signal(signal.SIGINT)
        self.w.sig_timer.timeout.emit()
        self.kill.assert_called_once_with(p.processId(), signal.SIGTERM)
        (self.root / 'release').touch()
        self.closed('flash')

    def test_shutdown_after_start_before_confirmation_pipe(self):
        self.inhibit.return_value = self.prefix
        self.install()
        # The engine has started; interrupt setup of the real helper before its launch.
        with patch.object(main.QProcess, 'setStandardErrorFile', side_effect=lambda *_: signal.raise_signal(signal.SIGHUP)):
            self.wait(lambda: (self.root / 'running').exists())
        self.assertTrue((self.root / 'empty').exists())
        self.kill.assert_called_once_with(self.w.flash_proc.processId(), signal.SIGTERM)
        (self.root / 'release').touch()
        self.closed('flash')

    def test_no_helper_requires_explicit_default_no_warning(self):
        self.ready()
        with patch.object(QMessageBox, 'question', return_value=QMessageBox.StandardButton.No) as ask:
            self.w.start_install()
        self.assertIn('No automatic sleep protection is available', ask.call_args.args[2])
        self.assertIn('keep this computer awake', ask.call_args.args[2])
        self.assertEqual(ask.call_args.args[-1], QMessageBox.StandardButton.No)
        self.assertFalse(self.calls)
        self.assertIsNone(self.w.flash_proc)

    def start_with_inhibitor(self):
        self.inhibit.return_value = self.prefix
        ask = self.install()
        ask.assert_called_once()
        self.assertIn('Automatic sleep protection may fail or stop', ask.call_args.args[2])
        self.assertIn('without automatic protection', ask.call_args.args[2])
        self.assertEqual(ask.call_args.args[-1], QMessageBox.StandardButton.No)
        self.wait(lambda: (self.root / 'acquiring').exists() and (self.root / 'reader').exists())
        self.assertFalse(self.w.flash_confirmed)
        self.assertIsNotNone(self.w.pending_confirmation)
        self.assertNotIn('inhibitor acquired', self.w.log_box.toPlainText())
        self.assertNotIn('Sleep is blocked', self.w.log_box.toPlainText())
        return self.w.flash_proc

    def finish_with_inhibitor(self):
        signal.raise_signal(signal.SIGTERM)
        self.w.sig_timer.timeout.emit()
        self.kill.assert_called_once_with(self.w.flash_proc.processId(), signal.SIGTERM)
        self.assertTrue(self.w.isVisible())
        (self.root / 'release').touch()
        self.closed('flash', 'inhibit')

    def test_successful_probe_but_failed_acquisition_warns_before_proof(self):
        subprocess.run(self.prefix + ['true'], check=True, timeout=2)
        (self.root / 'refuse').touch()
        p = self.start_with_inhibitor()
        warnings = []
        write = p.write

        def record_banner(data):
            warnings.append(self.w.flash_banner.text())
            return write(data)

        with patch.object(p, 'write', record_banner):
            (self.root / 'allow').touch()
            self.wait(lambda: (self.root / 'confirmed').exists())
        self.assertEqual(len(warnings), 1)
        self.assertIn('No automatic sleep protection', warnings[0])
        self.assertTrue(self.w.flash_banner.isVisible())
        self.assertNotIn('inhibitor acquired', self.w.log_box.toPlainText())
        self.assertIsNone(self.w.sleep_lock)
        self.finish_with_inhibitor()

    def test_inhibitor_failed_to_start_warns_and_releases_once(self):
        self.helper.unlink()
        self.inhibit.return_value = self.prefix
        self.install()
        self.wait(lambda: (self.root / 'confirmed').exists())
        self.assertIn('No automatic sleep protection', self.w.flash_banner.text())
        self.assertNotIn('inhibitor acquired', self.w.log_box.toPlainText())
        self.assertIsNone(self.w.sleep_lock)
        self.finish_with_inhibitor()

    def test_stalled_inhibitor_times_out_without_blocking_or_killing_engine(self):
        p = self.start_with_inhibitor()
        self.w.sleep_lock.findChild(QTimer).timeout.emit()
        self.wait(lambda: (self.root / 'confirmed').exists())
        self.assertIn('No automatic sleep protection', self.w.flash_banner.text())
        self.assertIsNone(self.w.sleep_lock)
        self.assertIs(self.w.flash_proc, p)
        self.kill.assert_not_called()
        self.finish_with_inhibitor()

    def test_lock_lasts_through_engine_cleanup_without_pid_polling(self):
        self.start_with_inhibitor()
        (self.root / 'allow').touch()
        self.wait(lambda: (self.root / 'confirmed').exists())
        self.assertIn('inhibitor acquired', self.w.log_box.toPlainText())
        self.assertNotIn('No automatic sleep protection', self.w.flash_banner.text())
        self.assertFalse((self.root / 'unlocked').exists())
        self.finish_with_inhibitor()
        self.assertTrue((self.root / 'unlocked').exists())

    def test_late_inhibitor_exit_warns_without_repeating_proof_or_stopping_engine(self):
        p = self.start_with_inhibitor()
        (self.root / 'allow').touch()
        self.wait(lambda: (self.root / 'confirmed').exists())
        with patch.object(p, 'write') as write, patch.object(p, 'closeWriteChannel') as close:
            self.w.sleep_lock.closeWriteChannel()
            self.wait(lambda: self.w.sleep_lock is None)
        self.assertTrue(self.w.flash_confirmed and self.w.flash_banner.isVisible())
        self.assertIn('No automatic sleep protection', self.w.flash_banner.text())
        self.assertIn('No automatic sleep protection', self.w.log_box.toPlainText())
        write.assert_not_called()
        close.assert_not_called()
        self.kill.assert_not_called()
        self.finish_with_inhibitor()

    def test_shutdown_while_acquiring_closes_empty_and_ignores_late_readiness(self):
        p = self.start_with_inhibitor()
        observed = []
        self.w.sleep_lock.readyReadStandardOutput.connect(lambda: observed.append(True))
        with patch.object(p, 'write', wraps=p.write) as write, patch.object(p, 'closeWriteChannel', wraps=p.closeWriteChannel) as close:
            signal.raise_signal(signal.SIGHUP)
            self.w.sig_timer.timeout.emit()
            self.wait(lambda: (self.root / 'empty').exists())
            (self.root / 'allow').touch()
            self.wait(lambda: observed)
            self.w.read_exact_now()
            self.w.start_install()
            write.assert_not_called()
            close.assert_called_once()
        self.assertFalse(self.w.flash_confirmed)
        self.finish_with_inhibitor()
        self.assertTrue((self.root / 'unlocked').exists())

    def test_early_engine_exit_discards_pending_proof_and_shutdown_suppresses_error_prompt(self):
        p = self.start_with_inhibitor()
        log = self.w.log

        def stop_before_dialog(text):
            log(text)
            if text.startswith('Update stopped.'):
                signal.raise_signal(signal.SIGTERM)

        with patch.object(self.w, 'log', stop_before_dialog), patch.object(self.w, 'confirm_flash') as confirm:
            p.closeWriteChannel()  # force the fake to finish before acquisition
            (self.root / 'release').touch()
            self.wait(lambda: self.w.flash_proc is None)
            self.assertIsNone(self.w.pending_confirmation)
            (self.root / 'allow').touch()
            self.closed('flash', 'inhibit')
            confirm.assert_not_called()
        self.kill.assert_not_called()
        self.assertTrue((self.root / 'unlocked').exists())

    def stop_while_queuing_proof(self, fail_invalidation):
        self.install()
        p = self.w.flash_proc
        write = p.write

        def interrupt(data):
            if len(data) == 96:
                n = write(data)
                signal.raise_signal(signal.SIGTERM)
                return n
            if fail_invalidation:
                raise BrokenPipeError()
            return write(data)

        with patch.object(p, 'processId', return_value=0), patch.object(p, 'write', interrupt):
            self.wait(lambda: (self.root / 'running').exists())
            self.kill.assert_not_called()
        outcome = 'confirmed' if fail_invalidation else 'invalidated'
        self.assertTrue((self.root / outcome).exists())
        self.w.sig_timer.timeout.emit()
        self.kill.assert_called_once_with(p.processId(), signal.SIGTERM)
        self.assertTrue(self.w.isVisible())
        (self.root / 'release').touch()
        self.closed('flash')

    def test_shutdown_during_write_invalidates_proof_before_eof(self):
        self.stop_while_queuing_proof(fail_invalidation=False)

    def test_failed_invalidation_still_stops_and_waits_for_engine(self):
        self.stop_while_queuing_proof(fail_invalidation=True)

    def stop_inside_eof(self, sig):
        p = self.start_with_inhibitor()
        self.kill.side_effect = self.real_kill  # fake reader has armed its TERM handler
        close = p.closeWriteChannel
        called_in_handler = []

        def interrupt():
            close()  # real pipe: the child may already have all it needs
            signal.raise_signal(sig)
            called_in_handler.append(self.kill.called)

        self.w.sig_timer.stop()  # delivery must not depend on another shutdown tick
        try:
            with patch.object(p, 'closeWriteChannel', side_effect=interrupt) as eof:
                (self.root / 'allow').touch()
                self.wait(lambda: (self.root / 'confirmed').exists() and (self.root / 'stop').exists())
                eof.assert_called_once()
            self.assertEqual(called_in_handler, [False])
            self.kill.assert_called_once_with(p.processId(), signal.SIGTERM)
            self.assertFalse(self.w.flash_confirmed)
            self.assertFalse(self.w.close())
            self.assertIs(self.w.flash_proc, p)
            self.assertFalse((self.root / 'unlocked').exists())
        finally:
            self.w.sig_timer.start()
        self.finish_with_inhibitor()
        self.assertTrue((self.root / 'unlocked').exists())

    def test_term_inside_confirmation_eof_dispatches_immediately_and_waits(self):
        self.stop_inside_eof(signal.SIGTERM)

    def test_hup_inside_confirmation_eof_still_counts_as_stop(self):
        self.stop_inside_eof(signal.SIGHUP)

    def test_active_flash_ignores_hup_refuses_close_and_stops_once(self):
        self.install()
        self.wait(lambda: (self.root / 'running').exists())
        self.assertTrue((self.root / 'confirmed').exists())
        signal.raise_signal(signal.SIGHUP)
        self.assertFalse(self.w.close())
        self.warning.assert_called_once()
        self.warning.reset_mock()
        self.kill.assert_not_called()
        self.kill.side_effect = self.real_kill  # the fake child has installed its own TERM handler
        signal.raise_signal(signal.SIGINT)
        self.kill.assert_not_called()  # handler must not enter Qt or inspect process state
        self.w.sig_timer.timeout.emit()
        self.wait(lambda: (self.root / 'stop').exists())
        signal.raise_signal(signal.SIGTERM)
        self.w.sig_timer.timeout.emit()
        self.kill.assert_called_once_with(self.w.flash_proc.processId(), signal.SIGTERM)
        self.assertFalse(self.w.close())
        self.assertTrue(self.w.isVisible())
        (self.root / 'release').touch()
        self.closed('flash')

    def test_shutdown_after_exit_before_finished_callback(self):
        self.install()
        self.wait(lambda: (self.root / 'running').exists())
        def on_state(state):
            if state == QProcess.ProcessState.NotRunning:
                signal.raise_signal(signal.SIGTERM)
                self.w.sig_timer.timeout.emit()
        self.w.flash_proc.stateChanged.connect(on_state)
        (self.root / 'release').touch()
        self.closed('flash')
        self.kill.assert_not_called()

    def test_shutdown_and_failed_start_do_not_wait_for_finished(self):
        self.w.core = str(self.root / 'missing-engine')
        self.install()
        signal.raise_signal(signal.SIGTERM)
        self.wait(lambda: not self.w.isVisible())
        self.assertIsNone(self.w.flash_proc)
        self.kill.assert_not_called()
        self.critical.assert_not_called()

    def test_shutdown_before_diagnostic_launch(self):
        with patch.object(self.w, 'populate_versions', side_effect=lambda: signal.raise_signal(signal.SIGTERM)):
            self.w.read_exact_now()
        self.closed()

    def test_shutdown_during_diagnostic_startup_exits_the_event_loop(self):
        self.w.read_exact_now()
        self.assertEqual(self.w.check_proc.state(), QProcess.ProcessState.Starting)
        signal.raise_signal(signal.SIGHUP)
        self.w.sig_timer.timeout.emit()
        self.assertTrue(self.w.isVisible())
        QTimer.singleShot(100, lambda: (self.root / 'release').touch())
        watchdog = QTimer(self.w)
        watchdog.timeout.connect(lambda: self.app.exit(1))
        watchdog.start(3000)
        self.assertEqual(self.app.exec(), 0)
        watchdog.stop()
        self.kill.assert_not_called()
        self.closed('version')

    def test_gui_only_shutdown_waits_through_diagnostic_restoration(self):
        self.w.read_exact_now()
        self.wait(lambda: (self.root / 'running').exists())
        self.assertFalse(self.w.close())
        self.warning.assert_called_once()
        self.warning.reset_mock()
        signal.raise_signal(signal.SIGTERM)
        self.w.sig_timer.timeout.emit()
        self.assertTrue(self.w.isVisible() and self.w.check_running())
        self.assertFalse(self.w.close())
        self.w.read_exact_now()
        self.w.poll_status()
        self.kill.assert_not_called()
        (self.root / 'release').touch()
        self.closed('version')
        self.assertFalse(self.w.exact or self.w.ver_buf)


if __name__ == '__main__':
    unittest.main()
