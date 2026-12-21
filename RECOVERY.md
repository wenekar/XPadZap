# Recovery: if an update stops or the controller won't work

**Recovery is not guaranteed.** A single Series 1914 reached the target after multiple interventions, not in one uninterrupted upgrade. The experimental Series GUI supports only a new upgrade from the exact healthy source. It cannot resume a stopped transfer. If the controller works and you have no independent recovery option, keep the existing firmware.

## 1. Stop and preserve the evidence
- If an update might still be running, **do not disconnect, power off, suspend, or close the updater**. A running journal or a system-wide marker without a local report can mean an active update or a crash. A request to stop is not confirmation that the updater has stopped. Do not start a second updater or tester. Even a read-only exact version check or probe restarts the controller.
- A refusal explicitly marked `untouched` means the engine reports no firmware write **in that attempt**. It does not establish that a previous attempt was safe or that normal input returned. Record the refusal. Do not override it. If the controller explicitly reported a different model, the engine releases it without a reset. Normal input may not have returned.
- After an interruption, uncertain write, lost stage, inconsistent versions, failed verification, or unconfirmed return of the input device, **do not retry, downgrade, or attempt a repair with XPadZap**. Working buttons, a Bluetooth version, or a rounded USB version are not proof of a complete update. Even matching component versions do not prove the stored bytes are intact.
- Keep the error, stage, controller state, log, trace (if saved), and `update-journal.json`. Do not remove the journal or the system-wide stop marker (`/var/lib/xpadzap/update-in-progress`) to bypass the warning. Do not switch users, machines or builds to get around it. The GUI blocks exact checks, testing and installation while an update is unresolved or its status cannot be established. Missing records in a different profile or a failed status refresh do not clear a warning. Status and downloads do not resolve it.

### Historical Series 1914 checkpoint only

The following filenames belong to the earlier `series-x-1914` experiments. This GUI fork recognizes the records to block a new operation. It does **not** include the experiment commands. Do not try to reproduce this sequence.

If `legacy-1914-used` is present in the system state directory, **do not rely on the original journal alone**. A separate physical experiment was reserved; the old records were kept unchanged. Preserve `legacy-1914-attempt.json`, `legacy-1914-result.json` (if available) and any new trace alongside them. The observed second stop was a partial stage-4 transfer without a commit. No further attempt is supported. A missing result does not imply nothing was written.

If `stage4-prefix-used` is present, also preserve `stage4-prefix-attempt.json`, `stage4-prefix-result.json` and its trace. In the third attempt, two blocks matched by hash, two further blocks were accepted, and the host rejected the fifth block's reply because of a missing sequence number. There was no commit or automatic retry. The first two journals do not describe the latest device state.

If `stage4-five-used` is present, also preserve `stage4-five-attempt.json`, `stage4-five-result.json` and the associated trace. In the fourth attempt the controller acknowledged commits for stages 4 and 3 and reported their target versions. Stage 2 remained at 5.9.2709. USB 5.23 alone is **not** evidence of completion. No further automatic recovery is available.

If `stage2-only-used` is present, preserve `stage2-only-attempt.json`, `stage2-only-result.json` and any associated trace in addition to all preceding records. A reservation is not proof of a write or completion. The recorded stage-2-only attempt stopped after ten acknowledged DATA blocks while waiting for the next hash, with no COMMIT. A subsequent no-reset diagnostic matched the first ten hashes and observed stage 2 at `0.0.0`. Treat stage 2 as partially programmed; the earlier verified application pair does not establish that the controller can reboot. Do not reuse a previous reservation or start a new update from the older snapshot.

If `stage2-ten-used` is present, preserve `stage2-ten-attempt.json`, `stage2-ten-result.json` and any associated trace. In the recorded sixth attempt the same powered controller accepted the remaining 24 blocks, acknowledged COMMIT and returned the exact target versions after restart. The older markers remain by design. The reservation alone is **not** proof of success; the ordinary updater stays blocked and the older reports do not describe the latest state.

### Series 1914: offline evidence check

`xpadzap recovery-check <local MERL 5.23.6 file>` recognizes one earlier branch failure: stage 2 busy, stage 4 requesting a restart, then stage 3 reporting zero before any block request. It reads the marker, journal and private trace without accessing USB. `record_matches: true` only describes that recorded attempt. It does **not** establish the controller's identity or condition now, even on the same port. No command in this mode changes the records or authorizes a hardware recovery. A missing or mismatched record is not clearance to retry.

## 2. Seek independent recovery
Only after you have established that no update is still running:
- **A Windows PC with Microsoft's Xbox Accessories app.** Install **Xbox Accessories** from the Microsoft Store, plug the controller into the PC with a **data** USB cable, and follow the app's instructions if it offers **Update required**. Don't unplug it. After completion check that it connects and works normally. This recovered the upstream author's Series test controller twice after a failed downgrade; that does not establish recovery from other failures. In particular, don't interrupt power to a potentially uncommitted controller to try this without an independent assessment.
- **An Xbox console** can update controller firmware, but this recovery route has not been tested here. Do not assume a console or virtual machine can recover the controller. If the Windows app is unavailable, cannot detect it, or does not offer a remedy, contact Microsoft support.

## 3. Report the failure
Record the model, release, symptoms, exact error and any restoration result. On Linux, logs and the journal are in `$XDG_DATA_HOME/xpadzap` (normally `~/.local/share/xpadzap`). Keep packet traces private: they can contain firmware data. Report the problem without posting firmware or raw packet captures.
