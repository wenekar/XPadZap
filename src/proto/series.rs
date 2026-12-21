//! Model 1914, MERL 5.23.6. Keep manifest order 2, 4, 3 for snapshots.
//! Stage 2 grows by one page, so install both applications first (xboxctl PR 21).
//! Decisions are made from fresh replies, never a journal or a global done set.
use super::{image, Plan, PlanStage, Version};
use crate::known;

pub(super) const SERIES: (u16, u16) = (0x045e, 0x0b12);
const OLD_MAIN: Version = (5, 9, 2709);
const OLD_4: Version = (5, 9, 328);
const TARGET: Version = (5, 23, 6);
const TARGET_4: Version = (5, 23, 330);

pub(super) const START: [Version; 3] = [OLD_MAIN, OLD_4, OLD_MAIN];
// Seen after busy BEGIN(2) and restart-required BEGIN(4), before any data.
// Also reported after a partial transfer: never authorize this as a fresh start.
pub(super) const RESTARTED_FOUR: [Version; 3] = [OLD_MAIN, OLD_4, super::INCOMPLETE];
const FINISH: [Version; 3] = [TARGET, TARGET_4, TARGET];
pub(super) const MAIN_PENDING: [Version; 3] = [OLD_MAIN, TARGET_4, TARGET];

// GetVersion extension observed after the application upgrade (xboxctl PR 21).
// The only page added to stage 2 must be entirely padding, and free between
// the old component and both relocated application images. No other layout.
pub(super) fn check_partition(stage: u32, raw: &[u8], finished: bool) -> Result<(), String> {
    let (base, len): (u32,u32) = match stage {
        1 => (0x1000_0000, 0x5000),
        2 => (0x1000_5000, if finished { 0x22000 } else { 0x21000 }),
        3 | 4 => (0x1002_7000, 0x7e000),
        _ => return Err("unexpected partition".into()),
    };
    if raw.len() != 26 || super::parse_query_reply(raw, stage).is_none()
        || raw[14..18] != 0x1a25_3a45u32.to_le_bytes() || raw[18..22] != base.to_le_bytes()
        || raw[22..26] != len.to_le_bytes() {
        return Err(format!("stage {stage} did not report the expected address and size"));
    }
    Ok(())
}

// Captured 5.9 replies, including the return from COMMIT(4), have no
// extension. Never silently discard an unexplained tail before COMMIT(3).
pub(super) fn check_old_reply(stage: u32, raw: &[u8]) -> Result<(), String> {
    if raw.len() != 14 { return Err(format!("expected 14-byte Series 5.9 version reply for stage {stage}")); }
    Ok(())
}

pub(super) fn check_protocol(info: &[u8]) -> Result<(), String> {
    if info.len() != 60 || info[2..4] != [2, 0] || info[8..12] != 4096u32.to_le_bytes() {
        return Err("expected 60-byte Series info with protocol 2 and 4096-byte maximum write".into());
    }
    Ok(())
}

// GUI confirmation uses query-only stages (no image data). Apply the same
// wire-shape requirements as the subsequent, independent write preflight.
pub(crate) fn check_confirmation(probe: &super::ProbeResult) -> Result<(), String> {
    check_protocol(probe.info.as_deref().unwrap_or_default())?;
    for part in &probe.stages { check_old_reply(part.stage, &part.raw)?; }
    Ok(())
}

pub(super) fn check_other_partitions<L: super::Link>(s: &mut super::Session<L>, defer_stop: bool) -> Result<(), String> {
    for stage in [1u32,5,6,7] {
        if !defer_stop && super::stop_requested() { return s.fail("stopped", "stopped during layout check".into(), None); }
        s.cur_stage = Some(stage);
        let r = s.query_raw(stage)?;
        if stage == 1 {
            if let Err(e) = check_partition(1, &r, false) { return s.fail("inconsistent-stages", e, None); }
        } else if !r.starts_with(&[1,2]) || !(r.len() == 2 || (matches!(r.len(),6|14|26)
            && r[2..6] == stage.to_le_bytes() && r[6..].iter().all(|&b| b == 0))) {
            return s.fail("inconsistent-stages", format!("cannot exclude component {stage} (reply length {}, status {:?})", r.len(), r.get(1)), r.get(1).copied());
        }
    }
    Ok(())
}

