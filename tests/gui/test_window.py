"""Window tests with a fake engine (no controller needed). Run: QT_QPA_PLATFORM=offscreen python3 tests/gui/test_window.py"""
import os, re, sys, shutil, tempfile
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "..", "..", "app"))
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["XPADZAP_NO_POPUP"] = "1"
os.environ["XPADZAP_CORE"] = os.path.join(here, "fakecore.sh")
tmp = tempfile.mkdtemp(); os.environ["FAKE_DIR"] = tmp; os.environ["FAKE_FAILS"] = "1"
import main
from PyQt6.QtWidgets import QApplication
from PyQt6.QtCore import QTimer

app = QApplication([])
w = main.XPadZapApp(); w.show()
plain = lambda: re.sub("<[^>]+>", "", w.ctl_info.text())
seen = {}
def snap(name): seen[name] = (plain(), w.status_lbl.text(), (w.pbar.minimum(), w.pbar.maximum()))
poll = QTimer(); 
def watch():
    if "checking" not in seen and w.check_running():
        snap("checking")   # the first moment a check is actually running
poll.timeout.connect(watch); poll.start(100)
def request(name):
    snap(name)
    seen[name + "_runs"] = int(open(os.path.join(tmp, "n")).read()) if os.path.exists(os.path.join(tmp, "n")) else 0
    seen[name + "_link"] = w.exact_lbl.isVisible()
    w.exact_lbl.linkActivated.emit("read")
    w.read_exact_now()  # duplicate activation during the same check
QTimer.singleShot(3000, lambda: request("startup"))
QTimer.singleShot(9300, lambda: request("failed"))
def finish():
    snap("done")
    w.timer.stop()
    QTimer.singleShot(200, app.quit)
QTimer.singleShot(11500, finish)
app.exec()

fails = []
def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok: fails.append(what)

check(w.windowTitle() == f"XPadZap Series v{main.APP_VERSION} ({main.APP_STAGE}) — Independent fork", "window title shows version and stage")
check("checking" in seen and "Checking controller firmware" in seen["checking"][0] and seen["checking"][1] == "Checking controller firmware..." and seen["checking"][2] == (0, 0), "a check in progress is shown (text and moving bar)")
check(seen['startup_runs'] == 0 and seen['startup_link'] and 'rounded' in seen['startup'][0], 'read-only engine: startup is passive, exact check available by request')
check(seen['failed_runs'] == 1 and seen['failed_link'] and 'no answer yet' in seen['failed'][0], 'failed check shown without automatic restarts')
check('USB identity' not in seen['failed'][0] and 'restoration was not confirmed' not in seen['failed'][0], 'restored failed query does not require success metadata')
check('stage 4: 5.23.330' in seen['done'][0] and 'Input device returned' in seen['done'][0] and seen['done'][1] == 'Ready' and seen['done'][2] == (0, 100), 'all components and restoration shown; indicator cleared')
check(not w.start_b.isEnabled() and 'experimental' in seen['done'][0] and 'No reinstall' in seen['done'][0], 'read-only engine shows the complete Series target without reinstall')
check(len(open(os.path.join(tmp, 'times')).read().splitlines()) == 2, 'only one version process per explicit request')
w.close()
shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if fails else 0)
