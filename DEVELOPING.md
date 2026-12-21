# XPadZap Series development

Independent Linux fork of [NerdZap/XPadZap](https://github.com/NerdZap/XPadZap). Read [TESTED.md](TESTED.md) and [RECOVERY.md](RECOVERY.md) before using hardware. The tests below do not need any controller. **Do not use a working controller as a test fixture.**

## Build the matching engine and GUI

The GUI (`app/main.py`, PyQt6) speaks JSON lines to the Rust binary. Both versions must be `0.2.0` and `protocol` must be the integer `2` in `capabilities` and `status`. A boolean `flash_enabled` and explicit interrupted-record status are required. Older versions may ignore device selection or use a different transfer order. Never select binaries by version alone.

For a local native engine, build with `cargo build --locked --release --no-default-features`. From source set `XPADZAP_CORE` to the absolute executable path as in the [README](README.md). Without an override the GUI looks for `target/xpadzap-readonly`. A frozen app uses only its bundled core. To create a separate **experimental write-enabled** development build without overwriting that default:

```sh
cargo build --locked --release --no-default-features --features flash --target-dir target/experimental
target/experimental/release/xpadzap capabilities
XPADZAP_CORE="$PWD/target/experimental/release/xpadzap" python3 app/main.py
```

Use only with [persistent write protection](README.md#write-protection). The GUI's udev rule sets USB permissions, not journal permissions. Never run the application as root. A test build is not a tested release.

### Optional one-file packaging (x86-64)

Requires Rust with the musl target, Python `ziglang`, `PyQt6`, `pyinstaller`, and the XCB dependencies listed at the top of `build-gui.sh`.

```sh
FEATURES= ./build-linux-static.sh
FEATURES= ./build-gui.sh
```

For the explicit write variant, both scripts must instead use `FEATURES=flash`. `build-gui.sh` checks the private copy of the core before packaging and checks the hash of the embedded core afterwards. `app/dist/` contains `xpadzap-gui-{readonly,flash}`, engine JSON sidecars and binary manifests for the variants built. See `app/xpadzap-gui.spec`, `packaging/check-glibc-floor.sh` (glibc 2.34, GLIBCXX 3.4.29) and `packaging/vendor/` (Debian libxcb-cursor and matched libxkbcommon libraries). The historical checksums under `packaging/upstream-0.1.0.SHA256SUMS` are **not** checksums for this fork. A simulated packaging test is not a substitute for launching and testing each actual bundle.

## Offline tests

Use a disposable Linux sandbox with no physical devices, no host sysfs or update records, network isolated, loopback available, proxies unset, Cargo dependencies cached and the source mounted read-only. Set a writable `CARGO_TARGET_DIR` outside the source tree. Install PyQt6 in the test environment. Plain `cargo test --frozen` skips private-image tests. For the full suite, privately supply the original Microsoft files from `src/known.rs` (MERL 5.23.6 and CRET 3.1.1221 and 5.23.6) in a read-only directory. Do not redistribute them or their packet traces.

```sh
set -e
export XPADZAP_FW_DIR=/path/to/private/images QT_QPA_PLATFORM=offscreen
cargo test --frozen --release --no-default-features -- --include-ignored
cargo test --frozen --release --no-default-features --features flash -- --include-ignored
for test in tests/gui/test_*.py; do python3 "$test"; done
python3 tests/check_series_stream.py
python3 tests/test_packaging.py
```

`tests/check_series_stream.py` passes the real-image Rust simulator's events through the engine's JSON formatters and the GUI's evidence checker. It exercises an ordinary run and a restart-only BEGIN(4), and removes required events to check rejection. There is no test mode in the shipped executable. The mock has no real input device. GUI scripts cover selection, consent, shutdown, error and completion behavior with controlled processes. Packaging tests use stand-in tools. The One S packet replays in `tests/golden/` do not cover the additional identity and component checks in this fork.

## API and operation boundaries

- `capabilities` and `inspect <file>` need no controller. `status` enumerates without claiming USB; `manual <file>` checks device/file eligibility, not the live component tuple. `refresh` and `download <name>` contact Microsoft. `src/catalogue.rs` checks parent model and device attribution: `scufmerl` is not Microsoft's `merl`. Catalogue membership alone never grants write permission.
- `version --device BUS:ADDRESS:045e:PID:MAJOR.MINOR` and `probe` can detach the driver and restart the device. `pad --device ...` binds the tester to a unique gamepad input under that USB interface, not a PID alone. A startup status error, unknown journal state or incomplete reset is not consent.
- A GUI check for a supported source adds `--for-confirmation`. Only a complete, restored match can yield a 96-character lowercase hex value binding the post-reset enumeration, source, physical port and serial. It is not a persistent device ID. It is passed via bounded stdin followed by EOF, not logs or argv. The Series install adds `--confirmed-device BUS:ADDRESS:0b12:5.9.2709:stdin-v1`, `--experimental-series-1914`, `--allow-unverified` and `--expect 5.23.6`. Those last three switches are also mandatory for an independent CLI Series write. If a status poll is in flight when the user chooses Yes, the GUI waits at most five seconds for a matching result. It also rechecks a twelve-second deadline before sending proof to the engine. Both deadlines use Linux `CLOCK_BOOTTIME` so suspend time counts. A write-enabled `flash --dry-run` may reset the controller; it never starts the write protocol.
- The GUI checks power-inhibitor acquisition, not merely the helper's presence. The installation dialog requires advance consent to keep the computer awake manually if automatic protection fails. The GUI warns and continues if the inhibitor cannot be acquired or is lost. After EOF, a stop cannot revoke consent. A graceful stop during a restart requested by BEGIN(4) waits for an identity and component scan. If unchanged, stop before DATA. If stage 3 has transitioned to the authorized zero, defer through the guarded 4/3 pair and verification of 3, not the later 2. Faults take precedence over cancellation. An explicit device identity mismatch must not trigger a reset.
- `src/main.rs` serializes controller operations with a Linux abstract socket in the network namespace. `src/api/journal.rs` requires persistent writable local storage, an exclusive system marker and a private record before any BEGIN. Unknown filesystems, overlay, tmpfs and unavailable storage block writing. Filesystem type and sync alone cannot prove persistence of the underlying storage. The marker works across local user profiles, not across installations. A process crash or uncertain verification leaves a stop; there is no automatic resume or user-facing override.
- `src/api/progress.rs` formats protocol 2 events. A `block` is progress (including skips), not a commit. `matched` means a fresh session read. A terminal success requires verification, restoration, journal closure and a clean exit. `restored` means a matching gamepad input node returned, not that every control works. Confirmed selection cannot distinguish devices that supply identical serials on the same physical port.

## Series 1914 update invariants

See `src/proto/series.rs`, `src/proto.rs` and `src/proto/tests/merl*`. Only `045e:0b12`, the exact [source and target](README.md#what-the-gui-supports), and the built-in Microsoft MERL image with SHA-256 `8c2fb2ee745646d4021d00b28b6aefeb1b50a608a433a246d2bea5604dc0e693` qualify. A complete current tuple is not a reinstall; mixed or zero versions are never new starting points. Boot firmware is never written.

1. Keep manifest order **2, 4, 3** for snapshots, stage numbers and final verification. Write **4, 3, 2**. Stage 2 grows from `0x21000` to `0x22000` bytes at `0x10005000`. Its additional page is all `FF`. Even an apparently unused page must not be programmed before both applications are known to have moved. See [xboxctl PR #21](https://github.com/bb441db/xboxctl/pull/21).
2. Query all three versions again on every session and immediately before the next BEGIN. Only acknowledged commits advance the expected snapshot. An in-process restart explicitly requested by BEGIN(4) can expose stage 3 as zero before DATA. Do not infer permission to resume from the same tuple on a cold start. [Upstream PR #1](https://github.com/NerdZap/XPadZap/pull/1#issuecomment-7702096951) also observed this sequence after a busy stage 2. The new path does not need to test whether 2 is busy.
3. USB 5.23 is required after the verified 4/3 pair even though stage 2 still reports 5.9.2709. A restart alone cannot change the descriptor. Before BEGIN(2), require the partition extension (`0x1a253a45`), boot bounds `0x10000000 + 0x5000`, old stage 2 size, both applications at `0x10027000 + 0x7e000` and explicit unknown-component responses for 5–7. Require the enlarged stage 2 on final checks. Both applications use the same addresses: the simulator checks each committed range before the next transfer and does not assume separate banks.
4. For each 4 KiB block, compare the controller's SHA-1 to the image. Send DATA only on mismatch. Observed contiguous interleaved Series status reports occupy sequence numbers, including wrap 255 → 1. A bounded single-number gap on an otherwise eligible successful HASH or DATA requires a new contiguous matching hash reply at that address. Do not infer what the missing packet contained. A request ACK is not a hash reply. No blind DATA retransmission, restart on status 9, or acceptance of ambiguous BEGIN/COMMIT.
5. Check all block hashes again before each COMMIT, including skipped blocks and padding. Require the commit response, restart and recheck. Each verification pass describes that component at that point, not persistence through power loss. A final separate read must match all three targets in manifest order, the partition map and USB identity. Require restoration after its reset as well.

The One S path separately pins CRET layouts and complete starting tuples. Its capture-based restart and descriptor rules are not Series permissions. Elite Series 2 and Adaptive writes remain disabled.

## Historical evidence, not recovery authorization

`recovery-check <file>` is an offline parser for one **0.1.0** failure. It matches the exact pinned image, record, marker, trace header and ordered requests/replies against a recording. It cannot authenticate an old trace, identify a currently attached controller or infer later writes. The `legacy-1914` Cargo feature and one-off write commands exist only in the [checkpoint](https://github.com/wenekar/XPadZap/commit/9d4a687e2c981ead21c4a9ab0c8cbe30acf5f858). Preserve every record. Do not use the checkpoint to bypass the new updater's restrictions.
