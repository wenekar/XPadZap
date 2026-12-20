//! What XPadZap knows about. Only files listed here can be downloaded (the file name carries its own sha256).
pub const BASE: &str = "https://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/accessories/FW/";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The update protocol was captured on this model.
    Verified,
    /// An upgrade worked once on a previously disrupted controller, not on a healthy older release.
    Limited,
    /// Same image container and flash layout as a verified model, but never captured.
    Unverified,
    /// Different flash layout: not understood yet.
    Unsupported,
}

pub struct Fw { pub file: &'static str, pub major: u16, pub minor: u16, pub build: u32 }

/// `downgrade`: going back to an older firmware version has been shown to work on this model. Everything else is refused
/// (the official app refuses it too, and an attempt on a Series controller stopped part-way and needed a recovery).
pub struct Model { pub code: &'static str, pub pid: u16, pub name: &'static str, pub level: Level, pub downgrade: bool, pub fws: &'static [Fw] }

pub const MODELS: &[Model] = &[
    Model { code: "CRET", pid: 0x02ea, name: "Xbox One S controller (model 1708)", level: Level::Verified, downgrade: true, fws: &[
        Fw { file: "CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin", major: 5, minor: 23, build: 6 },
        Fw { file: "CRET_045E_02EA_v_3_1_1221_0_h_jTiIiA-dTfNAZIUbSuoMSX27Ig0xbGGxBRXtY1vHBbg=.bin", major: 3, minor: 1, build: 1221 },
    ] },
    Model { code: "MERL", pid: 0x0b12, name: "Xbox Series X|S controller (model 1914)", level: Level::Limited, downgrade: false, fws: &[
        Fw { file: "MERL_045E_0B12_v_5_23_6_0_h_jC-y7nRWRtQCHQCyi2rv6xtQpgikM6JG0r6lYE3A5pM=.bin", major: 5, minor: 23, build: 6 },
    ] },
    Model { code: "DELP", pid: 0x0b00, name: "Xbox Elite Series 2 controller (model 1797)", level: Level::Unverified, downgrade: false, fws: &[
        Fw { file: "DELP_045E_0B00_v_5_23_6_0_h_JxWi1z5Qk2QjWtZUAC3puP7TebjR789X3GyCFqNKjtg=.bin", major: 5, minor: 23, build: 6 },
    ] },
    Model { code: "ZEPH", pid: 0x0b0a, name: "Xbox Adaptive Controller", level: Level::Unverified, downgrade: false, fws: &[
        Fw { file: "ZEPH_045E_0B0A_v_5_23_6_0_h_ZnK0Nu-AtZj861ppDU3Y-PQliz8HAAyzx9hGlTiiiP4=.bin", major: 5, minor: 23, build: 6 },
    ] },
    Model { code: "DURA", pid: 0x0b1a, name: "Xbox accessory (DURA)", level: Level::Unsupported, downgrade: false, fws: &[] },
    Model { code: "NORL", pid: 0x0b17, name: "Xbox accessory (NORL / ORRE)", level: Level::Unsupported, downgrade: false, fws: &[] },
    Model { code: "PARK", pid: 0x0b32, name: "Xbox accessory (PARK / NICO)", level: Level::Unsupported, downgrade: false, fws: &[] },
];

pub fn model_for_pid(pid: u16) -> Option<&'static Model> { MODELS.iter().find(|m| m.pid == pid) }


/// Exact checks use a fixed query order, independent of the chosen update image.
pub fn version_stages(m: &Model) -> &'static [u32] { if matches!(m.code, "MERL" | "CRET") { &[2, 4, 3] } else { &[2] } }

/// Component 4 has its own build number. Unknown or incomplete reports are not proof of completion.
pub fn components_complete(m: &Model, main: (u16, u16, u32), parts: &[(u32, (u16, u16, u32))]) -> bool {
    let four = match (m.code, main) {
        ("MERL", (5, 9, 2709)) => (5, 9, 328),
        ("CRET", (3, 1, 1221)) => (3, 1, 152),
        ("MERL" | "CRET", (5, 23, 6)) => (5, 23, 330),
        ("MERL" | "CRET", _) => return false,
        _ => return parts == [(2, main)],
    };
    parts == [(2, main), (4, four), (3, main)]
}

/// The newest version known for a model in the built-in list.
pub fn newest_builtin(m: &Model) -> Option<(u16, u16, u32)> { m.fws.iter().map(|f| (f.major, f.minor, f.build)).max() }

/// Only the model can authorize going back. Also refuse obsolete files on other models:
/// a part-updated controller can still report the older version.
pub fn downgrade_refused(m: &Model, dirn: &str, _allow_downgrade: bool, ver: (u16, u16, u32), newest: Option<(u16, u16, u32)>) -> bool {
    if m.downgrade { return false; }
    dirn == "downgrade" || newest.map_or(false, |n| ver < n)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_stages_include_all_three_series_and_one_s_components() {
        for m in MODELS {
            let expected: &[u32] = if matches!(m.pid, 0x0b12 | 0x02ea) { &[2, 4, 3] } else { &[2] };
            assert_eq!(version_stages(m), expected, "{}", m.code);
        }
    }

    #[test]
    fn components_complete_requires_the_exact_model_specific_tuple() {
        let merl = model_for_pid(0x0b12).unwrap();
        let cret = model_for_pid(0x02ea).unwrap();
        for (model, main, four) in [
            (merl, (5, 9, 2709), (5, 9, 328)), (cret, (3, 1, 1221), (3, 1, 152)),
            (merl, (5, 23, 6), (5, 23, 330)), (cret, (5, 23, 6), (5, 23, 330)),
        ] {
            let parts = [(2, main), (4, four), (3, main)];
            assert!(components_complete(model, main, &parts));
            assert!(!components_complete(model, main, &parts[..2]));
            assert!(!components_complete(model, main, &[(2, main), (3, main)]));
            assert!(!components_complete(model, main, &[(2, main), (4, main), (3, main)]));
            assert!(!components_complete(model, main, &[(2, main), (4, four), (2, main)]));
            assert!(!components_complete(model, main, &[(2, main), (4, four), (3, (0, 0, 0))]));
            for i in 0..3 {
                let mut wrong_build = parts;
                let (_, (_, _, build)) = &mut wrong_build[i];
                *build += 1;
                assert!(!components_complete(model, main, &wrong_build));
            }
        }
        let unknown = (5, 24, 0);
        assert!(!components_complete(merl, unknown, &[(2, unknown), (4, (5, 23, 330)), (3, unknown)]));
        let series = (5, 9, 2709);
        assert!(!components_complete(cret, series, &[(2, series), (4, (5, 9, 328)), (3, series)]));
    }

    #[test]
    fn merl_has_only_the_pinned_release() {
        let model = model_for_pid(0x0b12).unwrap();
        assert_eq!(model.fws.len(), 1);
        assert_eq!(newest_builtin(model), Some((5, 23, 6)));
    }

    #[test]
    fn only_the_one_s_may_go_back_to_older_firmware() {
        for m in MODELS { assert_eq!(m.downgrade, m.code == "CRET", "{}", m.code); }
        let merl = model_for_pid(0x0b12).unwrap();
        let cret = model_for_pid(0x02ea).unwrap();
        let (old, new) = ((5, 13, 3146), (5, 23, 6));
        let nb = newest_builtin(merl);
        assert!(downgrade_refused(merl, "downgrade", false, old, nb));
        assert!(downgrade_refused(merl, "downgrade", true, old, nb));
        assert!(downgrade_refused(merl, "upgrade", true, old, nb));
        assert!(!downgrade_refused(merl, "upgrade", false, new, nb));
        assert!(!downgrade_refused(merl, "same version, rewrite", false, new, nb));
        assert!(downgrade_refused(merl, "same version, rewrite", false, old, nb)); // half-finished pad reporting 5.13, old file
        assert!(downgrade_refused(merl, "upgrade", false, old, nb));        // never write an older file, whatever the pad reports
        // a newer file in Microsoft's catalogue than the built-in list: the built-in newest is now behind
        assert!(downgrade_refused(merl, "same version, rewrite", false, (5, 23, 6), Some((5, 24, 0))));
        assert!(!downgrade_refused(merl, "upgrade", false, (5, 24, 0), Some((5, 24, 0))));
        assert!(!downgrade_refused(cret, "downgrade", false, (3, 1, 1221), newest_builtin(cret)));
    }
    #[test]
    fn the_series_pad_is_tested_once_not_fully() {
        assert!(matches!(model_for_pid(0x0b12).unwrap().level, Level::Limited));
        assert!(matches!(model_for_pid(0x02ea).unwrap().level, Level::Verified));
    }
}
