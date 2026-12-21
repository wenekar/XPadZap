//! Keep a visible stop marker from before the first possible write until the
//! intended controller has returned and passed verification. The operation
//! lock serializes writers; status may read the journal at any point.
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub(super) const NAME: &str = "update-journal.json";
pub(super) const STOP: &str = "update-in-progress";
pub(super) const SYSTEM: &str = "/var/lib/xpadzap";

// Historical one-off attempts are not available in this fork. Their records
// still invalidate the original journal, even if a different one is missing.
const RESERVATIONS: [&str; 5] = ["legacy-1914", "stage4-prefix", "stage4-five", "stage2-only", "stage2-ten"];

fn require_no_recovery(dir: &Path, system: &Path) -> io::Result<()> {
    for stem in RESERVATIONS {
        require_absent(&system.join(format!("{stem}-used")))?;
        require_absent(&dir.join(format!("{stem}-attempt.json")))?;
        require_absent(&dir.join(format!("{stem}-result.json")))?;
    }
    Ok(())
}

// No identity or private details here. The marker outlives process locks
// and must be visible even when another user selects a different XDG root.
pub(super) fn interrupted(dir: &Path, system: &Path) -> Option<Value> {
    // Never surface an earlier 'untouched' fault as the latest state when a
    // later, separately journaled attempt could have transferred data.
    if require_no_recovery(dir, system).is_err() {
        return Some(json!({"state":"unknown", "error":"A Series recovery may be active or partially programmed. The previous journal alone is not current. Preserve the separate recovery records. Do not disconnect during an update or retry."}));
    }
    read_record(dir, Some(system))
}

// linux/magic.h values are 32 bits even where statfs.f_type is a signed long.
const EXT: u32 = 0xef53;
const XFS: u32 = 0x5846_5342;
const BTRFS: u32 = 0x9123_683e;

// A successful fsync on overlayfs says nothing about whether its upper layer
// survives reboot. Do not guess from a path, mount name or list of known RAM
// filesystems. Even these local types require persistent underlying storage.
fn check_backing(kind: u32) -> io::Result<()> {
    match kind {
        EXT | XFS | BTRFS => Ok(()),
        _ => Err(io::Error::other("unsupported or volatile update storage; both records require persistent local filesystems")),
    }
}

#[cfg(target_os = "linux")]
fn filesystem_type(dir: &File) -> io::Result<u32> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is live; only read the output after a successful syscall.
    unsafe {
        if libc::fstatfs(dir.as_raw_fd(), stat.as_mut_ptr()) != 0 { return Err(io::Error::last_os_error()); }
        Ok(stat.assume_init().f_type as u32)
    }
}

#[cfg(not(target_os = "linux"))]
fn filesystem_type(_: &File) -> io::Result<u32> {
    Err(io::Error::other("cannot check system state backing on this platform"))
}

fn writable_directory(path: &Path, backing: impl FnOnce(&File) -> io::Result<u32>) -> io::Result<File> {
    let dir = File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)?;
    check_backing(backing(&dir)?)?;
    // Check effective write/search permission before the resetting preflight.
    if unsafe { libc::faccessat(dir.as_raw_fd(), c".".as_ptr(), libc::W_OK | libc::X_OK, libc::AT_EACCESS) } != 0 {
        return Err(io::Error::last_os_error());
    }
    dir.sync_all()?;
    Ok(dir)
}

fn open_system(system: &Path, backing: impl FnOnce(&File) -> io::Result<u32>) -> io::Result<File> {
    let parent = system.parent().filter(|_| system.is_absolute())
        .ok_or_else(|| io::Error::other("invalid system state directory"))?;
    let dir = writable_directory(system, backing)?;
    File::open(parent)?.sync_all()?;
    Ok(dir)
}

fn check_storage(dir: &Path, system: &Path, backing: impl Fn(&File) -> io::Result<u32>) -> io::Result<File> {
    let shared = open_system(system, &backing)?;
    require_no_recovery(dir, system)?;
    require_absent(&system.join(STOP))?;
    prepare_private(dir)?;
    writable_directory(dir, backing)?;
    require_absent(&dir.join(NAME))?;
    Ok(shared)
}

