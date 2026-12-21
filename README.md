# XPadZap Series · Linux firmware updater

An independent fork of [NerdZap/XPadZap](https://github.com/NerdZap/XPadZap) for standard **Xbox Series X|S wireless controllers (model 1914)**. The Rust engine and PyQt6 GUI run natively on Linux. The controller connects by USB, not Bluetooth or the wireless adapter. Firmware comes from Microsoft and is not bundled here.

**0.2.0 Alpha · Experimental · Read-only by default.** This is the [`series-gui`](https://github.com/wenekar/XPadZap/tree/series-gui) source branch, not the upstream download.

One physical controller reached the exact target on Linux across **six attempts**, including separately guarded recovery. Sticks and triggers stopped responding after an early restart **before any firmware data was sent**. The new single-pass GUI path has been tested in simulation, not demonstrated on a healthy controller. Verification is what the updater requires before reporting success, not a guarantee of safety. You could permanently lose the controller. If it works and you have no independent recovery option, leave the firmware alone.

## What the GUI supports

| Controller | Installation in a write-enabled build |
| --- | --- |
| Series X\|S 1914 · `045e:0b12` | Experimental upgrade from **5.9.2709** to the pinned **MERL 5.23.6** only. No downgrade, reinstall or resume. |
| One S 1708 · `045e:02ea` | Separate CRET path, recognized 3.1.1221 and 5.23.6 releases only. |
| Elite Series 2, Adaptive, other accessories | Writes disabled. |

USB reports only a major and minor version. **5.23 can appear before the upgrade is finished.** For the Series controller the engine checks all three components:

| Component | Required start | Required finish |
| --- | --- | --- |
| 2 | 5.9.2709 | 5.23.6 |
| 4 | 5.9.328 | 5.23.330 |
| 3 | 5.9.2709 | 5.23.6 |

The file lists 2, 4, 3. Installation runs **4 → 3 → 2** to leave room for the larger stage 2. The engine checks each block against the image, verifies the entire component before committing, and checks identity and versions after each restart. Success requires three acknowledged commits in order, the target partition map, a fresh exact read and the Linux input device returning. Test actual controls separately. See [what was tested](TESTED.md) and [the protocol notes](DEVELOPING.md).

## Run from source

Use a Linux desktop with Rust/Cargo, a C toolchain, Python 3 and PyQt6. As your regular user, from this branch:

```sh
cargo build --locked --release --no-default-features
target/release/xpadzap capabilities
XPADZAP_CORE="$PWD/target/release/xpadzap" python3 app/main.py
```

Expect `version: "0.2.0"`, integer `protocol: 2` and `flash_enabled: false`. A read-only engine cannot install firmware. See [building and testing](DEVELOPING.md) for the separate write-enabled development variant. Do not substitute an upstream executable.

- **Offline:** `capabilities`, `inspect <local-file>` and `recovery-check <local-file>` do not open USB. The last command recognizes one historical failure, not the controller's current condition.
- **Discovery:** `status` and `list` read USB descriptors without claiming the interface. The GUI can also refresh Microsoft's catalogue.
- **Tester:** opens the gamepad input device and can send vibration commands.
- **Disruptive:** **Check exact firmware**, `version`, `probe` and a write-enabled engine's `flash --dry-run` can detach the driver and restart the controller. Input may not return. They do not establish that writing is safe.

## Write protection

On a **new installation only**, the administrator must provision a dedicated persistent `/var/lib/xpadzap` for one trusted desktop user. The GUI's USB permission button is separate. Before creating anything, check for existing records. **If the directory or any prior update record exists, stop and review it; do not replace, rename or delete it.**

For a fresh dedicated directory, run from the intended desktop account. `mkdir` without `-p` must succeed before ownership can change:

```sh
sudo mkdir -m 0711 /var/lib/xpadzap && sudo chown "$(id -u):$(id -g)" /var/lib/xpadzap
```

Both this directory and the user's XDG data directory need writable, persistent local ext, XFS or Btrfs storage. Do not use a live image, disposable container or temporary filesystem. **Never run the GUI or updater as root.** An unresolved journal, a historical recovery reservation or unreadable protection records block controller operations. This is intentional, even if the device appears to work.

## Using the experimental GUI

1. Read [the risks and evidence](TESTED.md) and [recovery guidance](RECOVERY.md). Use reliable power and a direct USB data cable. Close games, Steam and other controller tools. Connect only the intended controller.
2. Confirm the model. If necessary, use the USB permission setup. Choose **Check exact firmware** only if ready for a controller restart. A readable serial and stable physical USB port are required to install.
3. Select the offered Microsoft firmware and download it, or select the original unmodified file with its original name. The engine checks the built-in SHA-256 and image layout. An offer is not permission to write.
4. In a write-enabled build, review the source, target and experimental warning before granting consent. Keep the computer awake, the cable connected and the updater open. A graceful stop can still require writing both application stages if an earlier restart disrupted one of them. It is not an immediate shutdown.
5. **If anything stops, do not retry.** Preserve the records and follow [RECOVERY.md](RECOVERY.md). After verified success, select the controller again before testing buttons, sticks, triggers and vibration.

## Reporting and credits

Specify the branch, revision, model, error code, stage and restoration result. Never post firmware, packet traces, private logs, serial numbers or paths containing personal information. The [hardware checkpoint](https://github.com/wenekar/XPadZap/tree/series-x-1914) documents the investigation; its incident-specific commands are not part of this updater.

Original application by Ash Lockett / NerdZap. Thanks to the authors of [XPadZap PR #1](https://github.com/NerdZap/XPadZap/pull/1) and [xboxctl](https://github.com/bb441db/xboxctl/pull/21) for the independent hardware reports. [GPL v3](LICENSE) · [Notices](NOTICE). This fork is not affiliated with Microsoft or endorsed by NerdZap. No warranty.
