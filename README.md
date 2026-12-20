# XPadZap — Xbox Series X|S controller (model 1914)

**Experimental Linux branch of [NerdZap/XPadZap](https://github.com/NerdZap/XPadZap). Firmware writing is disabled by default.**

`series-x-1914` investigates the USB upgrade from **5.9.2709 to MERL 5.23.6** on the standard Series controller (`045e:0b12`), not the console. **One controller reached all three target versions after five stops and a separately guarded continuation. This is not a tested single-pass upgrade or a general recovery tool.** USB 5.23 alone did not establish completion. See [the incident notes](TESTED.md). The GUI does not offer Series writes. Do not flash a working controller without independent recovery available.

The branch checks all three firmware components after each restart. If the main component is busy, the experimental updater can defer it rather than skip it. A regression in a committed component stops the run even if the USB version still looks correct. A stage 4 restart can leave stage 3 reporting zero and analog inputs unavailable **before any data transfer**. The [normal deferred-stage path](DEVELOPING.md#series-1914-testing-deferred-stage-2) only applies within the same run. It cannot resume an interrupted update. The simulator tests these decisions; it cannot prove that a controller will boot or recover.

See [development and offline testing](DEVELOPING.md), [validation limits](TESTED.md) and [recovery guidance](RECOVERY.md). The One S regression paths remain separate. Elite Series 2 and Adaptive controller writes are disabled, including with `--allow-unverified`.

**Read-only means no firmware writes. It does not mean no interruption.**

| Operation | Effect on the controller |
| --- | --- |
| `capabilities`, `inspect <local file>` | No device access. |
| `recovery-check <local file>` | Offline check of the prior 1914 stop against the private journal, trace and shared marker. Does not touch USB, change records or permit a retry. |
| `status`, `list` | USB discovery. Reads descriptors without claiming the controller or requesting a restart. |
| `pad`, GUI tester | Opens a gamepad input device. Can send vibration commands; not passive discovery. |
| `version`, `probe`, GUI exact check, test build’s `flash --dry-run` | Can detach the input driver and restart the controller. Input may not return. These checks are not hardware-validated on this branch. |

A successful diagnostic does **not** establish write acceptance or recovery. If the controller is working and you cannot recover it independently, stick to offline inspection or discovery.

[![XPadZap running on a Steam Deck with an Xbox Series controller plugged in](images/xpadzap-steamdeck.webp)](https://nerdzap.com/tools/xpadzap/)

## ⬇️ Upstream release (different code)

The links, screenshots, download checksums and historical test results below refer to upstream builds. For this branch use [DEVELOPING.md](DEVELOPING.md) and [RECOVERY.md](RECOVERY.md).

The official download page, with the checksums and the VirusTotal report, is here: **[nerdzap.com/tools/xpadzap](https://nerdzap.com/tools/xpadzap/)**

Full guide (what has been tested, setup, risks, recovery, error codes, troubleshooting, FAQ): **[XPadZap documentation](https://nerdzap.com/tools/xpadzap-info/)**

### Key Features

- **Native Linux app:** one file that runs from Desktop Mode on the Steam Deck and on other 64-bit Linux systems. Nothing else to install, and no Windows PC, dual-boot or virtual machine.
- **Microsoft's own firmware:** firmware comes from Microsoft, not this repository. A listed candidate still requires an exact device check. Series support in this branch is restricted to the pinned MERL 5.23.6 image.
- **Exact firmware version:** USB only reports a rounded number (5.23), so XPadZap asks the controller itself for the full version (for example 5.23.6).
- **Guard rails:** it checks the controller is the model it expects, refuses the wrong file, never writes the controller's boot stage, blocks downgrades except on the Xbox One S, and stops on any answer it does not recognise.
- **Clear error codes:** if an update stops, it shows a short error code, how far it got and what to do next, and may save a private packet trace. Do not publish it.
- **Controller tester:** check buttons, sticks, triggers and vibration after an update.
- **Free:** no sign-up, no limits, no tracking.

### Screenshots

| Update in progress | Test Controller |
| --- | --- |
| ![XPadZap mid-update with a progress bar, a do-not-unplug warning and a live log](images/xpadzap-updating.webp) | ![XPadZap Test Controller window showing buttons, sticks, triggers and vibration controls](images/xpadzap-tester.webp) |

### What has been tested

Tested on the author's own Xbox One S (model 1708) and Xbox Series (model 1914) controllers, mainly on a Steam Deck and then on CachyOS, Linux Mint 21.3, Fedora 45, Ubuntu 26.04 and Bazzite 45. The Xbox Elite Series 2 and the Xbox Adaptive Controller have **not** been tested. Other controllers are not supported. The details, including what was not tested, are in [TESTED.md](TESTED.md) and in the [documentation](https://nerdzap.com/tools/xpadzap-info/).

### Requirements

A 64-bit x86 Linux PC or a Steam Deck in Desktop Mode, an Xbox One S, Series X|S, Elite Series 2 or Adaptive controller, a USB data cable (not a charge-only one), and an internet connection to download the firmware. Updates only work over USB, not Bluetooth or the wireless adapter. You will be asked for your password once, to install a small USB permission file.

## 🔒 Checking the download

Only the website download is the official build. Its SHA-256 checksums are in [`SHA256SUMS`](SHA256SUMS) and on the [XPadZap page](https://nerdzap.com/tools/xpadzap/). To check them, run this in the folder with the files you downloaded:

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

The `xpadzap` app was scanned on [VirusTotal](https://www.virustotal.com/gui/file/f8842d6bc3ac27d555122dc644c67468cd407c2e52fb1c35434a2c915d1b6d7c): no security vendor flagged it (0 of 61 at the time of scanning).

XPadZap talks to USB devices and downloads files, both on purpose, so heuristic scanners can occasionally flag programs like it. It only contacts Microsoft's servers, for the firmware list and files, plus a small button image from Buy Me a Coffee. It sends nothing about you or your controller to NerdZap.

## 🛠 Support and Feedback

If an update stops, follow [RECOVERY.md](RECOVERY.md). Preserve the update journal and any logs locally. Raw packet traces can include firmware bytes; do not post them publicly. When reporting issues, distinguish this branch from the upstream release.

## 👨‍💻 For Power Users (Building from Source)

This repository is the complete source for XPadZap. The engine is written in Rust (`src/`) and the window is Python with PyQt6 (`app/main.py`), packed into one file with PyInstaller. [DEVELOPING.md](DEVELOPING.md) has the details:

```bash
FEATURES= ./build-linux-static.sh   # explicitly read-only
FEATURES= ./build-gui.sh            # package the matching engine
```

A build without `FEATURES=flash` cannot write firmware. Use a build you made yourself at your own risk, the same as the official one.

## 🙏 Credits

XPadZap stands on a lot of open source work: [libusb](https://libusb.info) (LGPL-2.1+) through [rusb](https://github.com/a1ien/rusb) (MIT), [Rust](https://www.rust-lang.org), PyQt6 (GPL-3.0) and Qt (LGPL-3.0), and [PyInstaller](https://pyinstaller.org) (GPL-2.0 with an exception for the programs it builds). The full list is in [NOTICE](NOTICE).

Xbox controllers, their firmware and the Xbox Accessories app are made and owned by Microsoft. XPadZap downloads the firmware from Microsoft and does **not** include or redistribute it.

## ⚖️ Disclaimer

Provided as is, with no warranty. Use it at your own risk. NerdZap is not responsible for data loss or damage to a device, including a controller whose firmware update goes wrong. XPadZap is not affiliated with or endorsed by Microsoft.

## 📄 GPL v3 license

Released under the [GNU General Public License, version 3](LICENSE). The PyQt6 window is GPL v3, so XPadZap as a whole is too.

---

[![Buy Me A Beer](https://img.shields.io/badge/Buy_Me_A_Beer-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://www.buymeacoffee.com/nerdzap)
[![Subscribe on YouTube](https://img.shields.io/badge/YouTube-Subscribe-FF0000?style=for-the-badge&logo=youtube&logoColor=white&labelColor=282828)](https://www.youtube.com/@nerdzap?sub_confirmation=1)
[![Visit NerdZap](https://img.shields.io/badge/Website-NerdZap.com-FF6600?style=for-the-badge&logo=firefoxbrowser&logoColor=white&labelColor=282828)](https://nerdzap.com)
