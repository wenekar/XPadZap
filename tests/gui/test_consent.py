"""Use a real QProcess pipe and a fake engine. No firmware file or USB device is involved."""
import os
from pathlib import Path
import sys
import tempfile
import time
from unittest.mock import patch

here = Path(__file__).resolve().parent
sys.path.insert(0, str(here.parents[1] / 'app'))
os.environ['QT_QPA_PLATFORM'] = 'offscreen'
os.environ['XPADZAP_CORE'] = str(here / 'fakecore3.sh')
import main
from PyQt6.QtWidgets import QApplication, QMessageBox


app = QApplication([])


def wait_until(condition):
    deadline = time.monotonic() + 6
    while not condition():
        assert time.monotonic() < deadline, 'fake engine did not finish'
        app.processEvents()
        time.sleep(.01)


with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, XDG_DATA_HOME=root), \
     patch.object(main, 'inhibit_prefix', return_value=[]), patch.object(main, 'battery_state', return_value=(None, None)), \
     patch.object(main.XPadZapApp, 'log') as log, patch.object(QMessageBox, 'warning') as warning, \
     patch.object(QMessageBox, 'question', return_value=QMessageBox.StandardButton.Yes) as question, \
     patch.object(QMessageBox, 'critical') as critical:
    w = main.XPadZapApp()
    w.timer.stop()
    wait_until(lambda: w.can_check_firmware(w.current_device()))
    w.read_exact_now()
    wait_until(lambda: w.idle())
    assert w.full_version(w.current_device()) == '5.23.6' and w.ack_cb.isEnabled()
    # Exercise a real asynchronous manual check and the install dialog path.
    w.man_cb.blockSignals(True)
    w.man_cb.setChecked(True)
    w.man_cb.blockSignals(False)
    path = str(Path(root) / main.ONE_S_FILES['3.1.1221'])
    with patch.object(main.QFileDialog, 'getOpenFileName', return_value=(path, '')):
        w.browse_manual()
    wait_until(lambda: w.man_proc is None and w.idle())
    w.ack_cb.click()
    assert w.requirements()[0]
    w.start_b.click()
    wait_until(lambda: w.idle())
    assert question.call_count == 1 and not warning.called and critical.call_count == 1
    assert 'The controller changed after confirmation.' in critical.call_args.args[2]
    assert 'no firmware write in this attempt' in w.resume_lbl.text()
    assert not w.exact and not w.ver_buf and ('0' * 95 + '1') not in str(log.call_args_list)
    w.close()
print('ok    real GUI stdin proof and EOF reach only the fake engine; replacement stops manual installation')
