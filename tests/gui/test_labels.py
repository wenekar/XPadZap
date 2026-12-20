"""Step 2 labels and the Test Controller buttons. Run: QT_QPA_PLATFORM=offscreen python3 tests/gui/test_labels.py"""
import os, sys
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "..", "..", "app"))
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["XPADZAP_NO_POPUP"] = "1"
os.environ["XPADZAP_CORE"] = os.path.join(here, "fakecore3.sh")
import main
from PyQt6.QtWidgets import QApplication
from PyQt6.QtCore import QTimer

fails = []
def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok: fails.append(what)

app = QApplication([])
w = main.XPadZapApp(); w.show()
res = {}
def early():
    res["early_items"] = [w.fw_drop.itemText(i) for i in range(w.fw_drop.count())]
    res["early_dash"] = w.dash_test_b.isEnabled()
    w.exact_lbl.linkActivated.emit("read")
def late():
    res["items"] = [w.fw_drop.itemText(i) for i in range(w.fw_drop.count())]
    res["main_en"] = w.test_b.isEnabled()
    w.stack.setCurrentWidget(w.dash_page)
    w.start_mode = "return"
    w.dash_test_b.show()
    w.check_ready_state()
    res["dash_en"] = w.dash_test_b.isEnabled()
    res["dash_label"] = w.dash_test_b.text()
    res["hidden_test"] = w.test_b.isEnabled()
    w.dialog_hold = True; w.check_ready_state(); res["dash_hold"] = w.dash_test_b.isEnabled()
    w.dialog_hold = False; w.check_ready_state()
    res["version"] = w.full_version(w.current_device())
QTimer.singleShot(1500, early)
QTimer.singleShot(5000, late)
QTimer.singleShot(5500, app.quit)
app.exec()
print(res)
same = [t for t in res["items"] if t.startswith("5.23.6")]
check(len(same) == 1 and "(download needed)" in same[0], "the version already on the controller says '(download needed)' when its file is not downloaded")
other = [t for t in res["items"] if t.startswith("5.17.1")]
check(len(other) == 1 and "(download needed)" in other[0], "another version says '(download needed)' too")
check(res.get("version") == "5.23.6", "the exact version was read")
check(res["main_en"] and not res["early_dash"], "Test Controller is enabled only on the setup page")
check(res["dash_en"] and not res["hidden_test"] and "Return to choose" in res["dash_label"], "completion offers reselection, not a direct controller test")
check(not res["dash_hold"], "the return-to-selection button is greyed out while a pop-up is open")
w.close()
sys.exit(1 if fails else 0)
