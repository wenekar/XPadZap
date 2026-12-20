//! Model 1914, MERL 5.23.6. The manifest order is 2, 4, 3. Only 2 may be
//! deferred, and only on the 5.9.2709 path reported in XPadZap PR #1.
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

pub(super) fn check_main_info(info: &[u8]) -> Result<(), String> {
    if info.get(2..4) != Some(&[2,0]) || info.get(8..12) != Some(&4096u32.to_le_bytes()) {
        return Err("expected Series protocol 2 and 4096-byte maximum write".into());
    }
    Ok(())
}

pub(super) fn check_other_partitions<L: super::Link>(s: &mut super::Session<L>) -> Result<(), String> {
    for stage in [1u32,5,6,7] {
        if super::stop_requested() { return Err("stopped during layout check".into()); }
        let r = s.query_raw(stage)?;
        if stage == 1 {
            check_partition(1, &r, false)?;
        } else if !r.starts_with(&[1,2]) || !(r.len() == 2 || (matches!(r.len(),6|14|26)
            && r[2..6] == stage.to_le_bytes() && r[6..].iter().all(|&b| b == 0))) {
            return Err(format!("cannot exclude component {stage} (reply length {}, status {:?})",r.len(),r.get(1)));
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
    ])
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

/// USB switched to 5.23 on the return from COMMIT(3) while stage 2
/// still reported 5.9.2709. Require both commits in this run and the
/// exact fresh tuple. A restart-only BEGIN(2) must preserve that reading.
pub(super) fn check_descriptor(bcd: u16, versions: &[Version], update: &super::Update) -> Result<(), String> {
    if update.main_only {
        if bcd == 0x0517 && versions == if update.flashed[0] { FINISH } else { MAIN_PENDING } { return Ok(()); }
        return Err("USB firmware or components changed during deferred stage 2".into());
    }
    if update.flashed == [false, true, true] && versions == MAIN_PENDING {
        match (update.just_committed, update.last_bcd) {
            (Some(2), Some(0x0509)) => {} // manifest index 2 is stage 3
            (None, Some(previous)) if bcd == previous => {}
            _ => return Err("USB firmware changed outside the shared stage 4/3 transition".into()),
        }
        if super::check_descriptor(bcd, TARGET).is_ok() { return Ok(()); }
    }
    super::check_descriptor(bcd, versions[0])
}

/// Called only after a validated snapshot and a status 4 on begin(2).
/// A busy 4, busy 3, or busy 2 with no remaining work is a hard stop.
pub(super) fn after_busy_main(v: &[Version]) -> Option<usize> {
    (v == START || v == RESTARTED_FOUR).then_some(1)
}
