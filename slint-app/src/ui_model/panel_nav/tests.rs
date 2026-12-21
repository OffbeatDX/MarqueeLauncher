use super::*;

#[test]
fn step_enters_at_the_near_end_and_clamps() {
    let s = [1, 2, 3];
    assert_eq!(step(&s, None, 1), Some(1));
    assert_eq!(step(&s, None, -1), Some(3));
    assert_eq!(step(&s, Some(2), 1), Some(3));
    assert_eq!(step(&s, Some(3), 1), Some(3));
    assert_eq!(step(&s, Some(1), -5), Some(1));
    // A slot that disappeared (its section collapsed) restarts from an end.
    assert_eq!(step(&s, Some(9), 1), Some(1));
    assert_eq!(step::<i32>(&[], None, 1), None);
}

#[test]
fn pin_pad_rows() {
    // Entering: the first key going down, Cancel going up.
    assert_eq!(pin_row_step(-1, 1), 0);
    assert_eq!(pin_row_step(-1, -1), 12);
    assert_eq!(pin_row_step(1, 1), 4);
    assert_eq!(pin_row_step(7, 1), 10);
    // The bottom row steps down onto Cancel, which steps up onto 0.
    assert_eq!(pin_row_step(9, 1), 12);
    assert_eq!(pin_row_step(11, 1), 12);
    assert_eq!(pin_row_step(12, 1), 12);
    assert_eq!(pin_row_step(12, -1), 10);
    // The top row stays put going up.
    assert_eq!(pin_row_step(2, -1), 2);
}

#[test]
fn select_steps_stop_at_the_ends() {
    assert_eq!(select_step(1, 3, 1), Some(2));
    assert_eq!(select_step(2, 3, 1), None);
    assert_eq!(select_step(0, 3, -1), None);
    assert_eq!(select_step(2, 3, -1), Some(1));
    // Nothing picked yet (-1): either way lands on the first option.
    assert_eq!(select_step(-1, 3, 1), Some(0));
    assert_eq!(select_step(-1, 3, -1), Some(0));
    assert_eq!(select_step(0, 0, 1), None);
}

#[test]
fn page_jumps_between_settings_sections() {
    use SettingsSlot::*;
    let slots = settings_slots(&SettingsLayout {
        servers: 1,
        audio: true,
        audio_registered: true,
        ..Default::default()
    });
    let jump =
        |cur: Option<SettingsSlot>, d| section_jump(&slots, cur.map(|c| (c, -1)), d).map(|s| s.0);
    assert_eq!(jump(Option::None, 1), Some(Theme));
    assert_eq!(jump(Some(Sort), 1), Some(SecondScreen));
    assert_eq!(jump(Some(SecondScreen), 1), Some(UiSounds));
    assert_eq!(jump(Some(OutputVolume), 1), Some(Refresh));
    assert_eq!(jump(Some(Refresh), 1), Some(UpdateSpice));
    assert_eq!(jump(Some(IncludePre), 1), Some(PinField));
    assert_eq!(jump(Some(PinField), 1), Some(OpenLog));
    // The last section stays put.
    assert_eq!(jump(Some(OpenConfig), 1), Some(OpenConfig));
    // Back: to the top of the section first, then to the one before.
    assert_eq!(jump(Some(Reload), -1), Some(OpenLog));
    assert_eq!(jump(Some(OpenLog), -1), Some(PinField));
    assert_eq!(jump(Some(UpdateBefore), -1), Some(UpdateSpice));
    assert_eq!(jump(Some(UpdateSpice), -1), Some(Refresh));
    assert_eq!(jump(Some(Zoom), -1), Some(Theme));
    assert_eq!(jump(Some(Theme), -1), Some(Theme));
    assert_eq!(jump(Option::None, -1), Some(OpenLog));
    // A server row is in the SERVERS section.
    assert_eq!(
        section_jump(&slots, Some((Server, 0)), 1),
        Some((UpdateSpice, -1))
    );
}

