use crate::{GameEditorSlot, GameKind, ServerEditorSlot};

// ---- Editors -------------------------------------------------------------

/// The game editor's slots for a game of `kind`, top to bottom, with every
/// option this build can show (the Windows layout).
#[cfg(test)]
pub(crate) fn game_editor_slots(kind: GameKind, is_new: bool) -> Vec<GameEditorSlot> {
    game_editor_slots_for(kind, is_new, true, true, true)
}

/// The game editor's slots for a game of `kind`, top to bottom, leaving out
/// the screen rotation and main-screen touch where the build has neither.
/// Matches game-editor.slint.
pub(crate) fn game_editor_slots_for(
    kind: GameKind,
    is_new: bool,
    has_rotation: bool,
    has_subscreen: bool,
    has_spice_updater: bool,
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
        K::Spice if has_spice_updater => v.extend([SpiceBinary, Autoupdate, Args]),
        K::Spice => v.extend([SpiceBinary, Args]),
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
    if has_subscreen {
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
