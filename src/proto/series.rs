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

const START: [Version; 3] = [OLD_MAIN, OLD_4, OLD_MAIN];
const FINISH: [Version; 3] = [TARGET, TARGET_4, TARGET];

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

/// Called only after a validated snapshot and a status 4 on begin(2).
/// A busy 4, busy 3, or busy 2 with no remaining work is a hard stop.
pub(super) fn after_busy_main(v: &[Version]) -> Option<usize> {
    match v {
        [OLD_MAIN, OLD_4, OLD_MAIN] => Some(1),
        _ => None,
    }
}