#[test]
fn every_slot_has_a_section_in_order() {
    let slots = only(&settings_slots(&SettingsLayout {
        servers: 2,
        attract: true,
        second_screen: true,
        monitors: 2,
        touch_routing: true,
        audio: true,
        audio_action: true,
        audio_registered: true,
        loopback: true,
        has_pin: true,
        ui_sounds: true,
        ..Default::default()
    }));
    let secs: Vec<u8> = slots.iter().map(|&s| settings_section(s)).collect();
    assert!(secs.windows(2).all(|w| w[0] <= w[1]), "{slots:?}");
}

#[test]
fn a_vanished_slot_hands_focus_to_its_neighbour() {
    use SettingsSlot::*;
    let before = only(&settings_slots(&SettingsLayout {
        audio: true,
        audio_action: true,
        ..Default::default()
    }));
    // Install finished: its button is gone, Uninstall and the rest appear.
    let after = only(&settings_slots(&SettingsLayout {
        audio: true,
        audio_registered: true,
        ..Default::default()
    }));
    assert_eq!(
        survivor(&before, &after, AudioInstall, 1),
        Some(AudioUninstall)
    );
    assert_eq!(
        survivor(&before, &after, AudioInstall, -1),
        Some(OutputVolume)
    );
    // Removing the PIN takes Remove and Unlock with it.
    let with = only(&settings_slots(&SettingsLayout {
        has_pin: true,
        ..Default::default()
    }));
    let without = only(&settings_slots(&SettingsLayout::default()));
    assert_eq!(survivor(&with, &without, PinRemove, 1), Some(OpenLog));
    assert_eq!(survivor(&with, &without, PinRemove, -1), Some(PinSet));
    // Never seen: no guess.
    assert_eq!(survivor(&without, &with, Unlock, 1), Option::None);
}

fn only(slots: &[(SettingsSlot, i32)]) -> Vec<SettingsSlot> {
    slots.iter().map(|&(s, _)| s).collect()
}

#[test]
fn settings_minimal_layout() {
    use SettingsSlot::*;
    let slots = settings_slots(&SettingsLayout::default());
    assert_eq!(
        only(&slots),
        vec![
            Theme,
            Sort,
            Zoom,
            Fullscreen,
            Attract,
            Autostart,
            RelaunchCrash,
            LauncherUpdates,
            CheckLauncher,
            SecondScreen,
            UiSounds,
            AddServer,
            UpdateSpice,
            UpdateBefore,
            IncludePre,
            PinField,
            PinSet,
            OpenLog,
            OpenConfig,
            Reload,
        ]
    );
}

#[test]
fn settings_servers_get_a_refresh_slot_and_one_row_each() {
    use SettingsSlot::*;
    let slots = settings_slots(&SettingsLayout {
        servers: 2,
        ..Default::default()
    });
    let at = slots.iter().position(|&(s, _)| s == Refresh).unwrap();
    assert_eq!(
        &slots[at..at + 4],
        &[(Refresh, -1), (Server, 0), (Server, 1), (AddServer, -1)]
    );
}

#[test]
fn settings_dependent_rows_follow_their_parent() {
    use SettingsSlot::*;
    let slots = only(&settings_slots(&SettingsLayout {
        attract: true,
        second_screen: true,
        monitors: 2,
        has_pin: true,
        ui_sounds: true,
        ..Default::default()
    }));
    let after = |a| slots[slots.iter().position(|&s| s == a).unwrap() + 1];
    assert_eq!(after(Attract), AttractShuffle);
    assert_eq!(after(AttractShuffle), Autostart);
    assert_eq!(after(SecondScreen), SecondScreenNoTouch);
    assert_eq!(after(SecondScreenNoTouch), Monitor);
    assert_eq!(after(Monitor), UiSounds);
    assert_eq!(after(UiSounds), UiSoundLevel);
    assert_eq!(after(PinCurrent), PinField);
    assert_eq!(after(PinSet), PinRemove);
    assert_eq!(after(PinRemove), Unlock);
    // Touch management sits at the end of the subscreen rows, and only
    // where this Windows supports it.
    assert!(!slots.contains(&TouchRouting));
    let slots = only(&settings_slots(&SettingsLayout {
        second_screen: true,
        monitors: 2,
        touch_routing: true,
        ..Default::default()
    }));
    let after = |a| slots[slots.iter().position(|&s| s == a).unwrap() + 1];
    assert_eq!(after(Monitor), TouchRouting);
    let one_monitor = only(&settings_slots(&SettingsLayout {
        second_screen: true,
        monitors: 1,
        touch_routing: true,
        ..Default::default()
    }));
    let after = |a| one_monitor[one_monitor.iter().position(|&s| s == a).unwrap() + 1];
    assert_eq!(after(SecondScreenNoTouch), TouchRouting);
    // Hidden with the rest of the subscreen rows.
    let off = only(&settings_slots(&SettingsLayout {
        touch_routing: true,
        ..Default::default()
    }));
    assert!(!off.contains(&TouchRouting));
}

