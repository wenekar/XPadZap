"""Selection and One S exact-check regressions. No USB or evdev devices."""
import json
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

here = Path(__file__).resolve().parent
sys.path.insert(0, str(here.parents[1] / 'app'))
os.environ['QT_QPA_PLATFORM'] = 'offscreen'
os.environ['XPADZAP_CORE'] = str(here / 'fakecore3.sh')
import main
from PyQt6.QtCore import QProcess, Qt, QTimer
from PyQt6.QtTest import QTest
from PyQt6.QtWidgets import QApplication, QMessageBox


class Engine(QProcess):
    output = b''

    def start(self, program, args):
        if args == ['status']:
            self.finish(status)
        else:
            calls.append(args)

    def finish(self, reply):
        self.output = json.dumps(reply).encode()
        self.finished.emit(0, self.ExitStatus.NormalExit)

    def readAllStandardOutput(self):
        data, self.output = self.output, b''
        return data

    def write(self, data):
        writes.append(json.loads(data))
        return len(data)


one = dict(bus=1, address=5, vid='045e', pid='02ea', firmware='3.1', name='One S',
           code='CRET', level='verified', driver_missing=False, readable=True, offers=[])
status = dict(version=main.APP_VERSION, protocol=2, devices=[one], interrupted=None, flash_enabled=True)
calls, writes = [], []
check = ['version', '--device', '1:5:045e:02ea:3.1', '--for-confirmation']
parts = [dict(stage=2, version='3.1.1221'), dict(stage=4, version='3.1.152'), dict(stage=3, version='3.1.1221')]
reply = dict(ok=True, restored=True, version='3.1.1221', parts=parts, code='CRET', bus=1, address=5,
             unfinished=False, identity='a' * 96)


def exercise_tester(dialog):
    assert calls == [['pad', '--device', '1:7:045e:02ea:3.1']]
    dialog.rumble(1, 1)
    assert not writes and not dialog.vib.isEnabled()
    dialog.proc.output = b'{"event":"ready","rumble":true,"pid":"02ea"}\n'
    dialog.proc.readyReadStandardOutput.emit()
    dialog.vib.click()
    assert len(writes) == 1 and 'rumble' in writes[0]
    dialog.proc.finished.emit(1, QProcess.ExitStatus.NormalExit)
    dialog.rumble(1, 1)
    assert len(writes) == 1 and not dialog.vib.isEnabled() and 'selection' in dialog.info.text()
    dialog.close()


