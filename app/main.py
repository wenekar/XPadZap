import sys
import os
import stat
import base64
import json
import subprocess
import shutil
import time
import signal
import threading
import re
import html
from PyQt6.QtWidgets import (QApplication, QMainWindow, QLabel, QVBoxLayout, QWidget, QPushButton,
                             QLineEdit, QHBoxLayout, QFileDialog, QComboBox, QGroupBox, QCheckBox,
                             QProgressBar, QMessageBox, QGraphicsOpacityEffect, QTextEdit, QInputDialog, QDialog,
                             QScrollArea, QStackedWidget, QFrame)
from PyQt6.QtCore import Qt, QTimer, QPropertyAnimation, QObject, QUrl, pyqtSlot, QProcess, QSize, QByteArray, QRectF, QPointF, QProcessEnvironment
from PyQt6.QtGui import QIcon, QPixmap, QPainter, QDesktopServices, QColor, QPen, QBrush, QPolygonF

APP_VERSION = "0.2.0"
ENGINE_PROTOCOL = 2
APP_STAGE = "Alpha"   # Alpha or Beta; shown in the window title and in About, next to the version
APP_TITLE = f"XPadZap Series v{APP_VERSION} ({APP_STAGE}) — Independent fork"
SERIES_RISK = ("<b>Experimental Series 1914 upgrade.</b> Only one controller reached the target, across six separately "
               "authorized attempts. This was not a one-pass upgrade. Sticks and triggers stopped working after a restart "
               "even before data transfer. You could lose the controller permanently. Proceed only with independent recovery available.")
DISCLAIMER = ("This independent fork is not endorsed by NerdZap or Microsoft. No warranty. Recovery is not guaranteed.")
FORK_URL = "https://github.com/wenekar/XPadZap/tree/series-gui"
SETUP_URL = FORK_URL + "#write-protection"
STORAGE_WARNING = ("Installation disabled: persistent write protection unavailable. Check /var/lib/xpadzap and "
                   "your data directory. Never delete an update record or run the updater as root.")


def get_resource_path(relative_path):
    """Absolute path to a bundled resource: works for dev and for PyInstaller."""
    try:
        base_path = sys._MEIPASS
    except Exception:
        base_path = os.path.dirname(os.path.abspath(__file__))
    return os.path.join(base_path, relative_path)


def xpadzap_data_dir():
    """Where XPadZap keeps its files (firmware, logs). Same rule as the engine: XDG_DATA_HOME if set and not empty."""
    xdg = os.environ.get("XDG_DATA_HOME", "").strip()
    if xdg:
        return os.path.join(xdg, "xpadzap")
    return os.path.join(os.path.expanduser("~"), ".local", "share", "xpadzap")


def system_env():
    """Environment for launching the system's own tools (xdg-open, systemd-inhibit, pkexec). PyInstaller points
    LD_LIBRARY_PATH at its bundled libraries, which makes system tools crash or silently fail: restore the user's
    original value. Qt and Python settings meant for this app are removed so they cannot leak into other programs."""
    env = os.environ.copy()
    orig = env.pop("LD_LIBRARY_PATH_ORIG", None)
    if orig:
        env["LD_LIBRARY_PATH"] = orig
    else:
        env.pop("LD_LIBRARY_PATH", None)
    for k in ("QT_PLUGIN_PATH", "QT_QPA_PLATFORM_PLUGIN_PATH", "QT_QPA_PLATFORM", "QT_QPA_PLATFORMTHEME",
              "QT_SCALE_FACTOR", "PYTHONHOME", "PYTHONPATH"):
        env.pop(k, None)
    return env


def qprocess_system_env():
    """system_env() as a QProcessEnvironment, for QProcess children that run the system's own tools."""
    qenv = QProcessEnvironment()
    for k, v in system_env().items():
        qenv.insert(k, v)
    return qenv


def is_steamos():
    try:
        with open("/etc/os-release") as f:
            return any(ln.strip().strip('"').lower() == "id=steamos" for ln in f)
    except Exception:
        return False


UDEV_RULE_NAME = "70-xpadzap.rules"
UDEV_RULE_BODY = (
    "# XPadZap: let the logged-in user talk to the Xbox controllers it knows over raw USB (and only those: keyboards, mice and\n"
    "# other Microsoft devices are not touched).\n"
    "# \"uaccess\" gives the active desktop user access on systemd and elogind systems (including SteamOS and Bazzite).\n"
    "# Product ids: 02ea One S, 0b12 Series X|S, 0b00 Elite Series 2, 0b0a Adaptive Controller, 0b17 / 0b1a / 0b32 other accessories.\n"
    "SUBSYSTEM==\"usb\", ENV{DEVTYPE}==\"usb_device\", ATTR{idVendor}==\"045e\", "
    "ATTR{idProduct}==\"02ea|0b00|0b0a|0b12|0b17|0b1a|0b32\", TAG+=\"uaccess\", MODE=\"0660\"{GROUP}\n"
)


def udev_rule_text(for_install=True):
    """The USB permission rule. The same text ships on the website as 70-xpadzap.rules (a test keeps them identical).
    Only on systems without logind/elogind, where 'uaccess' does nothing, a plugdev group is added if that group exists."""
    group = ""
    if for_install and not shutil.which("loginctl"):
        try:
            import grp
            grp.getgrnam("plugdev")
            group = ', GROUP="plugdev"'
        except Exception:
            pass
    return UDEV_RULE_BODY.replace("{GROUP}", group)


UDEV_APPLY_CMD = ("install -m 0644 \"$1\" /etc/udev/rules.d/" + UDEV_RULE_NAME +
                  " && udevadm control --reload && udevadm trigger --subsystem-match=usb --attr-match=idVendor=045e")


def battery_state():
    """(status, percent) of the laptop/handheld battery, or (None, None) on a desktop."""
    base = "/sys/class/power_supply"
    try:
        for n in os.listdir(base):
            d = os.path.join(base, n)
            with open(d + "/type") as f:
                if f.read().strip() != "Battery":
                    continue
            with open(d + "/status") as f:
                st = f.read().strip()
            with open(d + "/capacity") as f:
                return st, int(f.read().strip())
    except Exception:
        pass
    return None, None


def consent_time():
    """Linux CLOCK_BOOTTIME counts suspend time. Never revive an old Yes after resume."""
    try:
        return time.clock_gettime(time.CLOCK_BOOTTIME)
    except (AttributeError, OSError):
        return None


def inhibit_prefix():
    """Locate the helper, not a probe: only the inhibited command can acknowledge acquisition."""
    exe = shutil.which("systemd-inhibit")
    if not exe:
        return []
    return [exe, "--what=sleep:idle", "--mode=block", "--who=XPadZap", "--why=Updating controller firmware"]


def core_path():
    """The XPadZap engine (Rust). Bundled next to the app; XPADZAP_CORE overrides for development."""
    if getattr(sys, "frozen", False):
        root = getattr(sys, "_MEIPASS", None)
        bundled = get_resource_path("xpadzap-core") if root else None
        return bundled if bundled and os.path.isfile(bundled) else None
    # Don't silently select an old, possibly write-enabled engine from a previous build.
    selected = os.environ.get("XPADZAP_CORE") or os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "..", "target", "xpadzap-readonly")
    return os.path.abspath(selected) if os.path.isfile(selected) else None