#[test]
fn settings_current_pin_field_only_once_a_pin_is_set() {
    let without = only(&settings_slots(&SettingsLayout::default()));
    assert!(!without.contains(&SettingsSlot::PinCurrent));
    let with = only(&settings_slots(&SettingsLayout {
        has_pin: true,
        ..Default::default()
    }));
    let at = |s| with.iter().position(|&x| x == s).unwrap();
    assert!(at(SettingsSlot::PinCurrent) < at(SettingsSlot::PinField));
}

#[test]
fn settings_sound_volume_only_while_sounds_are_on() {
    use SettingsSlot::*;
    let off = only(&settings_slots(&SettingsLayout::default()));
    assert!(off.contains(&UiSounds));
    assert!(!off.contains(&UiSoundLevel));
    let on = only(&settings_slots(&SettingsLayout {
        ui_sounds: true,
        ..Default::default()
    }));
    let at = |s| on.iter().position(|&x| x == s).unwrap();
    assert_eq!(at(UiSoundLevel), at(UiSounds) + 1);
    // Both sit in the AUDIO section alongside Marquee ASIO.
    assert_eq!(settings_section(UiSounds), settings_section(AudioDriver));
    assert_eq!(
        settings_section(UiSoundLevel),
        settings_section(AudioDriver)
    );
    // The level is a select (stepped by ←/→, applied at once), not deferred.
    assert!(!deferred(UiSoundLevel));
}

#[test]
fn settings_single_monitor_has_no_monitor_picker() {
    let slots = only(&settings_slots(&SettingsLayout {
        second_screen: true,
        monitors: 1,
        ..Default::default()
    }));
    assert!(!slots.contains(&SettingsSlot::Monitor));
}

#[test]
fn settings_audio_controls_are_reachable() {
    use SettingsSlot::*;
    let registered = SettingsLayout {
        audio: true,
        audio_registered: true,
        loopback: true,
        ..Default::default()
    };
    let slots = only(&settings_slots(&registered));
    for s in [
        AudioUninstall,
        AudioDriver,
        AudioBuffer,
        AudioMirror,
        OutputVolume,
        LoopbackVolume,
    ] {
        assert!(slots.contains(&s), "{s:?} missing");
    }
    assert!(!slots.contains(&AudioInstall));

    // No loopback device: its slider is disabled, so skip it.
    let slots = only(&settings_slots(&SettingsLayout {
        loopback: false,
        ..registered
    }));
    assert!(!slots.contains(&LoopbackVolume));

    // Not installed yet: only the install button.
    let slots = only(&settings_slots(&SettingsLayout {
        audio: true,
        audio_action: true,
        ..Default::default()
    }));
    assert!(slots.contains(&AudioInstall));
    assert!(!slots.contains(&AudioDriver));

    // No driver in this build: nothing from the section.
    let slots = only(&settings_slots(&SettingsLayout::default()));
    assert!(!slots
        .iter()
        .any(|s| matches!(s, AudioInstall | AudioDriver | OutputVolume)));
}

