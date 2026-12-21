use crate::{GameEditorSlot, GameKind, ServerEditorSlot};

// ---- Editors -------------------------------------------------------------

/// The game editor's slots in the Windows layout.
#[cfg(test)]
pub(crate) fn game_editor_slots(kind: GameKind, is_new: bool) -> Vec<GameEditorSlot> {
    game_editor_slots_for(kind, is_new, true, true, true, false)
}

/// The game editor's slots for a game of `kind`, top to bottom, leaving out
/// rotation and main-screen touch independently when unavailable.
/// Matches game-editor.slint.
pub(crate) fn game_editor_slots_for(
    kind: GameKind,
    is_new: bool,
    has_rotation: bool,
    show_touch_main: bool,
    has_spice_updater: bool,
    has_spice2tux: bool,
) -> Vec<GameEditorSlot> {
    use GameEditorSlot::*;
    use GameKind as K;
    let mut v = vec![Kind];
    if kind == K::Steam {
        v.extend([SteamAppid, SteamPick]);
    }
    v.push(Name);
    if matches!(kind, K::Spice | K::Segatools) {
        v.extend([Folder, FolderBrowse, Server]);
    }
    match kind {
        K::Spice => {
            v.push(SpiceBinary);
            if has_spice_updater {
                v.push(Autoupdate);
            }
            if has_spice2tux {
                v.push(Spice2tuxGui);
            }
            v.push(Args);
        }
        K::Generic => v.extend([Target, TargetBrowse, Workdir, WorkdirBrowse, Args]),
        // The start script.
        K::Segatools => v.extend([Target, TargetBrowse]),
        K::Steam => {}
    }
    if kind != K::Spice {
        v.push(Track);
    }
    // Every kind: any game can draw its subscreen on the main monitor.
    v.extend([CoverChoose, CoverClear, BannerChoose, BannerClear]);
    if has_rotation {
        v.push(Rotation);
    }
    if show_touch_main {
        v.push(TouchMain);
    }
    if !is_new {
        v.push(Delete);
    }
    v.extend([Cancel, Save]);
    v
}

/// The server editor's slots, top to bottom. Matches server-editor.slint.
pub(crate) fn server_editor_slots(segatools: bool, is_new: bool) -> Vec<ServerEditorSlot> {
    use ServerEditorSlot::*;
    let mut v = vec![Kind, Name, Url, if segatools { Keychip } else { Pcbid }];
    if !is_new {
        v.push(Delete);
    }
    v.extend([Cancel, Save]);
    v
}