pub(super) fn require_storage(dir: &Path, system: &Path) -> io::Result<()> {
    check_storage(dir, system, filesystem_type).map(drop)
}

pub(super) fn begin_update(dir: &Path, system: &Path, record: &Value) -> io::Result<()> {
    begin_with_backing(dir, system, record, filesystem_type)
}

fn require_absent(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "an update record already exists")),
    }
}

fn begin_with_backing(dir: &Path, system: &Path, record: &Value,
                      backing: impl Fn(&File) -> io::Result<u32>) -> io::Result<()> {
    let shared = check_storage(dir, system, backing)?;
    // Exercise private directory sync, create, write, chmod and unlink before
    // publishing a machine-wide stop. Never truncate an existing record or temp.
    let tmp = failure_temp(dir);
    write_private(&tmp, &record.to_string())?;
    fs::remove_file(tmp)?;
    File::open(dir)?.sync_all()?;
    publish_update(dir, &shared, record)
}

fn publish_update(dir: &Path, shared: &File, record: &Value) -> io::Result<()> {
    // Create on the very directory whose backing we checked, not a fresh path lookup.
    let name = std::ffi::CString::new(STOP).unwrap();
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC;
    let fd = unsafe { libc::openat(shared.as_raw_fd(), name.as_ptr(), flags, 0o600u32) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: openat returned a new descriptor; File takes sole ownership.
    let marker = unsafe { File::from_raw_fd(fd) };
    marker.sync_all()?;
    shared.sync_all()?;
    // A race, I/O failure or crash from here on must leave the shared stop in place.
    begin(dir, record)
}

pub(super) fn finish_update(dir: &Path, system: &Path) -> io::Result<()> {
    require_no_recovery(dir, system)?;
    require_running(dir)?;
    if !fs::symlink_metadata(system.join(STOP))?.is_file() {
        return Err(io::Error::other("invalid system update marker"));
    }
    clear_verified(dir)?;
    fs::remove_file(system.join(STOP))?;
    File::open(system)?.sync_all()
}

pub(super) fn read(dir: &Path) -> Option<Value> {
    read_record(dir, None)
}

fn read_record(dir: &Path, system: Option<&Path>) -> Option<Value> {
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(dir.join(NAME));
    let absent = matches!(&file, Err(e) if e.kind() == io::ErrorKind::NotFound);
    if let Some(v) = file.ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file()))
        .and_then(|f| serde_json::from_reader::<_, Value>(io::BufReader::new(f)).ok()) {
        if matches!(v["state"].as_str(), Some("running" | "failed" | "unverified")) { return Some(v); }
    }
    if system.is_some_and(|s| require_absent(&s.join(STOP)).is_err()) {
        return Some(json!({"state":"unknown", "error":"The system update marker is present or unreadable. An update may still be running. Do not disconnect or retry."}));
    }
    if absent { return None; }
    Some(json!({"state":"unverified", "error":"The previous update record is unreadable or incomplete. Do not retry."}))
}

fn require_running(dir: &Path) -> io::Result<()> {
    if !read(dir).is_some_and(|v| v["state"] == "running") {
        return Err(io::Error::other("missing or changed running update record"));
    }
    Ok(())
}

fn prepare_private(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "update records require an absolute data directory"));
    }
    fs::create_dir_all(dir)?;
    // The directory itself may be new, including its XDG parents. Sync
    // those entries as well as the marker before granting write permission.
    for parent in dir.ancestors() { File::open(parent)?.sync_all()?; }
    Ok(())
}

// Exclusive creation rejects even dangling symlinks. Bound permissions from
// the start, then undo a restrictive umask via the descriptor before writing.
pub(super) fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut file = File::options().write(true).create_new(true).mode(0o600).open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
        return Err(io::Error::other("cannot enforce private file permissions"));
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// Create, never overwrite. A short write or crash here leaves an unreadable
/// marker, which is intentionally handled as an uncertain update, not success.
pub(super) fn begin(dir: &Path, record: &Value) -> io::Result<()> {
    prepare_private(dir)?;
    write_private(&dir.join(NAME), &record.to_string())?;
    File::open(dir)?.sync_all()
}