#[test]
fn launcher_release_is_a_separate_conditional_action_in_general() {
    use SettingsSlot::*;
    let before = settings_slots(&SettingsLayout::default());
    assert!(!before.contains(&(ViewLauncherRelease, -1)));
    let after = settings_slots(&SettingsLayout {
        launcher_newer: true,
        ..Default::default()
    });
    assert_eq!(
        step(&after, Some((CheckLauncher, -1)), 1),
        Some((ViewLauncherRelease, -1))
    );
    assert_eq!(
        settings_section(ViewLauncherRelease),
        settings_section(CheckLauncher)
    );
    assert_eq!(
        survivor(&after, &before, (ViewLauncherRelease, -1), -1),
        Some((CheckLauncher, -1))
    );
}

#[test]
fn every_checkbox_slot_has_its_toggle() {
    use SettingsSlot::*;
    for slot in [
        UpdateBefore,
        IncludePre,
        Fullscreen,
        Attract,
        AttractShuffle,
        SecondScreen,
        SecondScreenNoTouch,
        TouchRouting,
        Autostart,
        RelaunchCrash,
        LauncherUpdates,
    ] {
        assert!(pref_toggle(slot).is_some(), "{slot:?}");
    }
    assert!(pref_toggle(Theme).is_none());
}

#[test]
fn volume_steps_stop_at_unity_and_the_ends() {
    assert_eq!(step_volume(50, 1), 55);
    assert_eq!(step_volume(95, 1), 100);
    assert_eq!(step_volume(100, 1), 105);
    // Off-grid values from a pointer drag catch on unity either way.
    assert_eq!(step_volume(97, 1), 100);
    assert_eq!(step_volume(103, -1), 100);
    assert_eq!(step_volume(2, -1), 0);
    assert_eq!(step_volume(198, 1), 200);
}

#[test]
fn game_editor_slots_per_kind() {
    use GameEditorSlot::*;
    assert_eq!(
        game_editor_slots(GameKind::Spice, true),
        vec![
            Kind,
            Name,
            Folder,
            FolderBrowse,
            Server,
            SpiceBinary,
            Autoupdate,
            Args,
            CoverChoose,
            CoverClear,
            BannerChoose,
            BannerClear,
            Rotation,
            TouchMain,
            Cancel,
            Save,
        ]
    );
    // The touch option is on every kind, right after the rotation.
    for kind in [
        GameKind::Spice,
        GameKind::Segatools,
        GameKind::Steam,
        GameKind::Generic,
    ] {
        let s = game_editor_slots(kind, false);
        let at = s.iter().position(|&x| x == Rotation).unwrap();
        assert_eq!(s[at + 1], TouchMain, "{kind:?}");
    }
    let steam = game_editor_slots(GameKind::Steam, false);
    assert_eq!(&steam[..4], &[Kind, SteamAppid, SteamPick, Name]);
    assert!(steam.contains(&Track) && steam.contains(&Delete));
    assert!(!steam.contains(&Folder));
    let generic = game_editor_slots(GameKind::Generic, true);
    assert!(
        generic.contains(&Workdir)
            && generic.contains(&Args)
            && !generic.contains(&Server)
            && generic.contains(&Track)
    );
    let sega = game_editor_slots(GameKind::Segatools, true);
    assert!(sega.contains(&Server) && sega.contains(&Target) && sega.contains(&Track));
    assert!(!sega.contains(&Args) && !sega.contains(&Workdir));
}

/// A build without arcade, subscreen, or audio support.
fn bare() -> SettingsLayout {
    SettingsLayout {
        has_arcade: false,
        has_subscreen: false,
        has_sounds: false,
        has_asio: false,
        ..Default::default()
    }
}