class LinkOpener(QObject):
    """Opens every http/https link in the app with the user's normal environment."""
    @pyqtSlot(QUrl)
    def open_url(self, url):
        target = url.toString()
        if not shutil.which("xdg-open"):
            self.cannot_open(target, "this system has no browser launcher (xdg-open)")
            return
        try:
            subprocess.Popen(["xdg-open", target], env=system_env(), stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        except Exception as e:
            self.cannot_open(target, str(e))

    def cannot_open(self, target, why):
        print("Could not open the requested link.")
        QMessageBox.information(None, "Open This Link Yourself",
                                f"XPadZap could not open your browser ({html.escape(why)}).<br><br>Please open this address yourself:<br><br><b>{html.escape(target)}</b>")


BEER_PAGE = "https://www.buymeacoffee.com/nerdzap"


class BeerButton(QPushButton):
    """The persistent 'Buy me a beer' button: a plain yellow button that opens the Buy Me a Coffee page. It makes no network request."""
    H = 34

    def __init__(self):
        super().__init__("Support upstream")
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.setFixedHeight(self.H)
        self.setToolTip("Support NerdZap, the original author (opens Buy Me a Coffee)")
        self.setStyleSheet("QPushButton { background-color: #FFDD00; color: #000; border-radius: 8px; padding: 0 14px; font-weight: 700; }"
                           "QPushButton:hover { background-color: #ffe94d; }")
        self.clicked.connect(lambda: QDesktopServices.openUrl(QUrl(BEER_PAGE)))


class ClickLabel(QLabel):
    """A wrapped label that toggles its checkbox when the text (not a link) is clicked."""
    def __init__(self, cb, text):
        super().__init__(text)
        self.cb = cb
        self.over_link = False
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.linkHovered.connect(lambda u: setattr(self, "over_link", bool(u)))

    def mouseReleaseEvent(self, e):
        try:
            if not self.over_link and self.cb.isEnabled():
                self.cb.toggle()
        finally:
            super().mouseReleaseEvent(e)


def dev_key(d):
    """A version read can change the address; check the returned address separately."""
    return (d.get("vid"), d.get("pid"), d.get("bus"), d.get("code"), d.get("firmware"))


def device_selection(d):
    """Canonical status enumeration for the initial claim or the tester, never a write proof."""
    if not isinstance(d, dict) or d.get("vid") != "045e":
        return None
    bus, address, pid, firmware = (d.get(k) for k in ("bus", "address", "pid", "firmware"))
    if (type(bus) is not int or not 1 <= bus <= 255 or type(address) is not int or not 1 <= address <= 127
            or not isinstance(pid, str) or not re.fullmatch(r"[0-9a-f]{4}", pid) or pid == "0000"
            or not isinstance(firmware, str) or not re.fullmatch(r"(?:0|[1-9][0-9]{0,2})\.(?:0|[1-9][0-9]{0,2})", firmware)
            or any(int(n) > 255 for n in firmware.split("."))):
        return None
    return f"{bus}:{address}:045e:{pid}:{firmware}"


def valid_status_device(d):
    return (device_selection(d) and isinstance(d.get("name"), str) and isinstance(d.get("level"), str)
            and isinstance(d.get("code"), str) and type(d.get("readable")) is bool and isinstance(d.get("offers"), list)
            and all(isinstance(o, dict) and isinstance(o.get("file"), str) and isinstance(o.get("version"), str)
                    and re.fullmatch(r"[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,10}", o["version"])
                    and o.get("direction") in DIR_TEXT and "downloaded" in o and "corrupt" in o
                    for o in d["offers"]))


def series_1914(d):
    return d.get("code") == "MERL" or str(d.get("pid")).lower() == "0b12"


def verified_one_s(d):
    return (d.get("vid"), d.get("pid"), d.get("code"), d.get("level")) == ("045e", "02ea", "CRET", "verified")


SERIES_MODEL = "Xbox Series X|S controller (model 1914)"
SERIES_SOURCE = "5.9.2709"
SERIES_TARGET = "5.23.6"


def supported_series(d):
    return (sys.platform == "linux" and d.get("downgrade") is False and d.get("name") == SERIES_MODEL
            and (d.get("vid"), d.get("pid"), d.get("code"), d.get("level")) == ("045e", "0b12", "MERL", "limited"))


def confirmation_candidate(d):
    return verified_one_s(d) or (supported_series(d) and d.get("firmware") == "5.9")


def complete_components(d, version, parts):
    # The USB descriptor alone cannot distinguish the target from a partial update.
    four = {"5.23.6": "5.23.330"}
    if d["pid"] == "0b12":
        four[SERIES_SOURCE] = "5.9.328"
    elif d["pid"] == "02ea":
        four["3.1.1221"] = "3.1.152"
    else:
        return False
    return (isinstance(version, str) and version in four and d["firmware"] == version.rsplit(".", 1)[0]
            and parts == [dict(stage=2, version=version), dict(stage=4, version=four[version]), dict(stage=3, version=version)])


def confirmed_source(d, ex):
    return (confirmation_candidate(d) and not ex.get("failed") and "protection_unavailable" not in ex and ex.get("unfinished") is False
            and ex.get("restored") is True and ex.get("address") == d["address"]
            and complete_components(d, ex.get("version"), ex.get("parts"))
            and isinstance(ex.get("identity"), str) and re.fullmatch(r"[0-9a-f]{96}", ex["identity"]) is not None)


def engine_object(line):
    """Status and update JSON contain no floats or repeated fields, even in nested objects."""
    def fields(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError("duplicate engine field")
        return obj

    def invalid_number(_):
        raise ValueError("invalid engine number")

    result = json.loads(line, object_pairs_hook=fields, parse_float=invalid_number, parse_constant=invalid_number)
    if not isinstance(result, dict):
        raise ValueError("expected engine object")
    return result


def stop_message(record):
    """Use the same stop policy for current errors and journals, including old retry advice."""
    state = record.get("state")
    target = f" to {record['to']}" if record.get("to") else ""
    fault = record.get("fault") if isinstance(record.get("fault"), dict) else {}
    if state == "failed":
        reason = f"Update{target} stopped."
    elif state == "unverified":
        reason = f"Update{target} could not be verified."
    else:
        reason = f"An update{target} may still be running or may have been interrupted. Do not disconnect the controller or interrupt a running update."
    lines = [reason]
    if record.get("error"):
        lines.append(str(record["error"]))
    if fault.get("detail") and fault["detail"] != record.get("error"):
        lines.append(str(fault["detail"]))
    if fault:
        details = [f"Error code: {fault.get('code', 'unknown')}"]
        if fault.get("stage") is not None:
            details.append(f"stage {fault['stage']}")
        if fault.get("status") is not None:
            details.append(f"status {fault['status']}")
        details.append(f"controller state: {fault.get('controller_state', 'unknown')}")
        lines.append("; ".join(details))
    if record.get("trace"):
        lines.append(f"Trace file: {record['trace']}")
    if record.get("record_saved") is False:
        lines.append("Could not save the failure details. Keep this message private and preserve the original journal.")
    if (state == "failed" and not record.get("session_started") and fault.get("controller_state") == "untouched"
            and fault.get("code") in ("preflight", "preflight-refused")):
        lines.append("The engine reports no firmware write in this attempt. Stop and investigate the refusal.")
    else:
        lines.append("Firmware may be incomplete. Keep the controller connected. Do not reset it. Preserve the update record and logs.")
        lines.append("Seek independent recovery advice once no update is running. Recovery may require Xbox Accessories on Windows and is not guaranteed.")
    lines.append("Do not retry with XPadZap. Firmware checks and installation are disabled.")
    return "\n".join(lines)


def version_direction(current, target):
    """'upgrade' / 'downgrade' / 'same' from the controller's version and the target's A.B.C ('' if unreadable).
    Both full (5.23.6) -> compared in full. If only the USB major.minor is known (5.23), only that part is compared."""
    try:
        c = tuple(int(x) for x in str(current).split("."))
        t = tuple(int(x) for x in str(target).split("."))
    except Exception:
        return ""
    n = min(len(c), len(t), 3)
    if n < 2:
        return ""
    c, t = c[:n], t[:n]
    return "upgrade" if t > c else "downgrade" if t < c else "same"


DIR_TEXT = {"upgrade": "Upgrade", "downgrade": "Downgrade", "same": "Reported version"}


# Pin the same names as known::MODELS. The engine rechecks the actual digest and layout.
ONE_S_FILES = {
    "5.23.6": "CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin",
    "3.1.1221": "CRET_045E_02EA_v_3_1_1221_0_h_jTiIiA-dTfNAZIUbSuoMSX27Ig0xbGGxBRXtY1vHBbg=.bin",
}

SERIES_FILE = "MERL_045E_0B12_v_5_23_6_0_h_jC-y7nRWRtQCHQCyi2rv6xtQpgikM6JG0r6lYE3A5pM=.bin"


def pinned_digest(name):
    return base64.urlsafe_b64decode(name.rsplit("_h_", 1)[1].removesuffix(".bin")).hex()


ONE_S_SHA256 = {version: pinned_digest(name) for version, name in ONE_S_FILES.items()}
SERIES_SHA256 = pinned_digest(SERIES_FILE)

# Manifest order, not the order of the GUI's diagnostic queries. See proto::known_one_s_target.
ONE_S_PLANS = {
    "5.23.6": ((4, "0x10027000", 0x7e000, "5.23.330"), (3, "0x10027000", 0x7e000, "5.23.6"),
               (2, "0x10005000", 0x22000, "5.23.6")),
    "3.1.1221": ((2, "0x10005000", 0x1e000, "3.1.1221"), (4, "0x10023000", 0x82000, "3.1.152"),
                 (3, "0x10023000", 0x82000, "3.1.1221")),
}


# Series uses a different manifest order even though both targets report 5.23.6.
SERIES_PLAN = ((2, "0x10005000", 0x22000, SERIES_TARGET), (4, "0x10027000", 0x7e000, "5.23.330"),
               (3, "0x10027000", 0x7e000, SERIES_TARGET))


def pinned_plan(device, version, name):
    if device == "045e:0b12" and version == SERIES_TARGET and name == SERIES_FILE:
        return SERIES_PLAN
    if (device == "045e:02ea" and isinstance(version, str) and version in ONE_S_PLANS
            and name == ONE_S_FILES[version]):
        return ONE_S_PLANS[version]
    return None


def matches_plan(stages, plan):
    return plan is not None and stages == [dict(stage=s, addr=a, bytes=n, version=v) for s, a, n, v in plan]


def known_manual(path, result):
    plan = pinned_plan(result.get("device"), result.get("version"), os.path.basename(path))
    return matches_plan(result.get("stages"), plan)


class FlashEvidence:
    """Check the update stream independently of the dashboard's progress estimates."""
    def __init__(self, source, target, model, filename):
        self.source, self.target = source, target
        self.model, self.filename = model, filename
        self.series = model == SERIES_MODEL
        self.same = source == target
        # Zero-based indices into the manifest. Series writes 4, 3, then 2;
        # stage_no and all readbacks still use manifest order (2, 4, 3).
        self.order = (1, 2, 0) if self.series else (0, 1, 2)
        self.plan = None
        self.sessions = self.completed = self.matched = self.blocks = 0
        self.waiting = self.verified = False

    def accept_plan(self, j):
        if self.plan:
            return False
        if self.series:
            if self.source != SERIES_SOURCE:
                return False
            code, digest = "MERL", SERIES_SHA256
            plan = pinned_plan("045e:0b12", self.target, self.filename)
        else:
            if self.source not in ONE_S_PLANS or self.target not in ONE_S_PLANS:
                return False
            code, digest = "CRET", ONE_S_SHA256[self.target]
            plan = pinned_plan("045e:02ea", self.target, self.filename)
        direction = "same version, different components" if self.same else version_direction(self.source, self.target)
        if (j.keys() != {"event", "model", "code", "file", "sha256", "from", "to", "direction", "unverified", "dry_run", "stages"}
                or (j["from"], j["to"], j["direction"]) != (self.source, self.target, direction)
                or (j["code"], j["model"], j["file"]) != (code, self.model, self.filename)
                or j["unverified"] is not self.series or j["dry_run"] is not False
                or j["sha256"] != digest or not matches_plan(j["stages"], plan)):
            return False
        self.plan = plan
        self.waiting = True
        return True

    def accept_result(self, j):
        if j.get("ok") is not True or j.get("restored") is not True or j.get("version") != self.target:
            return False
        if not self.plan:
            # api::flash bypasses the journal and all sessions when preflight already matches.
            return (not self.series and self.same and self.target in ONE_S_PLANS and j.get("unchanged") is True and j.get("dry_run") is False
                    and j.keys() == {"ok", "restored", "version", "unchanged", "dry_run"})
        # A block event can mean either skip or data. Both paths still require a commit.
        limit = sum(n // 4096 for _, _, n, _ in self.plan) if self.completed else 0
        return (self.verified and j.keys() == {"ok", "restored", "version", "verified", "unchanged", "sessions",
                                             "data_blocks", "commits_acknowledged"}
                and j["verified"] is True and j["unchanged"] is self.same
                and type(j["sessions"]) is int and j["sessions"] == self.sessions
                and type(j["commits_acknowledged"]) is int and j["commits_acknowledged"] == self.completed
                and type(j["data_blocks"]) is int and 0 <= j["data_blocks"] <= limit)

    def accept(self, j):
        if "event" not in j:
            return self.accept_result(j)
        if self.verified:
            return False
        ev = j["event"]
        if ev == "info":
            return (not self.waiting and (self.same or self.sessions > 0)
                    and j.keys() == {"event", "text"} and isinstance(j["text"], str))
        if ev == "plan":
            return self.accept_plan(j)
        if not self.plan:
            return False
        if ev == "session":
            if not (self.waiting and j.keys() == {"event", "n"} and type(j["n"]) is int and j["n"] == self.sessions + 1):
                return False
            self.sessions += 1
            self.waiting = False
            self.matched = self.blocks = 0
            return True
        if self.waiting:
            return False
        # On every return, prior matches must appear in plan order before any new blocks.
        count = len(self.plan)
        expected = count if self.same else self.completed
        if ev in ("matched", "block"):
            if self.matched >= count:
                return False
            if ev == "matched":
                if self.matched >= expected or j.keys() != {"event", "stage", "stage_no", "stage_count"}:
                    return False
                index = sorted(self.order[:expected])[self.matched]
            else:
                index = self.order[self.matched]
            if (type(j.get("stage_no")) is not int or j["stage_no"] != index + 1
                    or j.get("stage_count") != count or j.get("stage") != self.plan[index][0]):
                return False
            if ev == "matched":
                self.matched += 1
                return True
        if self.matched != expected:
            return False
        if ev == "verify":
            usb = self.target.rsplit(".", 1)[0]
            self.verified = (self.matched == count and j.get("ok") is True and j.get("restored") is True
                             and type(j.get("commits_acknowledged")) is int
                             and j == dict(event="verify", stages=count, usb_version=usb, expected=usb, ok=True,
                                           restored=True, commits_acknowledged=self.completed,
                                           parts=[dict(stage=s, version=v) for s, _, _, v in self.plan]))
            return self.verified
        if self.matched == count:
            return False
        total = self.plan[self.order[self.matched]][2] // 4096
        if ev == "block":
            if (j.keys() != {"event", "stage", "stage_no", "stage_count", "done", "total"}
                    or j["total"] != total or type(j["done"]) is not int or j["done"] != self.blocks + 1 or j["done"] > total):
                return False
            self.blocks += 1
            return True
        if ev == "waiting" and j.keys() == {"event", "text"} and isinstance(j["text"], str) and self.blocks in (0, total):
            # A restart-only BEGIN has no blocks or commit. Rust allows at most three.
            if self.blocks:
                self.completed += 1
            self.waiting = True
            return self.sessions - self.completed <= 3
        return False


class PadView(QWidget):
    """Draws the controller and lights up whatever is pressed or moved."""
    FACE = {"A": ("#3fb950", 0, 1), "B": ("#f85149", 1, 0), "X": ("#58a6ff", -1, 0), "Y": ("#d29922", 0, -1)}

    def __init__(self):
        super().__init__()
        self.state = {"buttons": [], "lx": 0, "ly": 0, "rx": 0, "ry": 0, "lt": 0, "rt": 0, "dx": 0, "dy": 0}
        self.setMinimumSize(460, 270)

    def set_state(self, st):
        self.state = st
        self.update()

    def paintEvent(self, _):
        p = QPainter(self)
        p.setRenderHint(QPainter.RenderHint.Antialiasing)
        w, h = self.width(), self.height()
        k = min(w / 460.0, h / 270.0)
        p.translate((w - 460 * k) / 2, (h - 270 * k) / 2)
        p.scale(k, k)
        st = self.state
        down = set(st["buttons"])
        edge, off, hot = QColor("#30363d"), QColor("#161b22"), QColor("#e67e22")
        f = p.font(); f.setPixelSize(12); p.setFont(f)

        def shape(name, x, y, rw, rh, label, round_=6):
            on = name in down
            p.setPen(QPen(hot if on else edge, 2))
            p.setBrush(QBrush(hot if on else off))
            p.drawRoundedRect(QRectF(x, y, rw, rh), round_, round_)
            p.setPen(QColor("#000" if on else "#8b949e"))
            p.drawText(QRectF(x, y, rw, rh), Qt.AlignmentFlag.AlignCenter, label)

        # triggers (fill shows how far they are pressed)
        for x, key, label in ((40, "lt", "LT"), (310, "rt", "RT")):
            p.setPen(QPen(edge, 2)); p.setBrush(QBrush(off)); p.drawRoundedRect(QRectF(x, 8, 110, 16), 5, 5)
            p.setPen(Qt.PenStyle.NoPen); p.setBrush(QBrush(hot)); p.drawRoundedRect(QRectF(x, 8, 110 * st[key], 16), 5, 5)
            p.setPen(QColor("#c9d1d9")); p.drawText(QRectF(x, 8, 110, 16), Qt.AlignmentFlag.AlignCenter, f"{label} {int(st[key] * 100)}%")
        shape("LB", 40, 30, 110, 22, "LB")
        shape("RB", 310, 30, 110, 22, "RB")

        def stick(cx, cy, vx, vy, name):
            on = name in down
            p.setPen(QPen(hot if on else edge, 3)); p.setBrush(QBrush(off)); p.drawEllipse(QRectF(cx - 36, cy - 36, 72, 72))
            p.setPen(Qt.PenStyle.NoPen); p.setBrush(QBrush(hot if on else QColor("#8b949e")))
            p.drawEllipse(QRectF(cx + vx * 26 - 10, cy + vy * 26 - 10, 20, 20))
            p.setPen(QColor("#8b949e")); p.drawText(QRectF(cx - 36, cy + 38, 72, 16), Qt.AlignmentFlag.AlignCenter, name)
        stick(110, 108, st["lx"], st["ly"], "LS")
        stick(290, 200, st["rx"], st["ry"], "RS")

        # d-pad
        cx, cy = 170, 200
        for dx, dy in ((0, -1), (0, 1), (-1, 0), (1, 0)):
            on = (dx and st["dx"] == dx) or (dy and st["dy"] == dy)
            p.setPen(QPen(hot if on else edge, 2)); p.setBrush(QBrush(hot if on else off))
            p.drawRoundedRect(QRectF(cx + dx * 24 - 11, cy + dy * 24 - 11, 22, 22), 4, 4)

        # face buttons
        for name, (col, dx, dy) in self.FACE.items():
            on = name in down
            x, y = 352 + dx * 26, 108 + dy * 26
            p.setPen(QPen(QColor(col), 2)); p.setBrush(QBrush(QColor(col) if on else off))
            p.drawEllipse(QRectF(x - 13, y - 13, 26, 26))
            p.setPen(QColor("#000" if on else col)); p.drawText(QRectF(x - 13, y - 13, 26, 26), Qt.AlignmentFlag.AlignCenter, name)

        # centre buttons
        shape("View", 160, 100, 58, 26, "View", 13)
        shape("Menu", 242, 100, 58, 26, "Menu", 13)
        shape("Guide", 203, 56, 54, 30, "Xbox", 15)
        p.end()


class PadTester(QDialog):
    """Live controller test with vibration, like the Xbox Accessories app."""

    def __init__(self, parent, core, selection):
        super().__init__(parent)
        self.setWindowTitle("Test Controller")
        self.buf = ""
        self.can_rumble = False
        self.failed = False
        self.closing = False
        v = QVBoxLayout(self)
        self.view = PadView()
        v.addWidget(self.view, 1)
        self.info = QLabel("Starting...")
        self.info.setWordWrap(True)
        self.info.setStyleSheet("color: #8b949e;")
        v.addWidget(self.info)
        row = QHBoxLayout()
        self.vib = QPushButton("Vibrate")
        self.left = QPushButton("Left motor")
        self.right = QPushButton("Right motor")
        close = QPushButton("Close")
        for b in (self.vib, self.left, self.right):
            b.setEnabled(False)
            row.addWidget(b)
        row.addStretch()
        row.addWidget(close)
        v.addLayout(row)
        self.vib.clicked.connect(lambda: self.rumble(52000, 52000))
        self.left.clicked.connect(lambda: self.rumble(52000, 0))
        self.right.clicked.connect(lambda: self.rumble(0, 52000))
        close.clicked.connect(self.close)
        self.proc = QProcess(self)
        self.proc.readyReadStandardOutput.connect(self.read)
        self.proc.finished.connect(self.ended)
        # A disconnect invalidates the selection. Never reconnect to a newly enumerated pad.
        self.proc.start(core, ["pad", "--device", selection])
        self.resize(520, 400)

    def rumble(self, strong, weak):
        if not self.can_rumble or self.closing:
            return
        cmd = json.dumps({"rumble": {"strong": strong, "weak": weak, "ms": 500}}) + "\n"
        self.proc.write(cmd.encode())

    def read(self):
        self.buf += bytes(self.proc.readAllStandardOutput()).decode("utf-8", "replace")
        while "\n" in self.buf:
            ln, self.buf = self.buf.split("\n", 1)
            try:
                j = json.loads(ln)
            except Exception:
                continue
            if "state" in j:
                self.view.set_state(j["state"])
            elif j.get("event") == "ready":
                self.can_rumble = j.get("rumble") is True
                for b in (self.vib, self.left, self.right):
                    b.setEnabled(self.can_rumble)
                log = getattr(self.parent(), "log", None)
                if callable(log):
                    log("Test Controller is reading the controller.")
                msg = f"Reading: {j.get('name', 'controller')}. Press buttons and move the sticks."
                if not self.can_rumble:
                    msg += " Vibration is not available on this connection."
                missing = [str(x) for x in (j.get("missing") or [])]
                if missing and callable(log):
                    log("Test Controller: some buttons are not reported by the driver.")
                if missing:
                    msg += " The system's driver does not report " + ", ".join(missing) + " for this controller, so those cannot light up here. Unplug it, plug it back in and open this window again."
                self.info.setText(msg)
            elif j.get("event") == "unmapped_key":
                log = getattr(self.parent(), "log", None)
                if callable(log):
                    log("Test Controller: received an unmapped button code.")
            elif j.get("event") == "rumble_failed":
                self.info.setText("The controller did not accept the vibration command: " + j.get("text", ""))
            elif "error" in j:
                text = str(j["error"])
                self.info.setText(text[:1].upper() + text[1:].rstrip(".") + ". Close this window and check the controller selection.")
                self.failed = True
                self.can_rumble = False
                detail = str(j.get("detail", ""))
                log = getattr(self.parent(), "log", None)
                if detail and callable(log):
                    log("Test Controller couldn't find the controller.")

    def ended(self, *_):
        if self.closing:
            return
        if not self.failed:
            self.info.setText("Controller input stopped. Close this window and check the controller selection.")
        self.can_rumble = False
        self.view.set_state({"buttons": [], "lx": 0, "ly": 0, "rx": 0, "ry": 0, "lt": 0, "rt": 0, "dx": 0, "dy": 0})
        for b in (self.vib, self.left, self.right):
            b.setEnabled(False)

    def stop_reader(self):
        if self.closing:
            return
        self.closing = True
        if self.proc.state() != QProcess.ProcessState.NotRunning:
            self.proc.write(b'{"quit":true}\n')
            if not self.proc.waitForFinished(500):
                self.proc.kill()
                self.proc.waitForFinished(500)

    def closeEvent(self, e):
        self.stop_reader()
        e.accept()


class XPadZapApp(QMainWindow):
    def __init__(self):
        super().__init__()
        self.setWindowTitle(APP_TITLE)
        self.resize(640, 600)

        # drawn as a shape, not a character, so it never depends on an emoji font being installed
        pixmap = QPixmap(64, 64)
        pixmap.fill(Qt.GlobalColor.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing)
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(QBrush(QColor("#f5a623")))
        painter.drawPolygon(QPolygonF([QPointF(37, 3), QPointF(13, 36), QPointF(29, 36),
                                       QPointF(25, 61), QPointF(51, 26), QPointF(35, 26)]))
        painter.end()
        self.setWindowIcon(QIcon(pixmap))

        self.devices = []
        self.check_proc = None
        self.fw_dir = ""
        self.status_proc = None
        self.pending_install = None
        self.dl_proc = None
        self.dl_buf = b""
        self.man_proc = None
        self.manual_result = None
        self.sig = None
        self.busy = False
        self.flash_proc = None
        self.pending_confirmation = None
        self.sleep_lock = None
        self.quit_after = False
        self.flash_confirmed = False
        self.stop_sent = False
        self.flash_buf = b""
        self.flash_enabled = False
        self.interrupted = None
        self.local_failure = None
        self.dialog_hold = False
        self.tester_open = False
        self.require_tester_choice = False
        self.tester_choice = None
        self.usb_error = ""

        self.setStyleSheet("""
            QMainWindow, QDialog, QMessageBox { background-color: #0b0e14; }
            QWidget { color: #c9d1d9; font-family: 'Segoe UI', sans-serif; font-size: 13px; }
            QGroupBox { border: 1px solid #30363d; border-radius: 8px; margin-top: 15px; font-weight: bold; color: #e67e22; }
            QGroupBox::title { subcontrol-origin: margin; left: 10px; padding: 0 5px; }
            QLineEdit { background-color: #161b22; border: 1px solid #30363d; padding: 6px; border-radius: 4px; color: #fff; }
            QPushButton { background-color: #e67e22; color: white; border-radius: 6px; padding: 8px 15px; font-weight: bold; border: 1px solid transparent; }
            QPushButton:hover { background-color: #f39c12; }
            QPushButton:pressed { background-color: #d35400; padding: 10px 13px; }
            QPushButton:disabled { background-color: #30363d; color: #8b949e; }
            QPushButton#startBtn { font-size: 16px; color: #000; background-color: #e67e22; }
            QPushButton#startBtn:hover { background-color: #f39c12; }
            QPushButton#startBtn:pressed { background-color: #d35400; padding-top: 10px; }
            QPushButton#startBtn:disabled { color: #fff; background-color: #30363d; }
            QPushButton#aboutBtn { background-color: #30363d; color: #c9d1d9; border-radius: 4px; padding: 4px 10px; font-weight: normal; }
            QPushButton#aboutBtn:hover { background-color: #4b535d; }
            QPushButton#aboutBtn:pressed { background-color: #21262d; }
            QPushButton.infoBtn { background-color: #30363d; color: #8b949e; border-radius: 10px; font-weight: bold; padding: 0; font-family: serif; }
            QPushButton.infoBtn:hover { background-color: #4b535d; color: #fff; }
            QComboBox { background-color: #161b22; border: 1px solid #30363d; padding: 5px; border-radius: 4px; color: #fff; min-width: 200px; }
            QComboBox QAbstractItemView { background-color: #161b22; selection-background-color: #e67e22; color: #fff; outline: 0; }
            QProgressBar { border: 1px solid #30363d; border-radius: 5px; text-align: center; background-color: #161b22; height: 14px; }
            QProgressBar::chunk { background-color: #e67e22; }
            QCheckBox { spacing: 8px; }
            QScrollArea { border: none; background: transparent; }
            QScrollArea > QWidget > QWidget { background: transparent; }
            QScrollBar:vertical { background: transparent; width: 10px; margin: 0; }
            QScrollBar::handle:vertical { background: #30363d; border-radius: 5px; min-height: 30px; }
            QScrollBar::handle:vertical:hover { background: #4b535d; }
            QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical { height: 0; }
            QScrollBar::add-page:vertical, QScrollBar::sub-page:vertical { background: transparent; }
        """)

        self.central = QWidget()
        self.setCentralWidget(self.central)
        self.layout = QVBoxLayout(self.central)

        # HEADER
        header_h = QHBoxLayout()
        header_h.setContentsMargins(5, 0, 5, 0)
        logo_lbl = QLabel("<span style='color:white;'>XPad</span><span style='color:#f5a623;'>Zap</span>"
                          "<span style='color:#c9d1d9; font-size:15px; letter-spacing:0;'>&nbsp;&nbsp;Series · Independent fork</span>")
        logo_lbl.setStyleSheet("font-size: 26px; font-weight: 900; font-family: 'Arial Black', 'Segoe UI Black', sans-serif; letter-spacing: -1px;")
        logo_lbl.setAlignment(Qt.AlignmentFlag.AlignLeft | Qt.AlignmentFlag.AlignVCenter)
        about_b = QPushButton("About")
        about_b.setObjectName("aboutBtn")
        about_b.setFixedWidth(70)
        about_b.clicked.connect(self.show_about)
        header_h.addWidget(logo_lbl)
        header_h.addStretch()
        self.beer_b = BeerButton()
        header_h.addWidget(self.beer_b)
        header_h.addSpacing(8)
        header_h.addWidget(about_b)
        self.layout.addLayout(header_h)
        self.stack = QStackedWidget()
        self.setup_page = QWidget()
        s_layout = QVBoxLayout(self.setup_page)
        s_layout.setContentsMargins(0, 0, 4, 0)
        self.flash_banner = QLabel("<div style='font-size: 17px;'>DO NOT UNPLUG THE CONTROLLER</div>"
                                   "<div style='font-size: 13px;'>DO NOT CLOSE THIS WINDOW OR PUT THE DEVICE TO SLEEP</div>"
                                   "<div style='font-size: 11px; font-weight: normal;'>The controller will restart several times. Wait for the final checks.</div>")
        self.flash_banner_base = self.flash_banner.text()
        self.flash_banner.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.flash_banner.setStyleSheet("background-color: #5c1111; color: #ffb4ae; border: 2px solid #f85149; border-radius: 6px; padding: 8px; font-weight: 900;")
        self.flash_banner.hide()
        
        self.resume_lbl = QLabel("")
        self.resume_lbl.setWordWrap(True)
        self.resume_lbl.setTextFormat(Qt.TextFormat.PlainText)
        self.resume_lbl.setStyleSheet("background-color: #3d2a0a; color: #e3b341; border: 1px solid #e3b341; border-radius: 6px; padding: 6px;")
        self.resume_lbl.hide()
        s_layout.addWidget(self.resume_lbl)
        self.test_banner = QPushButton("Early software, use at your own risk. Click to read.")
        self.test_banner.setCursor(Qt.CursorShape.PointingHandCursor)
        self.test_banner.setFlat(True)
        self.test_banner.setToolTip("Open the early software notice again")
        self.test_banner.setStyleSheet("QPushButton { background-color: #3d1d0a; color: #e67e22; border: 1px solid #e67e22; border-radius: 6px; padding: 3px 8px; font-weight: bold; text-align: center; }"
                                       "QPushButton:hover { background-color: #4d2610; }")
        self.test_banner.clicked.connect(self.early_software_popup)
        self.test_banner.hide()
        s_layout.addWidget(self.test_banner)

        # STEP 1: controller
        ctl_g = QGroupBox("Step 1: Controller")
        ctl_v = QVBoxLayout()
        ctl_h = QHBoxLayout()
        self.ctl_drop = QComboBox()
        self.ctl_drop.addItem("Looking for controllers...")
        self.ctl_drop.setPlaceholderText("Choose a controller...")
        self.ctl_drop.currentIndexChanged.connect(self.populate_versions)
        self.ctl_drop.activated.connect(self.choose_tester_controller)
        self.refresh_b = QPushButton("Refresh")
        self.refresh_b.clicked.connect(self.poll_status)
        ctl_h.addWidget(self.ctl_drop, 4)
        ctl_h.addWidget(self.refresh_b, 1)
        self.ctl_info = QLabel("Plug your Xbox controller in with a USB cable.")
        self.ctl_info.setWordWrap(True)
        self.ctl_info.setTextFormat(Qt.TextFormat.RichText)
        self.ctl_info.linkActivated.connect(lambda url: QDesktopServices.openUrl(QUrl(SETUP_URL)) if url == SETUP_URL else None)
        self.ctl_info.setStyleSheet("color: #8b949e;")
        ctl_v.addLayout(ctl_h)
        info_h = QHBoxLayout()
        self.test_b = QPushButton("Test Controller")
        self.test_b.setEnabled(False)
        self.test_b.setToolTip("Check the buttons, sticks, triggers and vibration")
        self.test_b.clicked.connect(self.open_tester)
        btn_v = QVBoxLayout()
        btn_v.setSpacing(6)
        btn_v.addWidget(self.test_b)
        btn_v.addStretch(1)
        info_h.addWidget(self.ctl_info, 1)
        info_h.addLayout(btn_v)
        ctl_v.addLayout(info_h)
        self.exact_lbl = QLabel("<a href='read' style='color:#e67e22;'>Check exact firmware</a> (restarts the controller and can interrupt input)")
        self.exact_lbl.setWordWrap(True)
        self.exact_lbl.setTextFormat(Qt.TextFormat.RichText)
        self.exact_lbl.setToolTip("Exact checks and probes reset the controller and can interrupt input. They don't write firmware or prove that an update is safe.")
        self.exact_lbl.linkActivated.connect(lambda _u: self.read_exact_now())
        self.exact_lbl.hide()
        ctl_v.addWidget(self.exact_lbl)
        self.perm_btn = QPushButton("Allow XPadZap to use the controller (one-time setup)")
        self.perm_btn.setToolTip("Installs a small USB permission file (70-xpadzap.rules) for your Xbox controllers. You will be asked for your password.")
        self.perm_btn.clicked.connect(self.install_udev_rules)
        self.perm_btn.hide()
        ctl_v.addWidget(self.perm_btn)
        ctl_g.setLayout(ctl_v)
        s_layout.addWidget(ctl_g)

        # STEP 2: firmware version
        fw_g = QGroupBox("Step 2: Firmware Version")
        self.fw_g = fw_g
        fw_v = QVBoxLayout()
        fw_h = QHBoxLayout()
        self.fw_drop = QComboBox()
        self.fw_drop.addItem("Waiting for a controller...")
        self.fw_drop.currentIndexChanged.connect(self.on_version_changed)
        self.dl_btn = QPushButton("Download")
        self.dl_btn.setEnabled(False)
        self.dl_btn.clicked.connect(self.start_download)
        self.dl_btn.setToolTip("Download this firmware from Microsoft's server and check its checksum")
        self.ctl_drop.setToolTip("Xbox controllers connected by USB cable")
        self.fw_drop.setToolTip("Firmware downloads listed for this model")
        self.fw_off = QLineEdit("Not used: you selected your own file in Step 3")
        self.fw_off.setReadOnly(True)
        self.fw_off.hide()
        fw_h.addWidget(self.fw_drop, 4)
        fw_h.addWidget(self.fw_off, 4)
        fw_h.addWidget(self.dl_btn, 1)
        self.fw_note = QLabel("Files come straight from Microsoft's servers and are checked before they can be used.")
        self.fw_note.setWordWrap(True)
        self.fw_note.setStyleSheet("color: #8b949e; font-size: 11px; font-weight: normal;")
        fw_v.addLayout(fw_h)
        fw_v.addWidget(self.fw_note)
        fw_g.setLayout(fw_v)
        s_layout.addWidget(fw_g)

        # STEP 3: advanced manual file
        man_g = QGroupBox("Step 3: Your Own Firmware File (Advanced)")
        man_v = QVBoxLayout()
        man_top = QHBoxLayout()
        self.man_cb = QCheckBox("Use my own .bin file instead (Danger!)")
        self.man_cb.setStyleSheet("color: #8b949e; font-weight: normal; font-size: 11px;")
        self.man_cb.stateChanged.connect(self.handle_manual_toggle)
        man_info_b = QPushButton("i")
        man_info_b.setFixedSize(20, 20)
        man_info_b.setProperty("class", "infoBtn")
        man_info_b.clicked.connect(self.show_manual_info)
        man_top.addWidget(self.man_cb)
        man_top.addWidget(man_info_b)
        man_top.addStretch()
        man_h = QHBoxLayout()
        self.man_input = QLineEdit()
        self.man_input.setPlaceholderText("Select a firmware .bin file...")
        self.man_input.setReadOnly(True)
        self.man_browse = QPushButton("Browse")
        self.man_browse.clicked.connect(self.browse_manual)
        man_h.addWidget(self.man_input)
        man_h.addWidget(self.man_browse)
        self.man_result = QLabel("")
        self.man_result.setWordWrap(True)
        self.man_result.setTextFormat(Qt.TextFormat.RichText)
        man_v.addLayout(man_top)
        man_v.addLayout(man_h)
        man_v.addWidget(self.man_result)
        man_g.setLayout(man_v)
        s_layout.addWidget(man_g)
        self.man_input.setEnabled(False)
        self.man_browse.setEnabled(False)
        self.man_result.hide()

        # STEP 4: safety
        safe_g = QGroupBox("Step 4: Safety")
        safe_v = QVBoxLayout()
        safe_h = QHBoxLayout()
        self.ack_cb = QCheckBox()
        self.ack_cb.stateChanged.connect(self.check_ready_state)
        self.ack_text = ("I understand this is early software. My controller could stop working permanently, and I accept the risk. "
                         "I will keep it plugged in and prevent interruptions.")
        self.ack_label = ClickLabel(self.ack_cb, self.ack_text)
        self.ack_label.setWordWrap(True)
        self.ack_label.setTextFormat(Qt.TextFormat.RichText)
        self.ack_label.setStyleSheet("font-weight: normal;")
        safe_info_b = QPushButton("i")
        safe_info_b.setFixedSize(20, 20)
        safe_info_b.setProperty("class", "infoBtn")
        safe_info_b.clicked.connect(self.show_risks)
        safe_h.addWidget(self.ack_cb, 0, Qt.AlignmentFlag.AlignTop)
        safe_h.addWidget(self.ack_label, 1)
        safe_h.addWidget(safe_info_b, 0, Qt.AlignmentFlag.AlignTop)
        safe_v.addLayout(safe_h)
        safe_g.setLayout(safe_v)
        s_layout.addWidget(safe_g)

        s_layout.addStretch(1)

        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.scroll.setFrameShape(QFrame.Shape.NoFrame)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.scroll.setWidget(self.setup_page)

        # PROGRESS PAGE (shown while the controller is being updated, like WinZapGo's dashboard)
        self.dash_page = QWidget()
        d_layout = QVBoxLayout(self.dash_page)
        d_layout.setContentsMargins(0, 0, 0, 0)
        d_layout.addWidget(self.flash_banner)
        d_layout.addStretch(1)
        self.dash_title = QLabel("")
        self.dash_title.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #e67e22;")
        d_layout.addWidget(self.dash_title)
        self.dev_lbl = QLabel("")
        self.dev_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.dev_lbl.setTextFormat(Qt.TextFormat.RichText)
        self.dev_lbl.setStyleSheet("font-size: 13px; color: #c9d1d9; margin-top: 4px;")
        d_layout.addWidget(self.dev_lbl)
        self.stage_lbl = QLabel("")
        self.stage_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.stage_lbl.setTextFormat(Qt.TextFormat.RichText)
        self.stage_lbl.setStyleSheet("font-size: 14px; margin-top: 10px;")
        d_layout.addWidget(self.stage_lbl)
        self.elapsed_lbl = QLabel("")
        self.elapsed_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.elapsed_lbl.setStyleSheet("color: #8b949e; font-size: 12px; margin-top: 8px;")
        d_layout.addWidget(self.elapsed_lbl)
        self.dash_test_b = QPushButton("Return to choose a controller to test")
        self.dash_test_b.clicked.connect(self.reset_ui)
        self.dash_test_b.hide()
        d_layout.addWidget(self.dash_test_b, 0, Qt.AlignmentFlag.AlignCenter)
        d_layout.addStretch(1)
        self.log_box = QTextEdit()
        self.log_box.setReadOnly(True)
        self.log_box.setStyleSheet("background-color: #0d1117; color: #c9d1d9; font-family: monospace; font-size: 11px; border: 1px solid #30363d;")
        self.log_box.hide()
        d_layout.addWidget(self.log_box, 2)

        self.stack.addWidget(self.scroll)
        self.stack.addWidget(self.dash_page)
        self.layout.addWidget(self.stack, 1)

        # STATUS + PROGRESS + MAIN BUTTON (always visible)
        status_h = QHBoxLayout()
        status_h.addWidget(QLabel(""), 1)
        self.status_lbl = QLabel("Ready")
        self.status_lbl.setTextFormat(Qt.TextFormat.PlainText)
        self.status_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.status_lbl.setWordWrap(True)
        status_h.addWidget(self.status_lbl, 4)
        right_h = QHBoxLayout()
        right_h.addStretch()
        self.term_btn = QPushButton("Show Log")
        self.term_btn.setStyleSheet("background: transparent; color: #8b949e; border: none; text-decoration: underline; font-weight: normal; font-size: 11px;")
        self.term_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.term_btn.hide()
        self.term_btn.clicked.connect(self.toggle_log)
        right_h.addWidget(self.term_btn)
        status_h.addLayout(right_h, 1)
        self.layout.addLayout(status_h)
        self.pbar = QProgressBar()
        self.layout.addWidget(self.pbar)
        self.start_b = QPushButton("Install Firmware")
        self.start_b.setObjectName("startBtn")
        self.start_b.setFixedHeight(50)
        self.start_b.clicked.connect(self.on_start_clicked)
        self.layout.addWidget(self.start_b)
        self.start_mode = "install"
        self.dot_timer = QTimer(self)
        self.dot_timer.timeout.connect(self.update_dots)
        self.dots = 0
        self._fitted = False
        self.stage_n = 0
        self.stage_cur = 0
        self.stage_pct = 0
        self.stage_progress = {}
        self.stage_matched = set()
        self.stage_ids = {}
        self.stage_failed = False

        # Same width for every button in the right-hand column so they line up across the steps.
        for b in (self.refresh_b, self.test_b, self.dl_btn, self.man_browse):
            b.setFixedWidth(150)
        for c in (self.ctl_drop, self.fw_drop):
            c.setSizeAdjustPolicy(QComboBox.SizeAdjustPolicy.AdjustToMinimumContentsLengthWithIcon)
            c.setMinimumContentsLength(18)
        self.ctl_info.setAlignment(Qt.AlignmentFlag.AlignTop | Qt.AlignmentFlag.AlignLeft)
        self.ctl_info.setMinimumHeight(self.ctl_info.fontMetrics().lineSpacing() * 2 + 4)

        self.setMinimumSize(620, 460)
        self.core = core_path()
        if not self.core:
            QTimer.singleShot(200, lambda: QMessageBox.critical(self, "Engine Missing",
                "The matching XPadZap Series engine was not found. See README.md for build and setup instructions."))
        self.timer = QTimer(self)
        self.timer.timeout.connect(self.poll_status)
        self.exact = {}          # dev_key -> most recent user-requested firmware check
        self.cat_info = {}
        self.timer.start(2000)
        self.poll_status()
        self.refresh_catalogue()
        self.check_ready_state()
        self.install_signal_guard()

    # ---------- log ----------
    def log(self, text):
        self.log_box.append(f"[{time.strftime('%H:%M:%S')}] {text}")
        try:   # Log summaries only, never engine error text, packet data, paths or confirmation details.
            with private_log("xpadzap.log") as lf:
                lf.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')} {text}\n")
        except Exception:
            pass
        self.log_box.verticalScrollBar().setValue(self.log_box.verticalScrollBar().maximum())

    def fit_window(self):
        """Once, at start: size the window so the setup page fits without a scrollbar, as far as the screen allows.
        After that the window is the user's; the setup page scrolls if it is made smaller."""
        if self._fitted:
            return
        self._fitted = True
        lay = self.setup_page.layout()
        w = max(self.scroll.viewport().width(), 300)
        content = lay.totalHeightForWidth(w) if lay.hasHeightForWidth() else self.setup_page.sizeHint().height()
        want = content + (self.height() - self.scroll.viewport().height())
        scr = self.screen()
        avail = scr.availableGeometry().height() if scr else 800
        want = max(self.minimumHeight(), min(want, avail - 90))
        if want != self.height():
            self.resize(self.width(), want)

    def grow_window(self):
        """Make the window taller (never shorter) so the whole setup page is visible, as far as the screen allows."""
        lay = self.setup_page.layout()
        w = max(self.scroll.viewport().width(), 300)
        content = lay.totalHeightForWidth(w) if lay.hasHeightForWidth() else self.setup_page.sizeHint().height()
        want = content + (self.height() - self.scroll.viewport().height())
        scr = self.screen()
        avail = scr.availableGeometry().height() if scr else 800
        want = min(want, avail - 90)
        if want > self.height():
            self.resize(self.width(), want)

    def toggle_log(self):
        if self.log_box.isHidden():
            self.log_box.show()
            self.term_btn.setText("Hide Log")
        else:
            self.log_box.hide()
            self.term_btn.setText("Show Log")

    def on_start_clicked(self):
        if self.start_mode == "return":
            self.reset_ui()
        elif self.start_mode == "install":
            self.start_install()

    def update_dots(self):
        self.dots = (self.dots + 1) % 4
        self.start_b.setText(f"UPDATE IN PROGRESS{'.' * self.dots}")
        secs = int(time.time() - getattr(self, "upd_t0", time.time()))
        self.elapsed_lbl.setText(f"Time so far: {secs // 60}:{secs % 60:02d} · Keep this computer awake.")

    def render_stages(self):
        rows = []
        # Keep manifest indices as keys, but display the actual write order.
        for step, index in enumerate(self.flash_evidence.order[:self.stage_n], 1):
            i = index + 1
            label = f"Part {step} of {self.stage_n}"
            if i in self.stage_ids:
                label += f" (stage {self.stage_ids[i]})"
            if i == self.stage_cur and self.stage_failed:
                rows.append(f"<b style='color:#FF4444;'>✗ {label}: stopped</b>")
            elif i in self.stage_matched:
                rows.append(f"<span style='color:#9cc9ff;'>• {label}: version matched</span>")
            elif i == self.stage_cur:
                rows.append(f"<b style='color:#e67e22;'>▶ {label}: {self.stage_pct}%</b>")
            elif self.stage_failed:
                rows.append(f"<span style='color:#8b949e;'>○ {label}: not verified</span>")
            elif i in self.stage_progress:
                rows.append(f"<span style='color:#8b949e;'>○ {label}: awaiting check</span>")
            else:
                rows.append(f"<span style='color:#8b949e;'>○ {label}: waiting</span>")
        self.stage_lbl.setText("<br>".join(rows))

    def reset_ui(self):
        """Back from the progress page to the setup page (same as WinZapGo's 'Click to Return')."""
        self.dot_timer.stop()
        self.dash_test_b.hide()
        self.stack.setCurrentIndex(0)
        self.scroll.verticalScrollBar().setValue(0)
        self.start_mode = "install"
        # The completion report does not identify a current USB enumeration.
        self.require_tester_choice = self.local_failure is None
        self.tester_choice = None
        if self.require_tester_choice and self.devices:
            self.ctl_drop.setCurrentIndex(-1)
        self.ack_cb.setChecked(False)   # must be accepted again for every update
        self.start_b.setStyleSheet("")
        self.start_b.setText("Install Firmware")
        self.start_b.setEnabled(True)
        self.pbar.setValue(0)
        self.status_lbl.setText("Update unresolved. See warning above." if self.interrupted else "Ready")
        self.log_box.hide()
        self.term_btn.setText("Show Log")
        self.term_btn.hide()
        self.flash_banner.hide()
        self.sig = None
        self.check_ready_state()
        self.poll_status()

    # ---------- engine calls ----------
    def refresh_catalogue(self):
        """Asks Microsoft for the current firmware list (the engine keeps a copy for offline use)."""
        if not self.core:
            return
        p = QProcess(self)
        p.finished.connect(lambda *_: self.refresh_done(p))
        p.start(self.core, ["refresh"])
        self.refresh_proc = p

    def refresh_done(self, p):
        out = bytes(p.readAllStandardOutput()).decode("utf-8", "replace").strip()
        p.deleteLater()
        try:
            j = json.loads(out.splitlines()[-1])
        except Exception:
            j = {}
        if j.get("ok"):
            self.log("Received the firmware list from Microsoft.")
        else:
            self.log("Couldn't reach Microsoft's firmware list. Using the "
                     + ("last saved list." if j.get("source") == "cached" else "built-in list."))
        self.sig = None
        self.poll_status()

    def poll_status(self):
        if self.quit_after or not self.core or self.busy or self.check_proc is not None:
            return
        if self.status_proc is not None:
            return
        p = QProcess(self)
        p.finished.connect(lambda *_: self.status_done(p))
        p.errorOccurred.connect(lambda err: self.status_done(p) if err == QProcess.ProcessError.FailedToStart else None)
        self.status_proc = p
        p.start(self.core, ["status"])

    def update_interruption(self, data):
        """Only a compatible status with an explicit null can clear an engine stop."""
        intr = data.get("interrupted")
        known_record = isinstance(intr, dict) and intr.get("state") in ("running", "failed", "unverified", "unknown")
        # Older engines lack the Series confirmation contract or could ignore --device.
        compatible = (data.get("version") == APP_VERSION and type(data.get("flash_enabled")) is bool
                      and type(data.get("protocol")) is int and data["protocol"] == ENGINE_PROTOCOL
                      and "interrupted" in data and (intr is None or known_record))
        if compatible:
            self.interrupted = intr or self.local_failure
        elif not self.interrupted:
            self.interrupted = self.local_failure or {"state": "unknown", "error": "Update journal status is unavailable."}
        if self.interrupted:
            message = stop_message(self.interrupted)
            if self.local_failure and self.interrupted is not self.local_failure:
                local = stop_message(self.local_failure)
                if local != message:
                    message += "\n\nThis window's last attempt:\n" + local
            self.resume_lbl.setText(message)
            if self.start_mode == "install":
                self.status_lbl.setText("Update unresolved. See warning above.")
        elif self.status_lbl.text().startswith("Update unresolved"):
            self.status_lbl.setText("Ready")
        self.resume_lbl.setVisible(bool(self.interrupted))
        return compatible

    def status_done(self, p):
        try:
            out = bytes(p.readAllStandardOutput())
        except RuntimeError:
            return   # the window was closed while this check was still finishing
        p.deleteLater()
        pending = None
        if p is self.status_proc:
            self.status_proc = None
            pending, self.pending_install = self.pending_install, None
        try:
            data = engine_object(out.decode("utf-8"))
            if (p.exitCode() != 0 or p.exitStatus() != QProcess.ExitStatus.NormalExit
                    or not isinstance(data.get("devices"), list) or not all(isinstance(d, dict) for d in data["devices"])):
                raise ValueError("invalid status")
            devices = data["devices"]
            if (not all(valid_status_device(d) for d in devices)
                    or not isinstance(data.get("usb_error", ""), str) or not isinstance(data.get("catalogue", {}), dict)
                    or not isinstance(data.get("fw_dir", ""), str)
                    or len({(d["bus"], d["address"]) for d in devices}) != len(devices)):
                raise ValueError("invalid or ambiguous USB selection")
            self.status_fails = 0
        except Exception:
            self.flash_enabled = False
            self.update_interruption({})
            self.perm_btn.hide()
            self.exact.clear()
            self.sig = None
            self.ack_cb.setChecked(False)
            self.status_fails = getattr(self, "status_fails", 0) + 1
            self.check_ready_state()
            if self.status_fails == 1:
                self.ctl_info_tpl = "Controller status unavailable. Firmware checks and installation are disabled."
                self.spin_tick(reset=True)
            if self.status_fails == 3:
                self.log(f"The XPadZap engine did not answer (exit code {p.exitCode()}).")
                self.ctl_info_tpl = "<span style='color:#FF4444;'>The Series engine isn't responding. Check the matching fork build and permissions to run it.</span>"
                self.spin_tick(reset=True)
            return
        self.fw_dir = data.get("fw_dir", "")
        override = os.environ.get("XPADZAP_CORE")
        selected = getattr(sys, "frozen", False) or (override and self.core == os.path.abspath(override))
        compatible = self.update_interruption(data)
        self.flash_enabled = bool(selected) and compatible and data["flash_enabled"]
        if self.flash_enabled and self.test_banner.isHidden():
            self.test_banner.show()
            self.setWindowTitle(APP_TITLE)
        self.usb_error = data.get("usb_error", "")
        self.devices = data.get("devices", [])
        # a missing driver is only reported once it has been missing on 3 checks in a row (the system loads xpad a moment after plug-in)
        self._nodrv = (getattr(self, "_nodrv", 0) + 1) if any(x.get("driver_missing") for x in self.devices) else 0
        self.cat_info = data.get("catalogue", {}) or {}
        d = self.devices[0] if len(self.devices) == 1 else None
        ex = self.exact.get(dev_key(d)) if d else None
        if (self.interrupted or self.usb_error or not ex or not d.get("readable") or d.get("driver_missing") is not False
                or ex.get("address", d["address"]) != d["address"]):
            self.exact.clear()
            self.ack_cb.setChecked(False)
        else:
            ex["address"] = d["address"]
            if not self.flash_enabled or not confirmation_candidate(d):
                ex.pop("identity", None)
                self.ack_cb.setChecked(False)
        sig = json.dumps([self.devices, self.usb_error, self.flash_enabled, self.interrupted,
                          [self.cat_info.get("source"), self.cat_info.get("version")], self._nodrv >= 3], sort_keys=True)
        if sig != self.sig:
            self.sig = sig
            self.populate_controllers()
        else:
            self.check_ready_state()
        if not self._fitted:
            QTimer.singleShot(0, self.fit_window)
        if pending and not self.quit_after:
            deadline, consent = pending
            now = consent_time()
            if now is not None and now <= deadline and QApplication.activeModalWidget() is None:
                self.install_confirmed(*consent)
            else:
                self.ack_cb.setChecked(False)
                self.check_ready_state()

    def populate_controllers(self):
        prev = self.ctl_drop.currentData()
        if self.usb_error and not self.devices:
            self.log("USB discovery failed.")
        elif not self.devices:
            self.log("No controller connected.")
        else:
            self.log(f"Controllers found: {len(self.devices)}.")
        self.ctl_drop.blockSignals(True)
        self.ctl_drop.clear()
        for d in self.devices:
            show_usb = self.require_tester_choice or sum(1 for x in self.devices if x["name"] == d["name"]) > 1
            label = f"{d['name']} (USB {d['bus']}:{d['address']})" if show_usb else d["name"]
            self.ctl_drop.addItem(label, f"{d['bus']}:{d['address']}")
        if not self.devices:
            self.ctl_drop.addItem("No controller found." if self.interrupted else "No controller found. Plug one in with a cable.")
        idx = self.ctl_drop.findData(prev) if prev else -1
        if self.require_tester_choice and self.devices:
            if idx < 0 or self.tester_choice != device_selection(self.devices[idx]):
                self.tester_choice = None
                idx = -1
        elif idx < 0:
            idx = 0
        self.ctl_drop.setCurrentIndex(idx)
        self.ctl_drop.blockSignals(False)
        self.populate_versions()

    def current_device(self):
        key = self.ctl_drop.currentData()
        for d in self.devices:
            if f"{d['bus']}:{d['address']}" == key:
                return d
        return None

    def offer_direction(self, d, o):
        full = self.full_version(d)
        return version_direction(full, o["version"]) if full else o["direction"]

    def populate_versions(self):
        d = self.current_device()
        prev = self.fw_drop.currentData()
        self.fw_drop.blockSignals(True)
        self.fw_drop.clear()
        info = []
        series = d is not None and series_1914(d)
        series_ack = " <b>I have independent recovery available for this experimental Series 1914 upgrade.</b>"
        self.ack_label.setText(self.ack_text + (series_ack if series else ""))
        self.fw_note.setText("Series 1914 · Only the original Microsoft MERL 5.23.6 file is supported. No downgrade, reinstall or recovery."
                             if series else "Files come straight from Microsoft's servers and are checked before they can be used.")
        if self.usb_error and not self.devices:
            info.append(f"<span style='color:#FF4444;'>XPadZap can't use USB: {html.escape(self.usb_error)}</span>")
        need_perm = bool(not self.interrupted and d and not d["readable"] and d.get("code") and d["level"] != "unsupported")
        self.perm_btn.setVisible(need_perm)
        if need_perm and not getattr(self, "_grew_for_perm", False):
            self._grew_for_perm = True   # the setup message makes the page taller than the window was fitted for: grow once, never shrink
            QTimer.singleShot(0, self.grow_window)
        if d is None:
            self.fw_drop.addItem("Waiting for a controller...")
            if not self.usb_error and not self.interrupted:
                info.append("Choose a controller in Step 1 before testing." if self.devices else "Plug your Xbox controller in with a USB cable.")
        else:
            full = self.full_version(d)
            ex = self.exact.get(dev_key(d)) or {}
            shown = f"Reported firmware {full}" if full else f"USB firmware {d['firmware']} (rounded)"
            info.append(f"{shown} &nbsp;|&nbsp; USB {d['vid']}:{d['pid']}")
            if ex.get("pending"):
                info.append("<span style='color:#e67e22;'>Checking controller firmware{SPIN}</span>")
            if need_perm:
                info.append("<span style='color:#FF4444;'>XPadZap isn't allowed to talk to this controller yet. Click the button below. If this message is still there afterwards, unplug the controller and plug it back in.</span>")
            if d.get("driver_missing") and getattr(self, "_nodrv", 0) >= 3:
                info.append("<span style='color:#f0b429;'>This system has no Xbox controller driver loaded (xpad or xone). The controller can be seen on USB, but reading and updating may not work, and Test Controller cannot. Some live USB images are built this way.</span>")
            if d["level"] == "unsupported":
                info.append("XPadZap can't update this type of controller yet.")
            elif series:
                info.append("<span style='color:#f0b429;'>Series 1914 · experimental upgrade only: 5.9.2709 → 5.23.6.</span>")
                if not supported_series(d):
                    info.append("Installation disabled: a matching Series 1914 on Linux is required.")
                elif full == SERIES_TARGET and not ex.get("unfinished"):
                    info.append("All three components report the target versions. No reinstall is available.")
                elif not confirmation_candidate(d):
                    info.append("USB 5.9 is required to start. A rounded USB version cannot confirm completion.")
                elif self.flash_enabled and not self.interrupted:
                    info.append("Have independent recovery available. Even a restart can leave sticks and triggers unusable.")
            elif d["level"] != "verified":
                info.append("<span style='color:#f0b429;'>Updates are disabled for this unverified model.</span>")
            if not self.flash_enabled:
                info.append("<span style='color:#f0b429;'>This engine cannot install firmware.</span>")
            elif confirmation_candidate(d) and not self.interrupted:
                if not ex:
                    info.append("Installation requires an exact firmware check and return of the input device.")
                elif "protection_unavailable" in ex:
                    info.append(f"{STORAGE_WARNING} <a href='{SETUP_URL}'>Setup instructions</a>")
                elif full and not ex.get("unfinished") and not ex.get("identity"):
                    info.append("Installation disabled: the engine could not confirm a stable USB port and readable serial number.")
            if ex.get("failed"):
                info.append(f"<span style='color:#FF4444;'>Firmware check failed: {html.escape(ex['error'])}. Installation disabled.</span>")
            if ex.get("parts"):
                info.append(", ".join(f"stage {x['stage']}: {x['version']}" for x in ex["parts"]))
            if ex.get("restored") is True:
                info.append("Input device returned after the check.")
            if ex.get("unfinished"):
                info.append("<span style='color:#FF4444;'>Unrecognized or inconsistent component versions. Stop; do not install firmware.</span>")
            if len(self.devices) > 1 and not self.interrupted:
                info.append("<span style='color:#f0b429;'>More than one controller is connected. Unplug the others first.</span>")
            offers = d["offers"]
            if series:
                offers = [o for o in offers if o["file"] == SERIES_FILE and o["version"] == SERIES_TARGET]
            offers = sorted(offers, key=lambda o: [int(x) for x in o["version"].split(".")], reverse=True)
            dirs = {o["file"]: self.offer_direction(d, o) for o in offers}
            newest_v = offers[0]["version"] if offers else ""
            if not d.get("downgrade", False):
                if any(dirs[o["file"]] == "downgrade" for o in offers):
                    info.append("<span style='color:#8b949e;'>Going back to older firmware is not offered by this model.</span>")
                offers = [o for o in offers if dirs[o["file"]] == "upgrade" or (dirs[o["file"]] == "same" and o["version"] == newest_v)]
            if offers and not (series or self.interrupted or ex.get("failed") or ex.get("unfinished")):
                newest = offers[0]
                nd = dirs[newest["file"]]
                if nd == "upgrade":
                    info.append(f"<span style='color:#f0b429;'>A newer firmware is available: <b>{newest['version']}</b>.</span>")
                elif nd == "same" and not full:
                    info.append(f"<span style='color:#8b949e;'>Latest listed firmware: {newest['version']}. Exact version not checked.</span>")
                elif nd == "same":
                    info.append(f"<span style='color:#3ecf8e;'>Reported version matches the latest listed firmware ({newest['version']}).</span>")
                elif nd == "downgrade":
                    info.append("<span style='color:#8b949e;'>This is newer than any version XPadZap knows about.</span>")
            for o in offers:
                dr = dirs[o["file"]]
                tag = DIR_TEXT.get(dr, "") if (dr != "same" or full) else ""
                if (self.interrupted or not confirmation_candidate(d) or not self.flash_enabled
                        or not pinned_plan(f"{d['vid']}:{d['pid']}", o["version"], o["file"]) or (full and not ex.get("identity"))):
                    tag = "Download only"
                elif ex.get("unfinished") or ex.get("failed"):
                    tag = "Not verified"
                elif series:
                    tag = "Experimental upgrade" if confirmed_source(d, ex) else "Exact check required"
                state = "" if o["downloaded"] else (" (damaged, download again)" if o["corrupt"] else " (download needed)")
                o = dict(o); o["direction"] = dr
                self.fw_drop.addItem(f"{o['version']} - {tag}{state}" if tag else f"{o['version']}{state}", o)
            if not offers:
                self.fw_drop.addItem("No firmware versions listed for this controller" if not d["offers"] else "No eligible firmware listed")
        idx = -1
        if isinstance(prev, dict):
            for i in range(self.fw_drop.count()):
                dd = self.fw_drop.itemData(i)
                if isinstance(dd, dict) and dd["file"] == prev["file"]:
                    idx = i
        self.fw_drop.setCurrentIndex(idx if idx >= 0 else 0)
        self.fw_drop.blockSignals(False)
        self.ctl_info_tpl = "<br>".join(info)
        self.spin_tick(reset=True)
        self.ctl_info.setToolTip("")
        self.on_version_changed()

    def current_offer(self):
        o = self.fw_drop.currentData()
        return o if isinstance(o, dict) else None

    def apply_manual_mode(self):
        """Own-file mode: Step 2 is switched off visibly, so nobody thinks the listed version is what will be installed."""
        on = self.man_cb.isChecked()
        self.fw_g.setEnabled(not on)
        self.fw_g.setTitle("Step 2: Firmware Version (not used)" if on else "Step 2: Firmware Version")
        self.fw_drop.setVisible(not on)
        self.fw_off.setVisible(on)
        if on:
            self.dl_btn.setText("Not used")
            self.dl_btn.setEnabled(False)

    def on_version_changed(self):
        if self.man_cb.isChecked():
            self.apply_manual_mode()
            self.check_ready_state()
            return
        self.apply_manual_mode()
        o = self.current_offer()
        self.dl_btn.setEnabled(bool(o) and not self.busy and not o["downloaded"])
        self.dl_btn.setText("Downloaded" if o and o["downloaded"] else ("Download again" if o and o["corrupt"] else "Download"))
        self.check_ready_state()

    # ---------- download ----------
    def start_download(self):
        o = self.current_offer()
        if (not o or not self.core or not self.idle() or self.start_mode != "install"
                or self.man_cb.isChecked() or o.get("downloaded") is not False):
            return
        self.busy = True
        self.dl_error = ""
        self.dl_ok = False
        self.dl_buf = b""
        self.dl_btn.setEnabled(False)
        self.set_locked(True)
        self.pbar.setValue(0)
        self.status_lbl.setText(f"Downloading firmware {o['version']}...")
        self.log("Downloading the selected firmware.")
        self.dl_next = 25
        p = QProcess(self)
        p.readyReadStandardOutput.connect(lambda: self.dl_read(p))
        p.finished.connect(lambda *_: self.dl_finished(p))
        p.errorOccurred.connect(lambda err: self.dl_finished(p) if err == QProcess.ProcessError.FailedToStart else None)
        self.dl_proc = p
        p.start(self.core, ["download", o["file"]])
        self.check_ready_state()

    def set_locked(self, locked):
        for w in (self.ctl_drop, self.fw_drop, self.refresh_b, self.man_cb, self.start_b, self.test_b):
            w.setEnabled(not locked)
        if not locked:
            self.apply_manual_mode()
            self.check_ready_state()

    def dl_read(self, p):
        self.dl_buf += bytes(p.readAllStandardOutput())
        while b"\n" in self.dl_buf:
            ln, self.dl_buf = self.dl_buf.split(b"\n", 1)
            try:
                j = engine_object(ln.decode("utf-8"))
            except (ValueError, RecursionError):
                j = {}
            if "error" in j:
                self.dl_error = str(j["error"] or "Download failed.")
            elif not self.dl_ok and j.keys() == {"ok"} and j["ok"] is True:
                self.dl_ok = True
            elif (not self.dl_ok and j.keys() == {"done", "total"} and type(j["done"]) is int and type(j["total"]) is int
                  and 0 <= j["done"] <= 16 * 1024 * 1024 and (j["total"] == 0 or j["total"] >= j["done"])):
                if not j["total"]:
                    continue  # HTTP response without Content-Length
                pct = min(99, 100 * j["done"] // j["total"])
                self.pbar.setValue(pct)
                if pct >= self.dl_next:
                    self.log(f"  {pct}% ({j['done'] // 1024} KB of {j['total'] // 1024} KB)")
                    self.dl_next = pct + 25
            else:
                self.dl_error = "Invalid download response from the engine."

    def dl_finished(self, p):
        self.dl_read(p)
        ok = (self.dl_ok and not self.dl_error and not self.dl_buf and p.exitCode() == 0
              and p.exitStatus() == QProcess.ExitStatus.NormalExit)
        p.deleteLater()
        self.dl_proc = None
        self.busy = False
        if self.quit_after:
            return
        self.set_locked(False)
        if ok:
            self.pbar.setValue(100)
            self.status_lbl.setText("Download finished and checked.")
            self.log("Download complete. Checksum matches the file name. Saved to the firmware folder.")
        else:
            self.pbar.setValue(0)
            self.status_lbl.setText("Download failed.")
            self.log("Download failed.")
            QMessageBox.critical(self, "Download Failed", self.dl_error or "The engine did not confirm the download.")
        self.sig = None
        self.poll_status()

    # ---------- manual file ----------
    def handle_manual_toggle(self):
        on = self.man_cb.isChecked()
        if on:
            box = QMessageBox(self)
            box.setIcon(QMessageBox.Icon.Warning)
            box.setWindowTitle("Advanced: Your Own Firmware File")
            box.setTextFormat(Qt.TextFormat.RichText)
            box.setText("<b>Only use this if you know exactly what you are doing.</b><br><br>"
                "A wrong or damaged firmware file can stop a controller working. XPadZap checks the file, but it can't make a bad file safe. "
                "Use only the original Microsoft file with its original name. For Series 1914, only MERL 5.23.6 is eligible.<br><br>" + DISCLAIMER)
            okb = box.addButton("I understand", QMessageBox.ButtonRole.AcceptRole)
            esc = box.addButton(QMessageBox.StandardButton.Cancel)
            esc.hide()                     # closing the window (or Esc) counts as changing your mind
            box.setEscapeButton(esc)
            box.setDefaultButton(okb)
            box.exec()
            r = QMessageBox.StandardButton.Yes if box.clickedButton() is okb else QMessageBox.StandardButton.No
            if r != QMessageBox.StandardButton.Yes:
                self.man_cb.blockSignals(True)
                self.man_cb.setChecked(False)
                self.man_cb.blockSignals(False)
                on = False
        self.man_input.setEnabled(on)
        self.man_browse.setEnabled(on)
        self.apply_manual_mode()
        if not on:
            self.on_version_changed()
        if not on:
            self.man_proc = None
            self.manual_result = None
            self.man_input.clear()
            self.man_result.setText("")
            self.man_result.hide()
        self.check_ready_state()

    def browse_manual(self):
        start = os.path.expanduser("~/Downloads")
        f, _ = QFileDialog.getOpenFileName(self, "Select firmware file", start, "Firmware (*.bin)")
        if not f or not self.core or not self.man_cb.isChecked():
            return
        self.manual_result = None
        self.man_input.setText(f)
        self.man_result.setText("Checking the file...")
        self.man_result.show()
        self.check_ready_state()
        p = QProcess(self)
        self.man_proc = p
        p.finished.connect(lambda *_: self.manual_done(p, f))
        p.errorOccurred.connect(lambda err: self.manual_done(p, f) if err == QProcess.ProcessError.FailedToStart else None)
        p.start(self.core, ["manual", f])

    def manual_done(self, p, path):
        p.deleteLater()
        if p is not self.man_proc:
            return
        self.man_proc = None
        if not self.man_cb.isChecked() or self.man_input.text() != path:
            return
        try:
            r = engine_object(bytes(p.readAllStandardOutput()).decode("utf-8"))
            if type(r.get("ok")) is not bool or not isinstance(r.get("notes", []), list):
                raise ValueError("invalid manual file response")
            if r["ok"] and (p.exitCode() or p.exitStatus() != QProcess.ExitStatus.NormalExit or r.get("error")):
                raise ValueError("failed manual file check")
            if r["ok"] and not known_manual(path, r):
                r = {"ok": False, "notes": ["Not a supported firmware file and layout for this model."], "stages": []}
        except ValueError:
            r = {"ok": False, "notes": ["The engine did not return a valid file check."], "stages": []}
        self.manual_result = dict(r, path=path)
        self.log("Manual file check: " + ("usable" if r.get("ok") else "NOT usable"))
        col = "#3ecf8e" if r.get("ok") else "#FF4444"
        head = "File checks passed. This does not authorize installation." if r.get("ok") else "This file cannot be used."
        txt = f"<span style='color:{col};'><b>{head}</b></span>"
        if r.get("version"):
            txt += f"<br>For device {html.escape(str(r.get('device', '?')))}, firmware {html.escape(str(r['version']))}"
        for n in r.get("notes", []):
            txt += f"<br><span style='color:#8b949e;'>- {html.escape(str(n))}</span>"
        self.man_result.setText(txt)
        self.check_ready_state()

    # ---------- USB permission (one-time setup) ----------
    def install_udev_rules(self):
        """Writes the USB permission rule into /etc/udev/rules.d with the system's own password prompt (pkexec)."""
        if self.interrupted:
            return
        if os.path.exists("/etc/NIXOS"):
            QMessageBox.information(self, "USB Permission",
                "NixOS keeps its USB rules in your system configuration. Add this to <b>services.udev.extraRules</b>, rebuild, then replug the controller:"
                f"<br><br><code>{html.escape(udev_rule_text(False).splitlines()[-1])}</code>")
            return
        import tempfile
        fd, tmp = tempfile.mkstemp(prefix="xpadzap-rule-", suffix=".rules")
        with os.fdopen(fd, "w") as f:
            f.write(udev_rule_text())
        os.chmod(tmp, 0o644)
        if not shutil.which("pkexec"):
            QMessageBox.information(self, "USB Permission",
                "Open a terminal and run this, then unplug the controller and plug it back in:<br><br>"
                f"<code>sudo install -m 0644 {html.escape(tmp)} /etc/udev/rules.d/{UDEV_RULE_NAME} &amp;&amp; sudo udevadm control --reload &amp;&amp; "
                "sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=045e</code>")
            return
        self.perm_btn.setEnabled(False)
        p = QProcess(self)
        p.setProcessEnvironment(qprocess_system_env())
        p.finished.connect(lambda code, _st: self.udev_done(p, code, tmp))
        self.log("Asking for permission to install the USB rule...")
        p.start("pkexec", ["sh", "-c", UDEV_APPLY_CMD, "sh", tmp])
        self.perm_proc = p

    def udev_done(self, p, code, tmp):
        err = bytes(p.readAllStandardError()).decode("utf-8", "replace").strip()
        p.deleteLater()
        self.perm_proc = None
        self.perm_btn.setEnabled(True)
        try:
            os.remove(tmp)
        except OSError:
            pass
        if self.quit_after:
            return
        if code == 0:
            self.log("USB permission installed.")
            QMessageBox.information(self, "USB Permission Installed", "Done. XPadZap will check the controller now. If Step 1 still says it isn't allowed to talk to the controller after a few seconds, unplug it and plug it back in.")
            self.poll_status()
            return
        self.log(f"USB permission was not installed (code {code}).")
        if code in (126, 127):
            extra = ""
            if is_steamos():
                extra = ("<br><br>On a Steam Deck you need a password first: open Konsole (Desktop Mode), type <b>passwd</b> and press Enter, "
                         "choose a password, then try again.")
            QMessageBox.warning(self, "USB Permission Not Installed",
                                "The password was not accepted or the request was cancelled, so nothing was changed." + extra)
        else:
            QMessageBox.warning(self, "USB Permission Not Installed",
                                "Something went wrong, so nothing was changed.<br><br>" + html.escape(err or f"exit code {code}"))

    # ---------- readiness + install ----------
    def idle(self):
        return not (self.quit_after or self.busy or self.check_proc or self.flash_proc or self.sleep_lock
                    or self.dl_proc or self.status_proc or self.tester_open or self.dialog_hold)

    def can_check_firmware(self, d):
        return bool(self.core and self.idle() and self.start_mode == "install" and not self.interrupted
                    and not self.usb_error and not getattr(self, "status_fails", 0) and len(self.devices) == 1
                    and device_selection(d) and d.get("readable") is True and d.get("driver_missing") is False
                    and d.get("level") in ("verified", "limited", "unverified"))

    def requirements(self):
        """Returns (ready, why_not)"""
        if self.interrupted:
            return False, "Unresolved update. Stop and review the warning above."
        if not self.idle() or self.start_mode != "install":
            return False, "Another operation is in progress."
        d = self.current_device()
        if d is None:
            return False, "Plug in an Xbox controller."
        if d["level"] == "unsupported":
            return False, "XPadZap can't update this type of controller yet."
        if not d["readable"]:
            return False, "XPadZap isn't allowed to talk to the controller yet. Use the one-time setup button in Step 1 (unplug and replug the controller if it still says so afterwards)."
        if not (verified_one_s(d) or supported_series(d)):
            return False, "Installation is disabled for this controller."
        if not self.flash_enabled:
            return False, "This engine cannot install firmware."
        if not self.can_check_firmware(d):
            return False, "One controller with a working USB connection and controller driver is required."
        ex = self.exact.get(dev_key(d)) or {}
        if not confirmation_candidate(d):
            return False, "Series 1914 upgrades require USB 5.9 and all three source components. No reinstalls."
        if "protection_unavailable" in ex:
            return False, STORAGE_WARNING
        if not confirmed_source(d, ex):
            return False, "Check exact firmware in Step 1. Installation requires complete versions, restored input and a stable USB identity."
        if self.man_cb.isChecked():
            path = self.man_input.text()
            if not (self.man_proc is None and self.manual_result and self.manual_result.get("ok") is True
                    and self.manual_result.get("device") == f"{d['vid']}:{d['pid']}"
                    and self.manual_result.get("path") == path and known_manual(path, self.manual_result)):
                return False, "Choose a firmware file that passes the checks in Step 3."
            if not d.get("downgrade", False) and version_direction(self.full_version(d) or d["firmware"], str(self.manual_result.get("version", ""))) == "downgrade":
                return False, "That file is older than the firmware on the controller. Going back to older firmware is not supported for this model."
        else:
            o = self.current_offer()
            if not o:
                return False, "Choose a firmware version in Step 2."
            if not pinned_plan(f"{d['vid']}:{d['pid']}", o.get("version"), o.get("file")):
                return False, "This firmware is for download and offline inspection only."
            if not os.path.isabs(self.fw_dir) or "\0" in self.fw_dir:
                return False, "Firmware folder unavailable. Check the engine status."
            if o.get("downloaded") is not True or o.get("corrupt") is not False:
                return False, "Download the firmware version first (Step 2)."
        if not self.ack_cb.isChecked():
            return False, "Tick the safety box in Step 4."
        return True, ""

    def choose_tester_controller(self):
        # Only user activation counts, not a status refresh or a hidden dropdown change.
        if (self.require_tester_choice and self.start_mode == "install" and self.ctl_drop.isVisible()
                and self.ctl_drop.isEnabled() and not self.interrupted and not self.usb_error):
            self.tester_choice = device_selection(self.current_device())
            self.check_ready_state()

    def can_test_controller(self, d):
        selection = device_selection(d)
        return bool(self.core and self.idle() and self.start_mode == "install" and self.stack.currentWidget() is self.scroll
                    and not self.interrupted and not self.usb_error and not getattr(self, "status_fails", 0)
                    and selection and (not self.require_tester_choice or self.tester_choice == selection)
                    and d.get("driver_missing") is False)

    def open_tester(self):
        d = self.current_device()
        if not self.can_test_controller(d):
            return
        self.tester_open = True
        try:
            dialog = PadTester(self, self.core, device_selection(d))
            try:
                dialog.exec()
            finally:
                # Escape/reject can finish a modal dialog without closeEvent.
                dialog.stop_reader()
                dialog.deleteLater()
        finally:
            self.tester_open = False
            self.check_ready_state()

    SPIN = ["", ".", "..", "..."]

    def spin_tick(self, reset=False):
        """Shows the Step 1 text; while the controller firmware is being checked the dots move so it is clear the app is working."""
        tpl = getattr(self, "ctl_info_tpl", "")
        if reset:
            self.spin_i = 0
        else:
            self.spin_i = getattr(self, "spin_i", 0) + 1
        self.ctl_info.setText(tpl.replace("{SPIN}", self.SPIN[self.spin_i % len(self.SPIN)]))
        if "{SPIN}" in tpl:
            if not hasattr(self, "spin_timer"):
                self.spin_timer = QTimer(self)
                self.spin_timer.timeout.connect(self.spin_tick)
            if not self.spin_timer.isActive():
                self.spin_timer.start(350)
        elif hasattr(self, "spin_timer") and self.spin_timer.isActive():
            self.spin_timer.stop()

    def set_checking(self, on):
        """Bottom status line and bar while the controller firmware is being checked (never while an update or download uses them)."""
        if self.busy:
            return
        if on:
            self.status_lbl.setText("Checking controller firmware...")
            self.pbar.setRange(0, 0)   # moving bar: working, length unknown
        else:
            self.pbar.setRange(0, 100)
            self.pbar.setValue(0)
            if self.status_lbl.text().startswith("Checking controller firmware"):
                self.status_lbl.setText("Ready")

    def check_running(self):
        return self.check_proc is not None and self.check_proc.state() != QProcess.ProcessState.NotRunning

    # ---------- exact firmware version ----------
    def full_version(self, d):
        """The exact A.B.C the controller itself reports, or None if it has not been read (or could not be)."""
        e = self.exact.get(dev_key(d)) if d else None
        return e.get("version") if e else None

    def read_exact_now(self):
        """This read resets the controller. Only run it by explicit request, never on status or retry."""
        d = self.current_device()
        if not self.can_check_firmware(d):
            return
        self.ack_cb.setChecked(False)
        self.ver_key = dev_key(d)
        self.ver_selection = device_selection(d)
        self.ver_address = d["address"]
        self.exact[self.ver_key] = {"pending": True, "address": self.ver_address}
        self.ver_buf = b""
        p = QProcess(self)
        p.readyReadStandardOutput.connect(lambda: setattr(self, "ver_buf", self.ver_buf + bytes(p.readAllStandardOutput())))
        p.finished.connect(lambda *_: self.version_finished(p))
        self.ver_process_error = False
        p.errorOccurred.connect(lambda err: self.version_process_error(p, err))
        self.check_proc = p
        self.sig = None
        self.set_checking(True)
        self.populate_versions()
        self.ver_for_confirmation = self.flash_enabled and confirmation_candidate(d)
        args = ["version", "--device", self.ver_selection]
        if self.ver_for_confirmation:
            args.append("--for-confirmation")
        if self.quit_after:
            self.check_proc = None
            self.exact.clear()
            p.deleteLater()
            return
        p.start(self.core, args)

    def version_process_error(self, p, err):
        if self.check_proc is p:
            self.ver_process_error = True
            if err == QProcess.ProcessError.FailedToStart:
                self.version_finished(p)

    def version_finished(self, p):
        self.set_checking(False)
        self.ver_buf += bytes(p.readAllStandardOutput())
        p.deleteLater()
        if p is self.check_proc:
            self.check_proc = None
        if self.quit_after:
            self.ver_buf = b""
            self.exact.clear()
            return
        d = self.current_device()
        try:
            j = engine_object(self.ver_buf.decode("utf-8"))
        except (ValueError, RecursionError):
            j = {"error": "missing or inconsistent version response"}
        self.ver_buf = b""
        k = self.ver_key
        if k in self.exact and d and dev_key(d) == k:
            errors = []
            if (self.ver_process_error or p.exitCode() or p.exitStatus() != QProcess.ExitStatus.NormalExit
                    or j.get("ok") is not True or "error" in j):
                errors.append(str(j.get("error") or "missing or inconsistent version response"))
            else:
                # Failed queries can still restore input, without success-only USB or part metadata.
                parts = j.get("parts")
                stages = [2, 4, 3] if series_1914(d) or d.get("pid") == "02ea" else [2]
                if (j.get("code") != d.get("code") or not isinstance(parts, list) or len(parts) != len(stages)
                        or not all(isinstance(x, dict) and type(x.get("stage")) is int and x["stage"] == stage
                                   and isinstance(x.get("version"), str) and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", x["version"])
                                   for x, stage in zip(parts, stages)) or parts[0]["version"] != j.get("version")):
                    errors.append("missing or inconsistent version response")
                if (device_selection(d) != self.ver_selection or type(j.get("bus")) is not int or j.get("bus") != d["bus"]
                        or type(j.get("address")) is not int or not 1 <= j["address"] <= 127):
                    errors.append("missing or inconsistent USB identity after restart")
            if j.get("restored") is not True:
                errors.append("input device restoration was not confirmed")
            if errors:
                reason = "; ".join(errors)
                self.exact[k] = {"failed": True, "error": reason, "address": self.ver_address}
                self.status_lbl.setText(f"Firmware check failed: {reason}.")
                self.log("Couldn't check the controller firmware.")
            else:
                unfinished = j.get("unfinished") is not False
                if d["pid"] in ("02ea", "0b12"):
                    unfinished = unfinished or not complete_components(d, j["version"], parts)
                self.exact[k] = {"version": j["version"], "unfinished": unfinished,
                                 "parts": parts, "restored": True, "address": j["address"]}
                if unfinished:
                    self.status_lbl.setText("Unrecognized or inconsistent component versions. Stop.")
                elif "protection_unavailable" in j:
                    self.exact[k]["protection_unavailable"] = True
                elif (self.ver_for_confirmation and isinstance(j.get("identity"), str)
                      and re.fullmatch(r"[0-9a-f]{96}", j["identity"])):
                    self.exact[k]["identity"] = j["identity"]
                self.log(f"Reported firmware: {j['version']}. Input device returned.")
        self.sig = None
        self.populate_versions()
        self.poll_status()

    def check_ready_state(self):
        if not hasattr(self, "start_b"):
            return
        d = self.current_device()
        if self.interrupted or self.usb_error:
            self.tester_choice = None
        self.test_b.setEnabled(self.can_test_controller(d))
        self.dash_test_b.setEnabled(self.start_mode == "return" and self.idle() and not self.interrupted)
        self.exact_lbl.setVisible(self.can_check_firmware(d))
        if self.start_mode != "install":
            return
        self.ack_cb.setEnabled(bool(d and self.flash_enabled and self.can_check_firmware(d)
                                    and confirmed_source(d, self.exact.get(dev_key(d), {}))))
        self.start_b.setText("Install Experimental Upgrade" if d and series_1914(d) else "Install Firmware")
        ok, why = self.requirements()
        self.start_b.setEnabled(ok)
        self.start_b.setToolTip(why)
        self.start_b.setStyleSheet("" if ok else "background-color: #30363d; color: #fff;")

    def install_selection(self):
        if self.man_cb.isChecked():
            return self.man_input.text(), self.manual_result.get("version"), True
        offer = self.current_offer()
        return os.path.join(self.fw_dir, offer["file"]), offer["version"], False

    def start_install(self):
        if not self.idle() or self.start_mode != "install":
            return
        ok, why = self.requirements()
        if self.quit_after:
            return
        if not ok:
            return QMessageBox.warning(self, "Not Ready Yet", why)
        d = self.current_device()
        path, target, manual = self.install_selection()
        if not path or not target:
            return QMessageBox.warning(self, "Not Ready Yet", "XPadZap could not read the version of that firmware file.")
        series = supported_series(d)
        what = f"{'MERL ' if series else ''}firmware {target}" + (f" ({os.path.basename(path)})" if manual else "")
        self.upd_from = self.full_version(d)
        self.upd_to = target
        proof = self.exact[dev_key(d)]["identity"]
        confirmed = f"{d['bus']}:{d['address']}:{d['pid']}:{self.upd_from}:stdin-v1"
        bst, bcap = battery_state()
        if self.quit_after:
            return
        if bst == "Discharging" and bcap is not None and bcap < 30:
            return QMessageBox.warning(self, "Battery Too Low", "Not enough battery to finish the update safely. Charge it a little first.")
        pre = inhibit_prefix()
        if self.quit_after:
            return
        sleep_notice = ("Automatic sleep protection may fail or stop during the update." if pre
                        else "No automatic sleep protection is available.")
        self.dialog_hold = True
        try:
            risk = (SERIES_RISK + "<br><br>Once started, the updater may need to finish both application stages "
                    "even after a stop request. Keep the controller connected.<br><br>" if series else "")
            r = QMessageBox.question(self, "Experimental Series 1914 upgrade" if series else "Install firmware",
                f"Install {html.escape(what)} on your {html.escape(d['name'])} (now reporting {self.upd_from})?<br><br>"
                f"{risk}Don't unplug it or let anything interrupt the update. Recovery is not guaranteed.<br><br>"
                f"<b>{sleep_notice}</b> Sleep can leave the controller unusable. Choose Yes only if you can "
                "keep this computer awake for the entire update without automatic protection.",
                QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No, QMessageBox.StandardButton.No)
            accepted_at = consent_time()
        finally:
            self.dialog_hold = False
            self.check_ready_state()
        if self.quit_after or r != QMessageBox.StandardButton.Yes:
            return
        # A periodic poll may have started inside the modal dialog. Never launch
        # on stale status or hold consent indefinitely waiting for a stuck poll.
        if accepted_at is None:
            return QMessageBox.warning(self, "Not Ready Yet", "Cannot check the Linux boot clock. Installation disabled.")
        # Allow up to five seconds for discovery and a bounded interval for
        # process startup and the inhibitor. Check again before sending proof.
        self.proof_deadline = accepted_at + 12
        consent = (d, path, target, manual, proof, confirmed, pre)
        if self.status_proc is not None:
            self.pending_install = (accepted_at + 5, consent)
            return
        self.install_confirmed(*consent)

    def install_confirmed(self, d, path, target, manual, proof, confirmed, pre):
        # The dialog can take a while: recheck the exact selection and proof.
        series = supported_series(d)
        ok2, why2 = self.requirements()
        d2 = self.current_device()
        if self.quit_after:
            return
        if (not ok2 or d2 is None or dev_key(d2) != dev_key(d) or d2["address"] != d["address"]
                or self.full_version(d2) != self.upd_from or self.exact[dev_key(d2)].get("identity") != proof
                or self.install_selection() != (path, target, manual)):
            return QMessageBox.warning(self, "Not Ready Yet", why2 if not ok2 else "The controller or selection changed while you were confirming. Nothing was written.")

        if self.quit_after:
            return
        self.busy = True
        dev_name = d["name"]
        self.flash_banner.setText(self.flash_banner_base)
        self.flash_banner.show()
        self.flash_evidence = FlashEvidence(self.upd_from, self.upd_to, dev_name, os.path.basename(path))
        self.stack.setCurrentIndex(1)
        self.term_btn.show()
        self.dash_title.setText("Updating your controller")
        self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #e67e22;")
        self.stage_n = self.stage_cur = self.stage_pct = 0
        self.stage_progress.clear()
        self.stage_matched.clear()
        self.stage_ids.clear()
        self.stage_failed = False
        self.upd_t0 = time.time()
        self.dev_lbl.setText(f"{dev_name}<br><span style='color:#8b949e;'>Firmware {self.upd_from} &rarr; {self.upd_to}</span>")
        self.dash_test_b.hide()
        self.elapsed_lbl.setText("")
        self.stage_lbl.setText("Starting...")
        self.start_mode = "busy"
        self.dots = 0
        self.update_dots()
        self.dot_timer.start(500)
        self.flash_buf = b""
        self.flash_error = ""
        self.flash_trace = ""
        self.failure_record_saved = None
        self.flash_fault = None
        self.flash_ok = False
        self.flash_unchanged = ""
        self.flash_started = False
        self.flash_next = 25
        self.set_locked(True)
        self.pbar.setValue(0)
        self.status_lbl.setText("Starting. Don't unplug the controller.")
        self.log("Requested a firmware update. Do not unplug the controller.")
        p = QProcess(self)
        p.readyReadStandardOutput.connect(lambda: self.flash_read(p))
        # Only structured engine responses belong in the log, not raw output from a confirmation pipe failure.
        p.setStandardErrorFile(QProcess.nullDevice())
        p.finished.connect(lambda *_: self.flash_finished(p))
        p.errorOccurred.connect(lambda err: self.flash_process_error(p, err))
        self.flash_proc = p
        self.exact.clear()
        if self.quit_after:
            self.flash_proc = None
            self.busy = False
            p.deleteLater()
            return
        args = ["flash", path, "--expect", target, "--confirmed-device", confirmed]
        if series:
            args.extend(["--experimental-series-1914", "--allow-unverified"])
        p.start(self.core, args)
        # Don't queue proof in Starting: a stop can arrive before there is a PID.
        if self.flash_proc is p:
            if p.state() == QProcess.ProcessState.Starting:
                p.started.connect(lambda: self.prepare_flash(p, pre, proof), Qt.ConnectionType.SingleShotConnection)
            else:
                self.prepare_flash(p, pre, proof)

    def prepare_flash(self, p, pre, proof):
        if self.flash_proc is not p or p.state() != QProcess.ProcessState.Running:
            return
        self.pending_confirmation = proof
        if pre and not self.quit_after:
            self.start_sleep_lock(pre, p)
        elif not self.quit_after:
            self.warn_no_sleep_lock()
        if not pre or self.quit_after:
            self.confirm_flash(p)

    def confirm_flash(self, p):
        if self.flash_proc is not p or self.pending_confirmation is None or p.state() != QProcess.ProcessState.Running:
            return
        # The engine requires the complete proof and EOF. Never put it in the command line or log.
        proof, self.pending_confirmation = self.pending_confirmation, None
        sent = False
        try:
            data = proof.encode("ascii")
            now = consent_time()
            if now is None or now > self.proof_deadline:
                self.flash_error = "Installation consent expired before confirmation. No proof sent."
            elif not self.quit_after:
                sent = p.write(data) == len(data)
                if not sent:
                    self.flash_error = "Could not send the controller confirmation."
        except OSError:
            self.flash_error = "Could not send the controller confirmation."
        finally:
            if self.quit_after:
                if sent:
                    # A stop during write() can leave a complete proof queued. Try
                    # to invalidate it with a 97th, non-hex byte. This can fail or
                    # race EOF; still request a controlled stop and wait for exit.
                    try:
                        p.write(b"!")
                    except OSError:
                        pass
                self.process_shutdown()
            # Requesting EOF can authorize the engine. A stop latched inside
            # this call cannot retract EOF: dispatch it immediately on return.
            p.closeWriteChannel()
            self.flash_confirmed = sent and not self.quit_after and self.flash_proc is p
            self.process_shutdown()

    def flash_process_error(self, p, err):
        if self.flash_proc is not p:
            return
        self.flash_error = "The engine failed or its connection was interrupted."
        if err == QProcess.ProcessError.FailedToStart:
            self.flash_finished(p)

    def warn_no_sleep_lock(self):
        warning = "No automatic sleep protection. Keep this computer awake."
        self.flash_banner.setText(self.flash_banner_base + f"<div>{warning}</div>")
        self.log(warning)

    def start_sleep_lock(self, pre, p):
        lock = self.sleep_lock = QProcess(self)
        self.sleep_releasing = False
        lock.setProcessEnvironment(qprocess_system_env())
        lock.setStandardErrorFile(QProcess.nullDevice())
        timeout = QTimer(lock)
        timeout.setSingleShot(True)

        def ready():
            if (self.sleep_lock is not lock or self.sleep_releasing or self.flash_proc is not p
                    or self.pending_confirmation is None or not lock.canReadLine()):
                return
            if bytes(lock.readLine()) != b"inhibited\n" or lock.state() != QProcess.ProcessState.Running:
                self.release_sleep_lock(lock)
                return
            timeout.stop()
            if not self.quit_after:
                self.log("Sleep inhibitor acquired. Keep this computer awake.")
            self.confirm_flash(p)

        def done():
            if self.sleep_lock is not lock:
                return
            self.sleep_lock = None
            lock.deleteLater()
            if self.flash_proc is p:
                # Failure before readiness or loss while updating. The user
                # already consented to keeping the computer awake manually.
                self.warn_no_sleep_lock()
                self.confirm_flash(p)
            self.check_ready_state()

        timeout.timeout.connect(lambda: self.release_sleep_lock(lock))
        lock.readyReadStandardOutput.connect(ready)
        lock.finished.connect(done)
        lock.errorOccurred.connect(lambda err: done() if err == QProcess.ProcessError.FailedToStart else self.release_sleep_lock(lock))
        if self.quit_after:
            done()
            return
        timeout.start(4000)
        # systemd-inhibit starts this command only after acquiring the lock.
        # A separate stdin pipe ties its lifetime to our ownership, not a PID.
        lock.start(pre[0], pre[1:] + ["/bin/sh", "-c", "echo inhibited; read -r line || :"])

    def release_sleep_lock(self, lock):
        if lock is None or self.sleep_lock is not lock or self.sleep_releasing:
            return
        self.sleep_releasing = True
        lock.closeWriteChannel()
        # A stuck helper must not block the GUI. Never kill the engine.
        QTimer.singleShot(500, lock.kill)

    def flash_read(self, p):
        self.flash_buf += bytes(p.readAllStandardOutput())
        while b"\n" in self.flash_buf:
            ln, self.flash_buf = self.flash_buf.split(b"\n", 1)
            try:
                self.flash_event(engine_object(ln.decode("utf-8")))
            except (ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError):
                # Latch the error but keep reading for the engine's actual fault and trace.
                self.flash_error = self.flash_error or "Invalid update response from the engine."

    def flash_event(self, j):
        ev = j.get("event")
        if ev in ("session", "waiting", "matched", "block", "verify"):
            self.flash_started = True
        if isinstance(j.get("fault"), dict) and j["fault"]:
            self.flash_fault = j["fault"]
        if "error" in j:
            if j.get("record_saved") is False:
                self.failure_record_saved = False
                self.log("Could not save failure details. Preserve the original journal and the private stop message.")
            self.flash_error = str(j["error"] or "Update failed.")
        elif ev == "fault":
            self.flash_error = self.flash_error or "The engine reported an update fault."
            self.stage_matched.clear()
            self.render_stages()
        elif ev == "trace":
            self.flash_trace = j.get("path", "")
            self.flash_error = self.flash_error or "The engine reported a private failure trace."
            self.log("A private packet trace was reported. Do not share it.")
        elif self.flash_ok or not self.flash_evidence.accept(j):
            self.flash_error = self.flash_error or "The engine did not confirm a consistent update and input restoration."
        elif ev == "plan":
            self.log(f"Plan: {self.upd_from} -> {self.upd_to}.")
            self.stage_ids = {i: st["stage"] for i, st in enumerate(j["stages"], 1)}
            self.stage_n = len(self.stage_ids)
            self.render_stages()
        elif ev == "session":
            self.status_lbl.setText("Checking component versions. Don't unplug the controller.")
            self.stage_matched.clear()
            self.stage_cur = 0
            self.render_stages()
            self.log(f"Connection {j['n']}")
        elif ev == "waiting":
            if self.flash_evidence.series:
                self.stage_cur = 0
                self.render_stages()
            self.status_lbl.setText("The controller is restarting. Don't unplug it.")
            self.log("Waiting for the controller to restart")
        elif ev in ("matched", "block"):
            self.show_part_progress(j)
        elif ev == "verify":
            self.status_lbl.setText("Finalizing the update record. Don't unplug the controller.")
            self.log("Final component and input checks passed. Waiting for completion.")
        elif "event" not in j:
            if self.flash_evidence.series:
                self.log(f"Engine report: {j['commits_acknowledged']} commits acknowledged, "
                         f"{j['data_blocks']} data blocks sent in {j['sessions']} sessions.")
            self.flash_ok = True
            self.flash_unchanged = self.upd_to if j["unchanged"] else ""

    def show_part_progress(self, j):
        # Count retries only once and reserve 100% for the final result.
        part = j["stage_no"]
        matched = j["event"] == "matched"
        fraction = 1.0 if matched else j["done"] / j["total"]
        self.stage_progress[part] = max(fraction, self.stage_progress.get(part, 0))
        progress = int(100 * sum(self.stage_progress.values()) / self.stage_n)
        self.pbar.setValue(min(99, progress))
        if matched:
            self.stage_matched.add(part)
            if self.stage_cur == part:
                self.stage_cur = 0
            self.render_stages()
            return
        self.stage_matched.discard(part)
        step = self.flash_evidence.order.index(part - 1) + 1
        action = "Verifying" if self.flash_evidence.series and fraction == 1 else "Updating"
        self.status_lbl.setText(f"{action} part {step} of {self.stage_n} (stage {j['stage']}). Don't unplug the controller.")
        pct = int(100 * fraction)
        self.stage_cur = part
        self.stage_pct = pct
        self.render_stages()
        if j["done"] == 1:
            self.flash_next = 25
        if pct >= self.flash_next:
            self.log(f"  step {step}/{self.stage_n} (stage {j['stage']}): {pct}%")
            self.flash_next = pct + 25

    def flash_finished(self, p):
        self.dialog_hold = True
        try:
            self._flash_finished(p)
        finally:
            self.dialog_hold = False
            self.check_ready_state()

    def _flash_finished(self, p):
        self.flash_read(p)
        success = (self.flash_confirmed and self.flash_ok and not self.flash_error and not self.flash_fault and not self.flash_buf
                   and p.exitCode() == 0 and p.exitStatus() == QProcess.ExitStatus.NormalExit)
        p.deleteLater()
        self.flash_proc = None
        self.flash_confirmed = False
        self.pending_confirmation = None
        self.release_sleep_lock(self.sleep_lock)
        self.busy = False
        self.dot_timer.stop()
        if self.quit_after:
            return
        self.flash_banner.hide()
        self.set_locked(False)
        self.start_mode = "return"
        self.sig = None
        self.exact.clear()
        if success and self.flash_unchanged:
            self.dash_title.setText("No change")
            self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #3ecf8e;")
            self.start_b.setText("Click to Return")
            self.status_lbl.setText("Nothing was written. Input device returned.")
            self.pbar.setValue(100)
            self.stage_lbl.setText(f"<span style='color:#3ecf8e;'>No change: reported versions already match {self.flash_unchanged}.</span>")
            self.elapsed_lbl.setText("")
            self.dash_test_b.show()
            self.log(f"No change: versions already match {self.flash_unchanged}. Nothing was written.")
        elif success:
            secs = int(time.time() - getattr(self, "upd_t0", time.time()))
            took = f"{secs // 60} min {secs % 60} s" if secs >= 60 else f"{secs} s"
            self.stage_cur = self.stage_n + 1
            self.dash_title.setText("Update finished")
            self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #3ecf8e;")
            self.start_b.setText("UPDATE COMPLETE - Click to Return")
            self.status_lbl.setText("Reported versions match. Input device returned.")
            self.pbar.setValue(100)
            self.log("Finished. Reported versions match after restart and the input device returned.")
            rows = [f"<span style='color:#3ecf8e;'>✓ Reported versions match firmware {self.upd_to}</span>"]
            if self.flash_evidence.series:
                versions = " · ".join(f"Stage {stage}: {version}" for stage, _, _, version in self.flash_evidence.plan)
                rows.append(f"{versions}<br>3 commits acknowledged · Input device returned")
            rows.append(f"<span style='color:#8b949e;'>Took {took}</span>")
            self.stage_lbl.setText("<br>".join(rows))
            self.elapsed_lbl.setText("Return to Step 1 and choose a controller before using Test Controller.")
            self.dash_test_b.show()
            body = (f"<b>Reported versions match firmware {self.upd_to} after restart.</b><br>"
                    f"The input device returned. Took {took}.<br><br>"
                    "Return to Step 1, choose a controller, then use <b>Test Controller</b> to check the buttons, sticks, triggers and vibration.")
            box = QMessageBox(self)
            box.setWindowTitle("Update Finished")
            box.setIcon(QMessageBox.Icon.Information)
            box.setTextFormat(Qt.TextFormat.RichText)
            box.setText(body)
            box.addButton("OK", QMessageBox.ButtonRole.AcceptRole)
            if not self.quit_after:
                box.exec()
            self.check_ready_state()
        else:
            err = self.flash_error or "The engine did not confirm completion."
            fault = self.flash_fault or {}
            self.stage_matched.clear()
            self.stage_cur = next((i for i, stage in self.stage_ids.items() if stage == fault.get("stage")), 0)
            self.stage_failed = True
            self.render_stages()
            self.dash_title.setText("Update stopped")
            self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #FF4444;")
            self.start_b.setText("UPDATE FAILED - Click to Return")
            self.start_b.setStyleSheet("background-color: #FF4444; color: white; font-weight: bold;")
            self.log_box.show()
            self.term_btn.setText("Hide Log")
            self.status_lbl.setText("Update stopped. Keep the controller connected. Do not retry.")
            self.elapsed_lbl.setText("")
            # Preserve a local stop even if a crash prevented the engine from saving its journal.
            self.local_failure = {"state": "failed", "to": self.upd_to, "error": err,
                                  "fault": fault, "trace": self.flash_trace, "session_started": self.flash_started,
                                  "record_saved": self.failure_record_saved}
            self.interrupted = self.local_failure
            message = stop_message(self.local_failure)
            self.resume_lbl.setText(message)
            self.resume_lbl.show()
            self.log("Update stopped. Keep the controller connected. See the private stop details. Do not retry.")
            if not self.quit_after:
                QMessageBox.critical(self, "Update Stopped", "<b>Update stopped.</b><br>" + html.escape(message).replace("\n", "<br>"))
        self.poll_status()

    # ---------- dialogs ----------
    def show_manual_info(self):
        QMessageBox.information(self, "Your Own Firmware File",
            "Use an original Microsoft <b>.bin</b> file saved earlier, with its original name. For Series 1914, "
            "only MERL 5.23.6 is supported.<br><br>The engine checks the file, checksum, layout and connected model. "
            "You still need the exact firmware check in Step 1. A file check alone never authorizes a write.")

    def early_software_popup(self):
        box = QMessageBox(self)
        box.setIcon(QMessageBox.Icon.Warning)
        box.setWindowTitle("XPadZap Series · Early software")
        box.setTextFormat(Qt.TextFormat.RichText)
        box.setText(
            "<b>Exact checks restart the controller.</b> Input may not return, even if no firmware is written. "
            "If you cannot recover the controller independently, stick to USB discovery.<br><br>"
            + SERIES_RISK + "<br><br>Installation requires a write-enabled engine. Only One S 1708 and the Series 1914 "
            "upgrade from 5.9.2709 to 5.23.6 are supported. Elite 2 and Adaptive writes are disabled.<br><br>"
            "If an update stops, stay connected. Do not reset or retry. Preserve the update record and logs. "
            "See RECOVERY.md for this fork.<br><br>" + DISCLAIMER)
        ok = box.addButton("I understand", QMessageBox.ButtonRole.AcceptRole)
        box.setDefaultButton(ok)
        box.exec()

    def show_risks(self):
        QMessageBox.warning(self, "Risks",
            SERIES_RISK + "<br><br>"
            "• Connect only one controller. Do not unplug it or let the computer sleep during the update.<br>"
            "• USB 5.23 alone is not proof of success. Wait for all three component checks and input restoration.<br>"
            "• If the update stops, keep the controller connected. Do not reset or retry. Preserve the journal and logs. "
            "See this fork's RECOVERY.md before taking any further action.<br><br>" + DISCLAIMER)

    def show_about(self):
        msg = QMessageBox(self)
        msg.setWindowTitle("About XPadZap Series")
        msg.setTextFormat(Qt.TextFormat.RichText)
        msg.setText(
            f"<span style='font-size: 15px; color: #f5a623;'><b>{APP_TITLE}</b></span><br><br>"
            "Based on <a href='https://github.com/NerdZap/XPadZap' style='color:#f5a623;'>NerdZap’s XPadZap</a>. "
            f"This is not an upstream release. <a href='{FORK_URL}'>Source and setup</a> · "
            "<a href='https://github.com/wenekar/XPadZap/blob/series-gui/RECOVERY.md'>If an update stops</a><br><br>"
            "Xbox controller firmware checks on Linux. A write-enabled engine supports One S 1708 and the experimental "
            "Series 1914 upgrade from 5.9.2709 to MERL 5.23.6. This is not a recovery tool.<br><br>"
            + DISCLAIMER + " See TESTED.md and RECOVERY.md for this fork’s limits.<br><br>"
            "<span style='color:#8b949e;'>GPLv3 · libusb · rusb · Qt / PyQt6<br>"
            f"Firmware folder: {html.escape(self.fw_dir or '...')}</span>")
        msg.setTextInteractionFlags(Qt.TextInteractionFlag.TextBrowserInteraction)
        msg.exec()

    def install_signal_guard(self):
        self.sig_timer = QTimer(self)
        self.sig_timer.timeout.connect(self.process_shutdown)
        self.sig_timer.start(250)  # also lets Python run signal handlers while Qt is idle
        try:
            for sg in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
                signal.signal(sg, self.on_signal)
        except Exception:
            return

    def on_signal(self, signum, frame):
        # A Python signal can interrupt any launch or Qt callback. Only latch
        # intent here; never enter Qt or a nested dialog from a signal handler.
        if signum != signal.SIGHUP or not self.flash_confirmed:
            self.quit_after = True

    def process_shutdown(self):
        if not self.quit_after:
            return
        p = self.flash_proc
        if p is not None:
            # A process may still be Starting, or already stopped with its
            # finished callback pending. Keep ownership until final cleanup.
            if not self.stop_sent and p.state() == QProcess.ProcessState.Running:
                pid = int(p.processId())
                if pid > 0:
                    self.stop_sent = True
                    try:
                        os.kill(pid, signal.SIGTERM)
                        self.status_lbl.setText("Stop requested. Keep the controller connected.")
                    except OSError:
                        self.status_lbl.setText("Waiting for the update to finish. Keep the controller connected.")
            if self.pending_confirmation is not None and p.state() == QProcess.ProcessState.Running:
                # Still waiting for the inhibitor: no proof has been queued.
                self.pending_confirmation = None
                p.closeWriteChannel()
            return
        if self.check_proc is not None:
            return  # never interrupt the diagnostic restart or input restoration
        modal = QApplication.activeModalWidget()
        if isinstance(modal, QMessageBox):
            modal.reject()
        elif modal is not None:
            modal.close()
        self.close()

    def closeEvent(self, event):
        if self.flash_proc is not None:
            if not self.quit_after:
                QMessageBox.warning(self, "Update In Progress",
                    "Please wait for the update to finish.\n\nClosing XPadZap now could leave your controller unusable.")
            event.ignore()
            return
        if not self.quit_after and self.dl_proc is not None and self.dl_proc.state() != QProcess.ProcessState.NotRunning:
            r = QMessageBox.question(self, "Download In Progress",
                "A firmware download is still running. Quit anyway? (Nothing has been written to your controller.)",
                QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No, QMessageBox.StandardButton.No)
            if r != QMessageBox.StandardButton.Yes:
                event.ignore()
                return
        # Don't kill an exact check during the restart or input restoration.
        if self.check_proc is not None:
            if not self.quit_after:
                QMessageBox.warning(self, "Firmware Check In Progress", "Please wait for the firmware check and controller restart to finish.")
            event.ignore()
            return
        self.quit_after = True
        self.pending_install = None
        if self.sleep_lock is not None:
            event.ignore()  # the shutdown timer will close once the helper exits
            return
        self.timer.stop()
        if hasattr(self, "sig_timer"):
            self.sig_timer.stop()
        for p in (self.dl_proc, self.status_proc, getattr(self, "refresh_proc", None),
                  getattr(self, "man_proc", None), getattr(self, "perm_proc", None)):
            try:   # a finished helper may already have been deleted by Qt
                if p is not None and p.state() != QProcess.ProcessState.NotRunning:
                    p.kill()
                    p.waitForFinished(500)
            except RuntimeError:
                pass
        event.accept()


def private_log(name, *, create=True, truncate=False):
    """Secure old files through the opened descriptor before writing, truncating or rotating."""
    directory = xpadzap_data_dir()
    os.makedirs(directory, mode=0o700, exist_ok=True)
    flags = os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY
    fd = os.open(os.path.join(directory, name), flags | (os.O_CREAT if create else 0), 0o600)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1:
            raise OSError("unsafe diagnostic file")
        os.fchmod(fd, 0o600)
        if stat.S_IMODE(os.fstat(fd).st_mode) != 0o600:
            raise OSError("diagnostic file is not private")
        if truncate:
            os.ftruncate(fd, 0)
        return os.fdopen(fd, "a", encoding="utf-8")
    except Exception:
        os.close(fd)
        raise


def start_run_log():
    """Protect older logs even on runs that do not rotate or encounter an exception."""
    for name in ("xpadzap.log.1", "gui-error.txt"):
        try:
            private_log(name, create=False).close()
        except OSError:
            pass
    try:
        with private_log("xpadzap.log") as lf:
            if os.fstat(lf.fileno()).st_size > 300_000:
                path = os.path.join(xpadzap_data_dir(), "xpadzap.log")
                os.replace(path, path + ".1")
        with private_log("xpadzap.log") as lf:
            lf.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')} ---- XPadZap v{APP_VERSION} ({APP_STAGE}) started\n")
    except OSError:
        pass


def write_startup_log(app):
    """A short, private snapshot of the system (no names or serial numbers), so a 'does not work' report starts with the facts."""
    try:
        os_pretty = ""
        try:
            with open("/etc/os-release") as f:
                for ln in f:
                    if ln.startswith("PRETTY_NAME="):
                        os_pretty = ln.split("=", 1)[1].strip().strip('"')
        except Exception:
            pass
        try:
            glibc = subprocess.check_output(["getconf", "GNU_LIBC_VERSION"], text=True, timeout=2, env=system_env()).strip()
        except Exception:
            glibc = ""
        rule = any(os.path.isfile(x) for x in ("/etc/udev/rules.d/" + UDEV_RULE_NAME, "/usr/lib/udev/rules.d/" + UDEV_RULE_NAME))
        u = os.uname()
        def setting(name):
            value = os.environ.get(name, "")
            return value if re.fullmatch(r"[A-Za-z0-9.:;_-]{0,48}", value) else "custom"

        with private_log("startup.log", truncate=True) as f:
            f.write(f"time={time.strftime('%Y-%m-%d %H:%M:%S')}\nxpadzap={APP_VERSION} ({APP_STAGE})\nos={os_pretty}\n"
                    f"kernel={u.release} {u.machine}\nglibc={glibc}\n"
                    f"session={setting('XDG_SESSION_TYPE')} desktop={setting('XDG_CURRENT_DESKTOP')}\n"
                    f"qt_platform={app.platformName()} requested={setting('QT_QPA_PLATFORM')}\n"
                    f"scale_env={setting('QT_SCALE_FACTOR')} dpr={app.devicePixelRatio()}\n"
                    f"udev_rule_present={rule}\ncore={'present' if core_path() else 'MISSING'}\n")
    except Exception:
        pass


def log_exception(etype, value, tb):
    """An unexpected error inside the window must never close the app (PyQt aborts the process otherwise, which could be mid-update)."""
    import traceback
    # Exception values, source lines and absolute paths can contain private engine output.
    text = etype.__name__ + ": " + " -> ".join(f"{frame.f_code.co_name}:{line}" for frame, line in traceback.walk_tb(tb))
    print(text, file=sys.stderr)
    try:
        with private_log("gui-error.txt") as f:
            f.write(time.strftime("%Y-%m-%d %H:%M:%S ") + text + "\n")
    except Exception:
        pass


if __name__ == "__main__":
    sys.excepthook = log_exception
    # Qt settings from the user's desktop (made for a different Qt version) can crash the Qt that is bundled here
    for _k in ("QT_PLUGIN_PATH", "QT_QPA_PLATFORM_PLUGIN_PATH", "QT_QPA_PLATFORMTHEME", "QT_STYLE_OVERRIDE", "QML2_IMPORT_PATH"):
        os.environ.pop(_k, None)
    # X11 first when there is one (proper window borders everywhere); a Wayland-only session falls back to Wayland
    if "QT_QPA_PLATFORM" not in os.environ:
        os.environ["QT_QPA_PLATFORM"] = "xcb;wayland" if os.environ.get("DISPLAY") else "wayland;xcb"
    # the Steam Deck screen is small: 1.2x there. Elsewhere Qt scales to the desktop by itself. XPADZAP_SCALE overrides.
    if os.environ.get("XPADZAP_SCALE"):
        os.environ["QT_SCALE_FACTOR"] = os.environ["XPADZAP_SCALE"]
    elif is_steamos() and "QT_SCALE_FACTOR" not in os.environ:
        os.environ["QT_SCALE_FACTOR"] = "1.2"
    app = QApplication(sys.argv)
    write_startup_log(app)
    start_run_log()
    link_opener = LinkOpener()
    QDesktopServices.setUrlHandler("https", link_opener, "open_url")
    QDesktopServices.setUrlHandler("http", link_opener, "open_url")
    window = XPadZapApp()
    window.show()
    if not os.environ.get("XPADZAP_NO_POPUP"):
        QTimer.singleShot(300, window.early_software_popup)
    sys.exit(app.exec())