pub(super) enum Release { Other, Merl5236 }

/// The release is attached to an immutable plan made from these same bytes.
/// Neither a caller-supplied filename nor matching component metadata suffices.
pub(super) fn classify(img: &image::Image, data: &[u8], stages: &[PlanStage<'_>]) -> Result<Release, String> {
    if (img.vid, img.pid) != SERIES { return Ok(Release::Other); }
    let pinned = known::model_for_pid(img.pid)
        .and_then(|model| model.fws.iter().find(|f| (f.major, f.minor, f.build) == TARGET))
        .and_then(|f| image::expected_sha256_from_name(f.file));
    if (img.major, img.minor, img.build) != TARGET || !target_layout(stages) || pinned != Some(image::sha256(data)) {
        return Err("only the exact built-in Series 5.23.6 Microsoft release is supported".into());
    }
    Ok(Release::Merl5236)
}

fn target_layout(stages: &[PlanStage<'_>]) -> bool {
    stages.iter().all(|s| s.data.len() == s.len as usize) && stages.iter().map(|s| (s.stage, s.addr, s.len, s.ver)).eq([
        (2, 0x1000_5000, 0x22000, TARGET),
        (4, 0x1002_7000, 0x7e000, TARGET_4),
        (3, 0x1002_7000, 0x7e000, TARGET),
    ]) && stages[0].data[0x21000..].iter().all(|&byte| byte == 0xff)
}

/// Probe and dry-run checks are not write authorization. A new run may never
/// infer that a mixed tuple is the result of our own earlier writes.
pub(crate) fn preflight(id: (u16, u16), stages: &[PlanStage<'_>], versions: &[Version]) -> Result<(), &'static str> {
    if id != SERIES { return super::check_source(id, stages, versions).map(|_| ()); }
    if !target_layout(stages) { return Err("unexpected Series 5.23.6 stage layout"); }
    if versions != START && versions != FINISH {
        return Err("Series stages 2/4/3 must report 5.9.2709 / 5.9.328 / 5.9.2709 or the complete 5.23.6 / 5.23.330 / 5.23.6 target; no recovery write is authorized");
    }
    Ok(())
}

pub(super) fn approve(id: Option<(u16, u16)>, plan: &Plan<'_>, versions: &[Version]) -> Result<(), &'static str> {
    if id != Some(SERIES) || !matches!(plan.release, Release::Merl5236) {
        return Err("Series update requires the pinned 5.23.6 plan and controller identity");
    }
    preflight(SERIES, plan, versions)
}

/// Only a fresh, verified return from COMMIT(3) can unlock BEGIN(2).
/// Earlier 5.9 sessions may not report the partition map at all. Never
/// decide whether to require it from the *reported* USB version or size.
pub(super) fn main_layout(update: &super::Update) -> Option<bool> {
    match &update.snapshot {
        super::Snapshot::Checked(v) if v == &MAIN_PENDING => Some(false),
        super::Snapshot::Checked(v) if v == &FINISH => Some(true),
        _ => None,
    }
}

/// The snapshot check has already rejected any unapproved version changes.
/// Keep the descriptor stable across restart-only BEGINs, including BEGIN(2).
/// Indices here and in flashed are in manifest order (2, 4, 3).
pub(super) fn next_stage(bcd: u16, versions: &[Version], update: &super::Update) -> Result<Option<usize>, String> {
    let (expected_bcd, next) = match update.flashed.as_slice() {
        [false, false, false] if versions == START || versions == RESTARTED_FOUR => (0x0509, Some(1)),
        [false, true, false] if matches!(versions, [OLD_MAIN, TARGET_4, OLD_MAIN | super::INCOMPLETE]) => (0x0509, Some(2)),
        [false, true, true] if versions == MAIN_PENDING => (0x0517, Some(0)),
        [true, true, true] | [false, false, false] if versions == FINISH => (0x0517, None),
        _ => return Err("unexpected Series component transition".into()),
    };
    if bcd != expected_bcd || (update.last_bcd.is_some_and(|old| old != bcd) && update.just_committed != Some(2)) {
        return Err("USB firmware does not match the verified Series component transition".into());
    }
    Ok(next)
}