#[test]
fn settings_without_windows_cards() {
    use SettingsSlot::*;
    // Everything a Windows layout would add is switched on; none of it shows.
    let l = SettingsLayout {
        servers: 2,
        second_screen: true,
        monitors: 2,
        touch_routing: true,
        audio: true,
        audio_action: true,
        audio_registered: true,
        loopback: true,
        ui_sounds: true,
        ..bare()
    };
    let slots = settings_slots(&l);
    assert!(slots.iter().all(|s| s.1 == -1), "no server rows");
    assert_eq!(
        only(&slots),
        vec![
            Theme,
            Sort,
            Zoom,
            Fullscreen,
            Attract,
            Autostart,
            RelaunchCrash,
            LauncherUpdates,
            CheckLauncher,
            PinField,
            PinSet,
            OpenLog,
            OpenConfig,
            Reload,
        ]
    );
    // Kiosk's own options still follow their state.
    let pinned = only(&settings_slots(&SettingsLayout {
        attract: true,
        has_pin: true,
        ..bare()
    }));
    assert_eq!(
        &pinned[..13],
        &[
            Theme,
            Sort,
            Zoom,
            Fullscreen,
            Attract,
            AttractShuffle,
            Autostart,
            RelaunchCrash,
            LauncherUpdates,
            CheckLauncher,
            PinCurrent,
            PinField,
            PinSet,
        ]
    );
    assert_eq!(&pinned[13..15], &[PinRemove, Unlock]);
    let secs: Vec<u8> = pinned.iter().map(|&s| settings_section(s)).collect();
    assert!(secs.windows(2).all(|w| w[0] <= w[1]), "{secs:?}");
}

#[test]
fn page_jumps_without_windows_cards() {
    use SettingsSlot::*;
    let slots = settings_slots(&SettingsLayout {
        servers: 1,
        audio: true,
        audio_registered: true,
        ..bare()
    });
    let jump =
        |cur: Option<SettingsSlot>, d| section_jump(&slots, cur.map(|c| (c, -1)), d).map(|s| s.0);
    assert_eq!(jump(Option::None, 1), Some(Theme));
    assert_eq!(jump(Some(Theme), 1), Some(PinField));
    assert_eq!(jump(Some(Attract), 1), Some(PinField));
    assert_eq!(jump(Some(Autostart), 1), Some(PinField));
    assert_eq!(jump(Some(PinField), 1), Some(OpenLog));
    assert_eq!(jump(Some(Reload), 1), Some(Reload));
    assert_eq!(jump(Some(OpenLog), -1), Some(PinField));
    assert_eq!(jump(Some(RelaunchCrash), -1), Some(Theme));
    assert_eq!(jump(Some(PinField), -1), Some(Theme));
    assert_eq!(jump(Some(Theme), -1), Some(Theme));
    assert_eq!(jump(Option::None, -1), Some(OpenLog));
}

#[test]
fn server_profiles_remain_available_without_the_spice_updater() {
    let settings = only(&settings_slots(&SettingsLayout {
        has_arcade: true,
        has_spice_updater: false,
        ..Default::default()
    }));
    assert!(settings.contains(&SettingsSlot::AddServer));
    assert!(!settings.contains(&SettingsSlot::UpdateSpice));
    assert!(!settings.contains(&SettingsSlot::UpdateBefore));
    let slots = game_editor_slots_for(GameKind::Spice, false, true, false, false, false);
    assert!(slots.contains(&GameEditorSlot::Rotation));
    assert!(!slots.contains(&GameEditorSlot::TouchMain));
    assert!(slots.contains(&GameEditorSlot::Server));
    assert!(slots.contains(&GameEditorSlot::Args));
    assert!(!slots.contains(&GameEditorSlot::Autoupdate));
}

#[test]
fn linux_settings_include_the_second_screen_without_touch_routing() {
    use SettingsSlot::*;
    let slots = settings_slots(&SettingsLayout {
        has_subscreen: true,
        has_touch_routing: false,
        second_screen: true,
        monitors: 3,
        // Even a stale availability flag must not expose the Windows control.
        touch_routing: true,
        has_asio: false,
        ..Default::default()
    });
    assert!(only(&slots)
        .windows(4)
        .any(|s| s == [SecondScreen, SecondScreenNoTouch, Monitor, UiSounds]));
    assert!(!only(&slots).contains(&TouchRouting));
    assert_eq!(
        section_jump(&slots, Some((Monitor, -1)), 1),
        Some((UiSounds, -1))
    );
}