app = QApplication([])
with patch.object(main, 'QProcess', Engine), patch.object(main.XPadZapApp, 'install_signal_guard'), \
     patch.object(main.XPadZapApp, 'refresh_catalogue'), patch.object(main.XPadZapApp, 'log'), \
     patch.object(main.PadTester, 'exec', exercise_tester):
    w = main.XPadZapApp()
    w.timer.stop()
    assert w.can_check_firmware(one)
    for broken in [
        *([{k: v for k, v in one.items() if k != field}] for field in ('bus', 'address', 'vid', 'pid', 'firmware')),
        [dict(one, bus=True)], [dict(one, bus=256)], [dict(one, address=0)], [dict(one, address=128)],
        [dict(one, address='5')], [dict(one, vid='1234')], [dict(one, pid='02EA')], [dict(one, pid=None)],
        [dict(one, firmware='03.1')], [dict(one, firmware='3.256')], [one, dict(one, pid='0b12')], [None],
    ]:
        status['devices'] = broken
        w.poll_status()
        w.open_tester()
        w.read_exact_now()
        assert not calls and not w.test_b.isEnabled() and w.exact_lbl.isHidden()
    status.update(devices=[one], interrupted=dict(state='running'))
    w.poll_status()
    status.update(devices=[dict(one, bus=0)], interrupted=None)
    w.poll_status()
    assert w.interrupted and not w.resume_lbl.isHidden()
    status['devices'] = [one, dict(one, address=7)]
    w.poll_status()
    w.ctl_drop.setCurrentIndex(1)
    w.read_exact_now()
    assert not calls
    w.open_tester()
    assert len(calls) == 1 and not w.tester_open
    print('ok    invalid and ambiguous selections block actions; tester uses selected enumeration, not PID')

    status['devices'] = [one]
    w.poll_status()
    for invalid in [parts[:1], parts[:2], parts[::-1], parts + [parts[2]], [parts[0], parts[1], parts[1]],
                    [dict(stage=2.0, version='3.1.1221'), *parts[1:]], [parts[0], {}, parts[2]],
                    [parts[0], dict(stage=4, version='3.1.153'), parts[2]],
                    [*parts[:2], dict(stage=3, version='0.0.0')], [*parts[:2], dict(stage=3, version='5.23.6')]]:
        calls.clear()
        w.read_exact_now()
        assert calls == [check]
        w.check_proc.finish(dict(reply, parts=invalid))
        assert not w.ack_cb.isEnabled() and not w.requirements()[0]
        assert 'identity' not in w.exact[main.dev_key(one)]
        assert 'inconsistent' in w.ctl_info.text()
    w.read_exact_now()
    w.check_proc.finish(dict(ok=False, restored=True, error='stage 4 query failed', parts=[None]))
    assert 'stage 4 query failed' in w.ctl_info.text() and 'USB identity' not in w.ctl_info.text()
    assert 'restoration was not confirmed' not in w.ctl_info.text() and not w.ack_cb.isEnabled()
    status['devices'] = [dict(one, address=8)]
    w.poll_status()
    assert not w.exact and 'stage 4 query failed' not in w.ctl_info.text()
    status['devices'] = [one]
    w.poll_status()
    w.read_exact_now()
    status['devices'] = [dict(one, address=9)]
    w.check_proc.finish(dict(reply, address=9))
    assert w.ack_cb.isEnabled() and w.current_device()['address'] == 9
    assert 'stage 4: 3.1.152' in w.ctl_info.text() and 'stage 3: 3.1.1221' in w.ctl_info.text()
    w.close()
    print('ok    full One S tuple and restored query failures; only the read reset can change address')

    # Start at the completion handler; progress evidence is exercised in test_progress.py.
    replacement = dict(one, address=12)
    returned = dict(one, address=15, firmware='5.23')
    for unchanged, devices in ((False, [replacement]), (False, [replacement, returned]), (True, [one])):
        status.update(devices=[one], interrupted=None)
        w = main.XPadZapApp()
        w.timer.stop()
        w.show()
        w.stack.setCurrentWidget(w.dash_page)
        w.start_mode = 'busy'
        w.flash_proc = Engine(w)
        w.flash_confirmed = True
        w.flash_ok, w.flash_error, w.flash_fault = True, '', None
        w.upd_to = '3.1.1221' if unchanged else '5.23.6'
        w.flash_evidence = main.FlashEvidence('3.1.1221', w.upd_to, one['name'], main.ONE_S_FILES[w.upd_to])
        w.flash_unchanged = w.upd_to if unchanged else ''
        status['devices'] = devices
        with patch.object(main, 'PadTester') as tester, patch.object(QMessageBox, 'exec'):
            w.flash_finished(w.flash_proc)
            assert w.start_mode == 'return' and w.dash_test_b.isVisible() and w.dash_test_b.isEnabled()
            assert not w.test_b.isEnabled() and not w.ctl_drop.isVisible()
            w.ctl_drop.activated.emit(0)
            w.open_tester()
            (w.start_b if unchanged else w.dash_test_b).click()
            assert w.ctl_drop.isVisible() and w.start_mode == 'install'
            w.poll_status()
            assert w.current_device() is None and not w.test_b.isEnabled()
            index = len(devices) - 1
            w.ctl_drop.setCurrentIndex(index)  # programmatic, not user consent
            w.open_tester()
            tester.assert_not_called()
            assert not w.test_b.isEnabled()
            w.ctl_drop.activated.emit(index)
            chosen = devices[index]
            assert f"USB 1:{chosen['address']}" in w.ctl_drop.currentText()
            status['devices'] = list(reversed(devices))
            w.poll_status()
            assert w.test_b.isEnabled() and w.current_device() == chosen
            w.test_b.click()
            tester.assert_called_once_with(w, w.core, main.device_selection(chosen))
            tester.return_value.exec.assert_called_once_with()
            tester.reset_mock()
            # Neither a changed descriptor at a reused address nor a fallback to a different device counts.
            for changed in ([dict(chosen, firmware='5.9')], [dict(one, address=20)], devices):
                status['devices'] = changed
                w.poll_status()
                assert w.current_device() is None and not w.test_b.isEnabled()
                w.open_tester()
            status['interrupted'] = {'state': 'unverified'}
            w.poll_status()
            w.ctl_drop.setCurrentIndex(index)
            w.ctl_drop.activated.emit(index)
            w.open_tester()
            assert not w.test_b.isEnabled() and not w.dash_test_b.isEnabled()
            status['interrupted'] = None
            w.poll_status()
            w.open_tester()
            assert w.current_device() is None and not w.test_b.isEnabled()
            tester.assert_not_called()
        w.close()
    print('ok    completed and unchanged updates require explicit setup reselection; no hidden or replacement tester')

# Exercise Qt reject(), not a mocked exec() or an already-finished process.
with tempfile.TemporaryDirectory() as tmp, patch.object(main.XPadZapApp, 'install_signal_guard'), \
     patch.object(main.XPadZapApp, 'refresh_catalogue'), patch.object(main.XPadZapApp, 'log'):
    status.update(devices=[one], interrupted=None)
    with patch.object(main, 'QProcess', Engine):
        w = main.XPadZapApp()
        w.timer.stop()
    reader = Path(tmp) / 'reader'
    reader.write_text('''#!/bin/sh
set -eu
test "$1" = pad
mkdir "$0.lock"
echo '{"event":"ready","rumble":true}'
read -r line
rmdir "$0.lock"
''')
    reader.chmod(0o700)
    w.core = str(reader)
    outcomes = []
    def escape():
        dialog = app.activeModalWidget()
        outcomes.append(dialog.proc.waitForReadyRead(1000) or dialog.can_rumble)
        QTest.keyClick(dialog, Qt.Key.Key_Escape)
    for _ in range(2):
        QTimer.singleShot(0, escape)
        w.open_tester()
        assert not w.tester_open and not Path(str(reader) + '.lock').exists()
    assert outcomes == [True, True]
    w.close()
    print('ok    Escape releases a persistent tester before the next selection')
