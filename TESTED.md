# What has been tested (and what hasn't)

**This experimental branch:** no physical Series firmware writes have been validated. The repository's recorded update sessions are for the **One S**, not a Series 1914 running 5.9.2709. The Series tests exercise host behavior against a model with a real Microsoft image; they do not establish the controller's internal storage layout, ability to boot after a partial write or ability to recover. See [DEVELOPING.md](DEVELOPING.md) for the test procedure. Follow [RECOVERY.md](RECOVERY.md), not historical retry instructions.

## Offline checks for `series-x-1914`

The device-free suite passed 187 Rust tests per build (default read-only and experimental `flash`), including the private image fixtures. For each of 227 transmitted MERL blocks it simulated two interruption points: 454 cases that stopped without automatic recovery. Eight offscreen GUI scripts and six packaging tests passed. The packaging tests use stand-in build tools, not an installed release bundle. No result here validates USB driver restoration, Bluetooth vibration, or a physical firmware upgrade.

## Historical upstream results (TEST-26, 2026-12-04)

Everything below describes the upstream author's own tests and the behavior of the original software, not this branch. Xbox Accessories on Windows was the reference and recovery tool.

## Xbox One S controller, model 1708 (USB 045e:02ea)
- Downgrade 5.23.6 to 3.1.1221 and upgrade back to 5.23.6: completed with XPadZap, controller checked afterwards, buttons/sticks/triggers/vibration working.
- One physical controller, repeated runs. The USB traffic of XPadZap and of the official app were captured and compared; the write sequence matches.
- Both directions (3.1.1221 to 5.23.6, then back) were repeated on a second One S with **no batteries fitted**, powered only by the USB cable. Both finished normally. The upgrade wrote its stages in the order 4, 3, 2; the downgrade in the order 2, 4 (retried once), 3.
- Seen once and not explained: on a 1708 running 3.1.1221, the first Test Controller after plug-in lit every button and stick except LB, RB, LS and RS. After the update to 5.23.6, and again after the downgrade back to 3.1.1221, all of them worked. The test window now records what the system reports for the pad, so a repeat can be diagnosed.
- Downgrades are allowed for this model only.

## Xbox Series X|S controller, model 1914 (USB 045e:0b12)
- **Upgrade 5.13 to 5.23.6 completed once** (2 min 57 s), in the state left by a failed downgrade (see below). Controller checked afterwards, all tests passed. The same state had been upgraded by the official app shortly before, and XPadZap sent the same stage order and handled the "restart first" answer the same way.
- **Downgrade does not work.** Writing the old 5.13 firmware stopped in stage 2, at block 5: the controller restarted by itself. It then ran in a half-updated state (it reported 5.13, buttons worked) and was recovered with the official app on Windows, twice. XPadZap now refuses downgrades for this model.
- **Not tested:** upgrading a controller that is on healthy older firmware (for example 5.9), other Series controller revisions, a controller with a very low battery.
- All of my testing was done through a USB hub.

## Xbox Elite Series 2 (1797) and Xbox Adaptive Controller
- Not tested at all. The firmware files are known and the layout is the same as the controllers above, so XPadZap lets you update them. Nothing has been written to these models yet because I don't have any to test with, so treat the first update as an experiment, and tell me how it went.

## Other accessories
- Not supported. XPadZap will not write to them.

## What was checked beyond hardware
- The write protocol was reverse-engineered from USB captures of the official app and checked packet by packet against replays of those captures (automated tests).
- Firmware files are verified against the checksum in their file name and against the image layout rules before anything is sent. A file for a different model is refused.
- XPadZap never writes the controller's first (boot) stage.

## How errors are handled (since TEST-13)
- The rules for what to do when a controller answers "restart first", "this part is in use", "no update is running" or an unknown status were taken from how Windows' own update code treats the same answers. Every controller answer XPadZap does not recognise stops the update before the next write instead of being guessed at.
- A reply that belongs to a different command than the one XPadZap is waiting for is ignored, as Windows does, so a stray message cannot be mistaken for an answer.
- Every stop has a short **error code** (for example `component-in-use`, `block-rejected`, `no-answer`), the controller's status byte where there was one, how far the write got, and plain advice for that case. The app shows the advice, and the trace file starts with the same facts (model, firmware, plan, error code, state). Please quote the error code when you report a problem.
- Firmware files are now also checked for the exact total size and the part-count limit that Windows checks, and the part Microsoft marks as "critical" is skipped by that mark instead of by its number (all current images agree: the critical part is the boot stage).
- These paths are covered by automated tests with a simulated controller. They have **not** been seen on real hardware, because a healthy controller never sends these answers.