#[test]
fn linux_settings_include_sound_and_updater_with_optional_spice2tux_button() {
    use SettingsSlot::*;
    for has_spice2tux in [false, true] {
        let slots = settings_slots(&SettingsLayout {
            has_arcade: true,
            has_spice_updater: true,
            has_sounds: true,
            ui_sounds: true,
            has_spice2tux,
            ..bare()
        });
        let mut expected = vec![
            UiSounds,
            UiSoundLevel,
            AddServer,
            UpdateSpice,
            UpdateBefore,
            IncludePre,
        ];
        if has_spice2tux {
            expected.push(OpenSpice2tux);
            assert_eq!(
                section_jump(&slots, Some((OpenSpice2tux, -1)), -1),
                Some((UpdateSpice, -1))
            );
            assert_eq!(
                section_jump(&slots, Some((OpenSpice2tux, -1)), 1),
                Some((PinField, -1))
            );
        }
        let middle: Vec<_> = only(&slots)
            .into_iter()
            .filter(|&s| (1..=4).contains(&settings_section(s)))
            .collect();
        assert_eq!(middle, expected);
    }
}

#[test]
fn linux_editor_places_the_runner_after_autoupdate_only_for_spice() {
    use GameEditorSlot::*;
    let slots = |kind, installed| game_editor_slots_for(kind, false, false, false, true, installed);
    let with = slots(GameKind::Spice, true);
    assert!(with
        .windows(4)
        .any(|s| s == [SpiceBinary, Autoupdate, Spice2tuxGui, Args]));
    let without = slots(GameKind::Spice, false);
    assert!(without
        .windows(3)
        .any(|s| s == [SpiceBinary, Autoupdate, Args]));
    assert!(!without.contains(&Spice2tuxGui));
    for kind in [GameKind::Segatools, GameKind::Steam, GameKind::Generic] {
        assert_eq!(slots(kind, true), slots(kind, false));
    }
}

#[test]
fn game_editor_without_rotation_or_subscreen() {
    use GameEditorSlot::*;
    for kind in [GameKind::Steam, GameKind::Generic] {
        for is_new in [true, false] {
            let s = game_editor_slots_for(kind, is_new, false, false, false, false);
            assert!(
                !s.contains(&Rotation) && !s.contains(&TouchMain),
                "{kind:?}"
            );
            // The art pickers lead straight into the footer.
            let at = s.iter().position(|&x| x == BannerClear).unwrap();
            let next = if is_new { Cancel } else { Delete };
            assert_eq!(s[at + 1], next, "{kind:?}");
            // Otherwise the same as the full layout.
            let full: Vec<_> = game_editor_slots(kind, is_new)
                .into_iter()
                .filter(|x| !matches!(x, Rotation | TouchMain))
                .collect();
            assert_eq!(s, full);
        }
    }
    let steam = game_editor_slots_for(GameKind::Steam, false, false, false, false, false);
    assert_eq!(&steam[..4], &[Kind, SteamAppid, SteamPick, Name]);
    let generic = game_editor_slots_for(GameKind::Generic, true, false, false, false, false);
    assert_eq!(
        generic,
        vec![
            Kind,
            Name,
            Target,
            TargetBrowse,
            Workdir,
            WorkdirBrowse,
            Args,
            Track,
            CoverChoose,
            CoverClear,
            BannerChoose,
            BannerClear,
            Cancel,
            Save,
        ]
    );
}

fn rows(r: &[(&str, bool)]) -> Vec<RowLayout> {
    r.iter().map(|&(a, b)| (a.into(), b)).collect()
}

fn cs(slot: ControlsSlot, pad: i32, action: &str) -> ControlsFocus {
    (slot, pad, action.into())
}

fn kinds(slots: &[ControlsFocus]) -> Vec<ControlsSlot> {
    slots.iter().map(|s| s.0).collect()
}

/// Keyboard open with two rows (launch bound), force-stop unset, and two
/// controllers, the second open with two rows (back bound).
fn controls_layout() -> ControlsLayout {
    ControlsLayout {
        kb_expanded: true,
        kb_rows: rows(&[("launch", true), ("edit", false)]),
        force_stop: Some(false),
        pads: vec![
            PadLayout {
                expanded: false,
                rows: rows(&[("launch", true)]),
            },
            PadLayout {
                expanded: true,
                rows: rows(&[("back", true), ("favorite", false)]),
            },
        ],
    }
}

