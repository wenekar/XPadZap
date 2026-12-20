"""Compatibility tests (fake engine, no controller). Run: QT_QPA_PLATFORM=offscreen python3 tests/gui/test_compat.py"""
import os, re, sys, tempfile
from unittest.mock import patch
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "..", "..", "app"))
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["XPADZAP_NO_POPUP"] = "1"
os.environ["XPADZAP_CORE"] = os.path.join(here, "fakecore2.sh")
import main
from PyQt6.QtWidgets import QApplication
from PyQt6.QtCore import QTimer

fails = []
def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok: fails.append(what)

check(main.core_path() == os.environ['XPADZAP_CORE'], 'source builds accept a test engine override')
with patch.dict(os.environ, XPADZAP_CORE=''), patch.object(os.path, 'isfile', side_effect=lambda p: not p.endswith('xpadzap-readonly')):
    check(main.core_path() is None, 'no implicit fallback to legacy debug, release or app-local engines')
with patch.dict(os.environ, XPADZAP_CORE='/missing'), patch.object(os.path, 'isfile', side_effect=lambda p: p != '/missing'):
    check(main.core_path() is None, 'missing explicit engine does not select another build')
with patch.dict(os.environ, XPADZAP_CORE=''), patch.object(os.path, 'isfile', return_value=True):
    check(main.core_path().endswith('/target/xpadzap-readonly'), 'source defaults to the read-only build')
with tempfile.TemporaryDirectory() as bundle, patch.object(sys, 'frozen', True, create=True), patch.object(sys, '_MEIPASS', bundle, create=True):
    check(main.core_path() is None, 'a frozen app cannot fall back to the override when the engine is missing')
    engine = os.path.join(bundle, 'xpadzap-core')
    open(engine, 'wb').close()
    check(main.core_path() == engine, 'a frozen app uses only its bundled engine')
    sys._MEIPASS = None
    check(main.core_path() is None, 'a frozen app without a bundle root fails closed')

# the rule inside the app is the rule on the website
shipped = open(os.path.join(here, "..", "..", "packaging", "70-xpadzap.rules")).read()
check(main.udev_rule_text(for_install=False) == shipped, "embedded USB rule is identical to packaging/70-xpadzap.rules")
check("plugdev" not in shipped, "the shipped rule does not name a plugdev group")
check(main.UDEV_RULE_BODY.count("045e") == 1 and "02ea|0b00|0b0a|0b12|0b17|0b1a|0b32" in shipped, "rule is limited to the known controller ids")

# system_env strips Qt/Python settings and bundled library path
os.environ.update({"QT_PLUGIN_PATH": "/x", "QT_QPA_PLATFORM": "xcb", "LD_LIBRARY_PATH": "/bundled", "LD_LIBRARY_PATH_ORIG": "/user"})
e = main.system_env()
check("QT_PLUGIN_PATH" not in e and "QT_QPA_PLATFORM" not in e and e.get("LD_LIBRARY_PATH") == "/user", "system tools get a clean environment")
os.environ["QT_QPA_PLATFORM"] = "offscreen"

# data dir follows XDG_DATA_HOME but ignores an empty one
os.environ["XDG_DATA_HOME"] = ""
check(main.xpadzap_data_dir().endswith(".local/share/xpadzap"), "empty XDG_DATA_HOME is ignored")
os.environ["XDG_DATA_HOME"] = "/tmp/xdgtest"
check(main.xpadzap_data_dir() == "/tmp/xdgtest/xpadzap", "XDG_DATA_HOME is respected")
del os.environ["XDG_DATA_HOME"]

app = QApplication([])
w = main.XPadZapApp(); w.show()
res = {"h0": w.height()}
def snap():
    w.timer.stop()
    res["h1"] = w.height(); res["scroll_max"] = w.scroll.verticalScrollBar().maximum()
    res["avail"] = w.screen().availableGeometry().height() - 90
    res["perm_visible"] = w.perm_btn.isVisible()
    res["ready"] = w.requirements()
    res["info"] = re.sub("<[^>]+>", "", w.ctl_info.text())
QTimer.singleShot(3500, snap)
QTimer.singleShot(4000, app.quit)
app.exec()
check(res.get("perm_visible") is True, "a controller that cannot be opened shows the one-time setup button")
check(res["ready"][0] is False and "one-time setup" in res["ready"][1], "install is blocked with a plain reason")
check("Click the button below" in res["info"], "Step 1 explains what to do")
check(res["h1"] >= res["h0"] and (res["scroll_max"] == 0 or res["h1"] >= res["avail"] - 2), "the window grows once so the setup page is not cut off (unless the screen is too small)")
w.close()

# no Xbox driver loaded on the system (a live image): the warning shows, but only after 3 checks in a row
os.environ["FAKE_NODRV"] = "true"
w3 = main.XPadZapApp(); w3.show()
res3 = {}
QTimer.singleShot(1200, lambda: res3.update(early=re.sub("<[^>]+>", "", w3.ctl_info.text())))
QTimer.singleShot(9000, lambda: res3.update(late=re.sub("<[^>]+>", "", w3.ctl_info.text())))
QTimer.singleShot(9000, w3.timer.stop)
QTimer.singleShot(9500, app.quit)
app.exec()
check("no Xbox controller driver" not in res3.get("early", ""), "a missing driver is not reported on the first check")
check("no Xbox controller driver loaded" in res3.get("late", ""), "a missing driver is reported once it has stayed missing")
w3.close()
os.environ["FAKE_NODRV"] = "false"

# an engine that prints garbage: after three tries the window says so instead of waiting forever
os.environ["FAKE_MODE"] = "broken"
w2 = main.XPadZapApp(); w2.show()
res2 = {}
QTimer.singleShot(7500, lambda: res2.update(info=re.sub("<[^>]+>", "", w2.ctl_info.text())))
QTimer.singleShot(7500, w2.timer.stop)
QTimer.singleShot(8000, app.quit)
app.exec()
check("isn't responding" in res2.get("info", ""), "a broken engine is reported, not hidden")
w2.close()
sys.exit(1 if fails else 0)