## Which Linux systems
- **Run on real hardware: Steam Deck** (SteamOS, KDE Plasma desktop mode, X11), where nearly everything above was done, **and one laptop** (Lenovo ThinkPad E14, CachyOS, KDE Plasma). On the laptop, with TEST-22, the one-time USB permission button worked, the exact version was read, and a One S (model 1708) was updated from 3.1.1221 to 5.23.6 in 3 min 7 s and checked; Test Controller then worked. Nothing else was tried there. Kernel 7.3.7-2-cachyos, Wayland session. XPadZap prefers X11 (XWayland) when it is available, so the window most likely ran through XWayland; the line `qt platform` in `~/.local/share/xpadzap/startup.log` says which.
- **Run on real hardware, four more systems (TEST-25, 4 Dec 2026), each started from a USB stick or fresh install:** Linux Mint 21.3 Cinnamon (X11, kernel 5.15, glibc 2.35), Fedora Workstation 45 live (GNOME, Wayland, kernel 7.2), Ubuntu 26.04.1 live (GNOME, Wayland, kernel 7.0) and Bazzite 45 installed (GNOME, Wayland, kernel 7.3, the `xpad` driver loaded). On every one the app started, the one-time USB permission step worked, the controller was seen and its exact version read, and Test Controller opened and read the pad. A One S (1708) was downgraded from 5.23.6 to 3.1.1221 and upgraded back on all four, each time checked afterwards (about 3 minutes each way). A Series X|S (1914) was detected on all four, and the same-version rewrite of 5.23.6 finished and was checked on Mint, Fedora and Bazzite (on Ubuntu the Series was detected and tested but not written). Qt ran through X11 (XWayland on the Wayland systems) everywhere, so **native Wayland is still untested**. Two small things showed up and are fixed in TEST-26: the Test Controller button in the "update finished" pop-up said to wait for the checks (the checks do not run while the pop-up is open), and the version that is already on the controller did not say "download needed". One line in the Mint log, "Test Controller couldn't find the controller", appeared once, right after the Series pad's update, and the next attempt a second later found the controller. We did not find the cause.
- **Built to start on older systems** (glibc 2.34 or newer: Ubuntu 22.04, Mint 21, Debian 12, RHEL/Alma 9 and anything newer). The build checks this and stops if any part of the app needs something newer; it has been started inside minimal Debian 12 and Debian 13 systems under a virtual X11 display (no screen, no controller), but **not yet on real machines of other distributions or other desktops**. Fractional screen scaling and the xone driver (Bazzite) are untested, and so is Qt running natively on Wayland without XWayland (the laptop test was a Wayland session, but see above).
- If it does not start or the window looks wrong on your system, please report it (below) with `~/.local/share/xpadzap/startup.log`.

## A system without a controller driver
- A **live Bazzite USB** (kernel 7.3.4, 4 Dec 2026) had no Xbox controller driver at all (no `xpad`, no `xone`; `modprobe xpad` said the module does not exist). The controller showed up on USB, Test Controller found no game controller, and a downgrade stopped on its first message ("the controller did not answer in time") with nothing written. The first firmware read, two seconds after plug-in, had worked; later ones, a minute after plug-in, got no answer. We think a controller nobody has spoken to for a while goes quiet, and the system driver normally keeps it awake. Not proven.
- XPadZap now says so when no Xbox driver is loaded (after three checks in a row), in Step 1 and in Test Controller. Updating on such a system is not tested and not recommended.

## Known unknowns
- Why the Series controller restarts when an older stage 2 is written is not proven. The most likely explanation is that the controller refuses to roll that stage back, but there is no evidence beyond our own capture.
- The official app retries a failed update silently up to 10 times. XPadZap does not retry yet, except where the controller itself asks for a restart.
- The status numbers other than 0, 3, 4 and 9 are not known by name. XPadZap shows the raw number in the error report.
- Only the models listed above have been written by XPadZap. Other models Microsoft updates the same way (Elite Series 2, Adaptive Controller) use the same procedure, but nothing has been written to them yet.
- The USB descriptor only carries major.minor (for example 5.23). XPadZap reads the full version (5.23.6) from the controller itself, in a read-only conversation, a few seconds after it is plugged in and again after an update (the controller restarts at the end of the read, the same as unplugging and replugging it). If that read fails, the app shows only 5.23 (what the USB descriptor carries), and refuses to update models other than the Xbox One S.

## Help us test
If you have a controller that is not listed as tested, especially a Series controller on older firmware, an Elite Series 2 or an Adaptive Controller, and you accept the risk in the README, get in touch through the contact page at https://nerdzap.com/contact/ and tell me how it went. Don't install on a controller you cannot afford to lose.