#[test]
fn controls_closed_layout_is_headers_and_buttons() {
    use ControlsSlot::*;
    let slots = controls_slots(&ControlsLayout {
        kb_rows: rows(&[("launch", true)]),
        force_stop: Some(true),
        pads: vec![PadLayout {
            expanded: false,
            rows: rows(&[("launch", true)]),
        }],
        ..Default::default()
    });
    // Closed sections show none of their rows.
    assert_eq!(
        slots,
        vec![
            cs(KbSection, -1, ""),
            cs(AddPad, -1, ""),
            cs(PadHeader, 0, ""),
            cs(PadRename, 0, ""),
            cs(PadRemove, 0, ""),
        ]
    );
    // No controllers: only the two.
    assert_eq!(
        kinds(&controls_slots(&ControlsLayout::default())),
        [KbSection, AddPad]
    );
}

#[test]
fn controls_open_sections_list_their_rows_in_order() {
    use ControlsSlot::*;
    let slots = controls_slots(&controls_layout());
    assert_eq!(
        slots,
        vec![
            cs(KbSection, -1, ""),
            cs(KbBind, -1, "launch"),
            cs(KbClear, -1, "launch"),
            // Unbound: nothing to clear.
            cs(KbBind, -1, "edit"),
            cs(ForceStop, -1, ""),
            cs(AddPad, -1, ""),
            cs(PadHeader, 0, ""),
            cs(PadRename, 0, ""),
            cs(PadRemove, 0, ""),
            cs(PadHeader, 1, ""),
            cs(PadRename, 1, ""),
            cs(PadRemove, 1, ""),
            cs(PadRelative, 1, ""),
            cs(PadBind, 1, "back"),
            cs(PadClear, 1, "back"),
            cs(PadBind, 1, "favorite"),
        ]
    );
    // Not elevated: no force-stop row; set: its clear button too.
    let mut l = controls_layout();
    l.force_stop = Option::None;
    assert!(!kinds(&controls_slots(&l)).contains(&ForceStop));
    l.force_stop = Some(true);
    let k = kinds(&controls_slots(&l));
    let at = k.iter().position(|&s| s == ForceStop).unwrap();
    assert_eq!(k[at + 1], ForceStopClear);
}

#[test]
fn controls_up_down_skip_clear_buttons_and_left_right_walk_them() {
    use ControlsSlot::*;
    let slots = controls_slots(&controls_layout());
    let launch = cs(KbBind, -1, "launch");
    // ↑/↓: row to row.
    assert_eq!(
        controls_step(&slots, Some(launch.clone()), 1, true),
        Some(cs(KbBind, -1, "edit"))
    );
    // From a clear button, by its row.
    assert_eq!(
        controls_step(&slots, Some(cs(KbClear, -1, "launch")), 1, true),
        Some(cs(KbBind, -1, "edit"))
    );
    assert_eq!(
        controls_step(&slots, Some(cs(KbClear, -1, "launch")), -1, true),
        Some(cs(KbSection, -1, ""))
    );
    // A walk with ←/→ visits it.
    assert_eq!(
        controls_step(&slots, Some(launch), 1, false),
        Some(cs(KbClear, -1, "launch"))
    );
    // Entering: the top, or the bottom going up.
    assert_eq!(
        controls_step(&slots, Option::None, 1, true),
        Some(cs(KbSection, -1, ""))
    );
    assert_eq!(
        controls_step(&slots, Option::None, -1, true),
        Some(cs(PadBind, 1, "favorite"))
    );
}