fn failure_temp(dir: &Path) -> PathBuf {
    dir.join(format!("{NAME}.{}.tmp", std::process::id()))
}

/// Replace only a running journal, and only after syncing its replacement.
pub(super) fn record_failure(dir: &Path, record: &Value) -> io::Result<()> {
    require_running(dir)?;
    let tmp = failure_temp(dir);
    write_private(&tmp, &record.to_string())?;
    if let Err(e) = fs::rename(&tmp, dir.join(NAME)) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    File::open(dir)?.sync_all()
}

pub(super) fn clear_verified(dir: &Path) -> io::Result<()> {
    fs::remove_file(dir.join(NAME))?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    const TMPFS: u32 = 0x0102_1994;
    const RAMFS: u32 = 0x8584_58f6;
    const HUGETLBFS: u32 = 0x9584_58f6;
    const OVERLAYFS: u32 = 0x794c_7630;

    // Exercise real file operations on the sandbox tmpfs. Substitute only
    // the backing type; neither production entry point has a test bypass.
    fn begin_simulated(dir: &Path, system: &Path, record: &Value) -> io::Result<()> {
        begin_with_backing(dir, system, record, |_| Ok(0xef53)) // ext4
    }

    #[test]
    fn later_reservation_takes_precedence_without_replacing_old_fault() {
        let dir = std::env::temp_dir().join(format!("xpz-precedence-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let old = json!({"state":"failed", "controller_state":"untouched"});
        begin(&dir, &old).unwrap();
        assert_eq!(interrupted(&dir, &dir).unwrap(), old);
        write_private(&dir.join("legacy-1914-used"), "").unwrap();
        assert_eq!(interrupted(&dir, &dir).unwrap()["state"], "unknown");
        assert_eq!(read(&dir).unwrap(), old);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_historical_record_alone_blocks_a_new_update() {
        let root = std::env::temp_dir().join(format!("xpz-history-{}", std::process::id()));
        let (system, dir) = (root.join("system"), root.join("data"));
        fs::create_dir_all(&system).unwrap();
        fs::create_dir(&dir).unwrap();
        for stem in RESERVATIONS {
            for path in [system.join(format!("{stem}-used")), dir.join(format!("{stem}-attempt.json")), dir.join(format!("{stem}-result.json"))] {
                write_private(&path, "preserve").unwrap();
                assert_eq!(interrupted(&dir, &system).unwrap()["state"], "unknown");
                assert!(begin_simulated(&dir, &system, &json!({"state":"running"})).is_err());
                assert!(!system.join(STOP).exists() && !dir.join(NAME).exists());
                assert_eq!(fs::read_to_string(&path).unwrap(), "preserve");
                fs::remove_file(path).unwrap();
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn volatile_or_uncheckable_backing_refused_before_staging() {
        let root = std::env::temp_dir().join(format!("xpz-backing-{}", std::process::id()));
        let (system, dir) = (root.join("system"), root.join("data"));
        fs::create_dir_all(&system).unwrap();
        let record = json!({"state":"running"});
        for magic in [TMPFS, RAMFS, HUGETLBFS, OVERLAYFS, 0, u32::MAX] {
            let err = begin_with_backing(&dir, &system, &record, |_| Ok(magic)).unwrap_err();
            assert!(err.to_string().contains("volatile"));
        }
        assert!(begin_with_backing(&dir, &system, &record, |_| Err(io::Error::other("statfs failed"))).is_err());
        // Also exercise live fstatfs on systems where the test root really is volatile.
        #[cfg(target_os = "linux")]
        if matches!(filesystem_type(&File::open(&system).unwrap()).unwrap(), TMPFS | RAMFS | HUGETLBFS) {
            assert!(require_storage(&dir, &system).unwrap_err().to_string().contains("volatile"));
            assert!(begin_update(&dir, &system, &record).unwrap_err().to_string().contains("volatile"));
        }
        assert!(!dir.exists());
        assert!(!system.join(STOP).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn volatile_private_storage_never_publishes_a_shared_marker() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("xpz-private-fs-{}", std::process::id()));
        let (system, dir) = (root.join("system"), root.join("xdg"));
        fs::create_dir_all(&system).unwrap();
        let system_inode = fs::metadata(&system).unwrap().ino();
        for kind in [TMPFS, OVERLAYFS, 0] {
            let err = begin_with_backing(&dir, &system, &json!({"state":"running"}), |f| {
                Ok(if f.metadata()?.ino() == system_inode { EXT } else { kind })
            }).unwrap_err();
            assert!(err.to_string().contains("volatile"));
            assert!(!system.join(STOP).exists());
            assert!(!dir.join(NAME).exists());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn system_marker_survives_changes_of_user_or_data_directory() {
        let root = std::env::temp_dir().join(format!("xpz-scope-{}", std::process::id()));
        let (system, a, b) = (root.join("system"), root.join("a"), root.join("b"));
        let record = json!({"state":"running"});
        assert!(begin_update(&a, &system, &record).is_err());
        fs::create_dir_all(&system).unwrap();
        begin_simulated(&a, &system, &record).unwrap();
        assert_eq!(interrupted(&a, &system).unwrap(), record);
        assert_eq!(fs::metadata(system.join(STOP)).unwrap().len(), 0);
        let other = interrupted(&b, &system).unwrap();
        assert_eq!(other["state"], "unknown");
        assert!(other["error"].as_str().unwrap().contains("may still be running"));
        assert!(begin_simulated(&b, &system, &record).is_err());
        assert!(finish_update(&b, &system).is_err());
        assert!(interrupted(&b, &system).is_some());
        finish_update(&a, &system).unwrap();
        assert!(interrupted(&b, &system).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inaccessible_directories_do_not_leave_a_machine_wide_stop() {
        if unsafe { libc::geteuid() } == 0 { return; } // root bypasses these permissions
        let root = std::env::temp_dir().join(format!("xpz-permissions-{}", std::process::id()));
        let (parent, home) = (root.join("var"), root.join("home"));
        let (system, dir) = (parent.join("system"), home.join("data"));
        fs::create_dir_all(&system).unwrap();
        fs::create_dir_all(&dir).unwrap();
        // Search only, as seen by an ordinary user below a root-owned 0711 /home.
        for (path, mode) in [(&home, 0o111), (&parent, 0o111), (&system, 0o500), (&dir, 0o500), (&dir, 0o600)] {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            let early = check_storage(&dir, &system, |_| Ok(EXT)).unwrap_err();
            let err = begin_simulated(&dir, &system, &json!({"state":"running"})).unwrap_err();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(early.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert!(!system.join(STOP).exists());
            assert!(!dir.join(NAME).exists());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_stop_survives_missing_torn_and_failed_private_records() {
        let root = std::env::temp_dir().join(format!("xpz-crash-{}", std::process::id()));
        let (system, dir) = (root.join("system"), root.join("data"));
        fs::create_dir_all(&system).unwrap();
        fs::create_dir_all(&dir).unwrap();
        // A late collision after prevalidation must leave the shared stop in place.
        let shared = open_system(&system, |_| Ok(0xef53)).unwrap();
        fs::write(dir.join(NAME), "collision").unwrap();
        assert!(publish_update(&dir, &shared, &json!({"state":"running"})).is_err());
        assert_eq!(fs::read_to_string(dir.join(NAME)).unwrap(), "collision");
        fs::remove_file(dir.join(NAME)).unwrap();
        // A crash between durable shared publication and completing the private write.
        for contents in [None, Some(""), Some("{")] {
            if let Some(text) = contents { fs::write(dir.join(NAME), text).unwrap(); }
            assert_eq!(interrupted(&dir, &system).unwrap()["state"], "unknown");
            assert!(finish_update(&dir, &system).is_err());
            assert!(begin_simulated(&dir, &system, &json!({"state":"running"})).is_err());
            assert!(system.join(STOP).exists());
        }
        fs::write(dir.join(NAME), r#"{"state":"failed"}"#).unwrap();
        assert!(finish_update(&dir, &system).is_err());
        assert!(system.join(STOP).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn existing_files_and_symlinks_are_not_replaced_or_followed() {
        let root = std::env::temp_dir().join(format!("xpz-links-{}", std::process::id()));
        let (system, dir) = (root.join("system"), root.join("data"));
        fs::create_dir_all(&system).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let (running, failed) = (json!({"state":"running"}), json!({"state":"failed"}));
        let target = root.join("other");
        write_private(&target, &running.to_string()).unwrap();
        assert!(write_private(&target, "changed").is_err());
        let alias = root.join("system-link");
        symlink(&system, &alias).unwrap();
        assert!(begin_simulated(&dir, &alias, &running).is_err());
        for path in [dir.join(NAME), failure_temp(&dir), system.join(STOP)] {
            symlink(&target, &path).unwrap();
            assert!(write_private(&path, "changed").is_err());
            assert!(begin_simulated(&dir, &system, &running).is_err());
            assert!(record_failure(&dir, &failed).is_err());
            assert!(path.is_symlink());
            fs::remove_file(path).unwrap();
            assert!(!system.join(STOP).exists());
        }
        assert_eq!(fs::read_to_string(target).unwrap(), running.to_string());
        begin(&dir, &running).unwrap();
        assert!(begin_simulated(&dir, &system, &failed).is_err());
        assert!(!system.join(STOP).exists());
        fs::write(failure_temp(&dir), "previous").unwrap();
        assert!(record_failure(&dir, &failed).is_err());
        assert_eq!(read(&dir).unwrap(), running);
        assert_eq!(fs::read_to_string(failure_temp(&dir)).unwrap(), "previous");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn private_outputs_are_owner_only_under_any_umask() {
        // umask is process-wide. Never change it in the parallel test runner.
        const MASK: &str = "XPADZAP_TEST_JOURNAL_UMASK";
        if let Ok(mask) = std::env::var(MASK) {
            let dir = super::super::data_dir();
            let system = dir.parent().unwrap().join("system");
            unsafe { libc::umask(mask.parse().unwrap()); }
            let check = |path: &Path| assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o7777, 0o600);
            begin_simulated(&dir, &system, &json!({"state":"running"})).unwrap();
            check(&dir.join(NAME));
            record_failure(&dir, &json!({"state":"failed"})).unwrap();
            check(&dir.join(NAME));
            let trace = super::super::write_trace("", "test only").unwrap();
            let report = super::super::save_diagnostic("safe-check-test", "test only").unwrap();
            check(Path::new(&trace));
            check(Path::new(&report));
            return;
        }
        for mask in [0o000, 0o022, 0o777] {
            let root = std::env::temp_dir().join(format!("xpz-mode-{}-{mask}", std::process::id()));
            fs::create_dir_all(root.join("system")).unwrap();
            fs::create_dir_all(root.join("xpadzap")).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "api::journal::tests::private_outputs_are_owner_only_under_any_umask"])
                .env(MASK, mask.to_string()).env("XDG_DATA_HOME", &root).output().unwrap();
            assert!(output.status.success(), "umask {mask:o}: {output:?}");
            assert_eq!(read(&root.join("xpadzap")).unwrap()["state"], "failed");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn never_silently_replace_or_ignore_an_interrupted_update() {
        let dir = std::env::temp_dir().join(format!("xpz-journal-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        assert!(read(&dir).is_none());
        let running = json!({"state":"running", "from":"5.9.2709"});
        begin(&dir, &running).unwrap();
        assert!(begin(&dir, &json!({"state":"running"})).is_err());
        assert_eq!(read(&dir).unwrap(), running);
        let failed = json!({"state":"failed", "fault":{"code":"not-kept"}});
        record_failure(&dir, &failed).unwrap();
        assert_eq!(read(&dir).unwrap(), failed);
        for invalid in ["", "{", "null", "[]", "{\"state\":\"unknown\"}"] {
            fs::write(dir.join(NAME), invalid).unwrap();
            assert_eq!(read(&dir).unwrap()["state"], "unverified");
        }
        clear_verified(&dir).unwrap();
        assert!(read(&dir).is_none());
        fs::remove_dir(dir).unwrap();
    }
}
