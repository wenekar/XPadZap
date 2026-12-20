# Recovery: if an update stops or the controller won't work

**Recovery is not guaranteed.** In particular, a healthy Xbox Series 1914 upgrade from 5.9 has not been proven on hardware. Series writes are disabled in the GUI. If the controller works and you have no independent recovery option, keep the existing firmware.

## 1. Stop and preserve the evidence
- If an update might still be running, **do not disconnect, power off, suspend, or close the updater**. A running journal or a system-wide marker without a local report can mean an active update or a crash. A request to stop is not confirmation that the updater has stopped. Do not start a second updater or tester. Even a read-only exact version check or probe restarts the controller.
- A refusal explicitly marked `untouched` means the engine reports no firmware write **in that attempt**. It does not establish that a previous attempt was safe or that normal input returned. Record the refusal. Do not override it. If the controller explicitly reported a different model, the engine releases it without a reset. Normal input may not have returned.
- After an interruption, uncertain write, lost stage, inconsistent versions, failed verification, or unconfirmed return of the input device, **do not retry, downgrade, or attempt a repair with XPadZap**. Working buttons, a Bluetooth version, or a rounded USB version are not proof of a complete update. Even matching component versions do not prove the stored bytes are intact.
- Keep the error, stage, controller state, log, trace (if saved), and `update-journal.json`. Do not remove the journal or the system-wide stop marker (`/var/lib/xpadzap/update-in-progress`) to bypass the warning. Do not switch users, machines or builds to get around it. The GUI blocks exact checks, testing and installation while an update is unresolved or its status cannot be established. Missing records in a different profile or a failed status refresh do not clear a warning. Status and downloads do not resolve it.

## 2. Seek independent recovery
Only after you have established that no update is still running:
- **A Windows PC with Microsoft's Xbox Accessories app.** Install **Xbox Accessories** from the Microsoft Store, plug the controller into the PC with a **data** USB cable, and follow the app's instructions if it offers **Update required**. Don't unplug it. After completion check that it connects and works normally. This recovered the author's Series test controller twice after a failed downgrade; that does not establish recovery from other failures.
- **An Xbox console** can update controller firmware, but this recovery route has not been tested here. Do not assume a console or virtual machine can recover the controller. If the Windows app is unavailable, cannot detect it, or does not offer a remedy, contact Microsoft support.

## 3. Report the failure
Record the model, release, symptoms, exact error and any restoration result. On Linux, logs and the journal are in `$XDG_DATA_HOME/xpadzap` (normally `~/.local/share/xpadzap`). Keep packet traces private: they can contain firmware data. Report the problem without posting firmware or raw packet captures.