#[test]
fn controls_focus_follows_a_vanished_slot_home() {
    use ControlsSlot::*;
    let mut l = controls_layout();
    // The bind was cleared: its clear button goes, the row's bind stays.
    l.pads[1].rows = rows(&[("back", false), ("favorite", false)]);
    let slots = controls_slots(&l);
    assert_eq!(
        controls_home(&slots, cs(PadClear, 1, "back")),
        Some(cs(PadBind, 1, "back"))
    );
    // The controller closed: its rows go to its header.
    l.pads[1].expanded = false;
    let slots = controls_slots(&l);
    assert_eq!(
        controls_home(&slots, cs(PadBind, 1, "favorite")),
        Some(cs(PadHeader, 1, ""))
    );
    assert_eq!(
        controls_step(&slots, Some(cs(PadRelative, 1, "")), 1, true),
        Some(cs(PadRename, 1, ""))
    );
    // The keyboard closed: to its header.
    l.kb_expanded = false;
    let slots = controls_slots(&l);
    assert_eq!(
        controls_home(&slots, cs(ForceStop, -1, "")),
        Some(cs(KbSection, -1, ""))
    );
    // The controller was removed: no home, so a move enters afresh.
    l.pads.pop();
    let slots = controls_slots(&l);
    assert_eq!(controls_home(&slots, cs(PadRemove, 1, "")), Option::None);
    assert_eq!(
        controls_step(&slots, Some(cs(PadRemove, 1, "")), 1, true),
        Some(cs(KbSection, -1, ""))
    );
}

#[test]
fn controls_left_right_with_up_down() {
    use ControlsSlot::*;
    let slots = controls_slots(&controls_layout());
    let adj = |f: ControlsFocus, d| controls_adjust_of(&slots, &f, d);
    // → from a bound row's bind to its clear button, ← back.
    assert_eq!(
        adj(cs(PadBind, 1, "back"), 1),
        ControlsAdjust::Focus(cs(PadClear, 1, "back"))
    );
    assert_eq!(
        adj(cs(PadClear, 1, "back"), -1),
        ControlsAdjust::Focus(cs(PadBind, 1, "back"))
    );
    assert_eq!(adj(cs(PadClear, 1, "back"), 1), ControlsAdjust::Nothing);
    // Unbound: no clear button to go to.
    assert_eq!(adj(cs(PadBind, 1, "favorite"), 1), ControlsAdjust::Nothing);
    assert_eq!(adj(cs(PadBind, 1, "back"), -1), ControlsAdjust::Nothing);
    // Headers open and close; the turntable toggle flips.
    assert_eq!(adj(cs(PadHeader, 0, ""), 1), ControlsAdjust::Expand(true));
    assert_eq!(
        adj(cs(KbSection, -1, ""), -1),
        ControlsAdjust::Expand(false)
    );
    assert_eq!(adj(cs(PadRelative, 1, ""), -1), ControlsAdjust::Flip);
    assert_eq!(adj(cs(AddPad, -1, ""), 1), ControlsAdjust::Nothing);
}

#[test]
fn controls_page_jumps_between_headers() {
    use ControlsSlot::*;
    let slots = controls_slots(&controls_layout());
    let page = |f: Option<ControlsFocus>, d| controls_page_of(&slots, f, d);
    assert_eq!(page(Option::None, 1), Some(cs(KbSection, -1, "")));
    assert_eq!(page(Option::None, -1), Some(cs(PadHeader, 1, "")));
    assert_eq!(
        page(Some(cs(KbBind, -1, "edit")), 1),
        Some(cs(AddPad, -1, ""))
    );
    assert_eq!(
        page(Some(cs(AddPad, -1, "")), 1),
        Some(cs(PadHeader, 0, ""))
    );
    // Back from inside a section: its own header first.
    assert_eq!(
        page(Some(cs(PadBind, 1, "back")), -1),
        Some(cs(PadHeader, 1, ""))
    );
    assert_eq!(
        page(Some(cs(PadHeader, 1, "")), -1),
        Some(cs(PadHeader, 0, ""))
    );
    // The ends stay put.
    assert_eq!(
        page(Some(cs(PadBind, 1, "favorite")), 1),
        Some(cs(PadBind, 1, "favorite"))
    );
    assert_eq!(
        page(Some(cs(KbSection, -1, "")), -1),
        Some(cs(KbSection, -1, ""))
    );
}

#[test]
fn server_editor_slots_follow_the_kind() {
    use ServerEditorSlot::*;
    assert_eq!(
        server_editor_slots(false, true),
        vec![Kind, Name, Url, Pcbid, Cancel, Save]
    );
    assert_eq!(
        server_editor_slots(true, false),
        vec![Kind, Name, Url, Keychip, Delete, Cancel, Save]
    );
}
