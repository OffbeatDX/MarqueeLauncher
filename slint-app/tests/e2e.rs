//! End-to-end headless tests for Marquee Launcher (Slint UI + `marquee-core`).
//!
//! Runs the real `AppWindow`, `MarqueeWindow`, `wiring::*`, `ui_model::*`,
//! `panel_nav`, art cache, and disk persistence against isolated temporary
//! directories using Slint's headless `TestingBackend` with software rendering.
//!
//! Optional visual inspection:
//!   `MARQUEE_E2E_SNAPSHOT_DIR=target/e2e-snapshots cargo test -p marquee-slint --test e2e`
//! writes real rendered PNGs of key screens (720p, 1080p, portrait, light/dark,
//! PIN pad, Settings FocusRing, Session Recap, No Matches) so layout/theme
//! changes can be visually verified alongside functional assertions.

use i_slint_backend_testing::{
    mock_elapsed_time, ElementHandle, TestingBackend, TestingBackendOptions,
};
use marquee_slint::artcache;
use marquee_slint::config::{self, Config, GameEntry, GameStats, ServerProfile};
use marquee_slint::e2e::{cleanup_dir, scratch_dir, TestApp};
use marquee_slint::gamepad::Action;
use marquee_slint::{
    AppWindow, Attract, Audio, GameEdit, GameKind, GuardedAction, Kiosk, MarqueeWindow, MultiTouch,
    Nav, PrefToggle, Prefs, Recap, Selection, Servers, SettingsSlot, Theme,
};
use slint::platform::PointerEventButton;
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, VecModel};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

fn init_headless_backend() {
    slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
        mock_time: true,
        threading: true,
        renderer_name: Some("software".into()),
    })))
    .expect("initialize Slint headless testing backend");
}

fn write_solid_png(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let buf: Vec<u8> = std::iter::repeat_n(rgba, (w * h) as usize)
        .flatten()
        .collect();
    let img = image::RgbaImage::from_raw(w, h, buf).expect("valid rgba buffer");
    img.save(path).expect("write test png");
}

fn seed_config(dir: &Path, cfg: &mut Config) {
    config::set_config_dir_override(Some(dir.to_path_buf()));
    cfg.save_settings().expect("seed settings");
    cfg.save_library().expect("seed library");
    cfg.save_stats().expect("seed stats");
    config::flush_saves();
    config::set_config_dir_override(None);
}

fn make_game(name: &str, exe: &str, icon: &str, banner: &str) -> GameEntry {
    GameEntry {
        name: name.to_string(),
        generic: true,
        exe: exe.to_string(),
        icon_path: icon.to_string(),
        banner: (!banner.is_empty()).then(|| banner.to_string()),
        ..GameEntry::default()
    }
}

/// Two-tick settle: the first short tick instantiates conditional overlays and
/// fires 16 ms `ModalOverlay`/`SessionRecap` entrance timers; the second tick
/// completes slide/fade animations so snapshots and layout queries reflect the
/// settled state.
fn settle_ui() {
    mock_elapsed_time(Duration::from_millis(25));
    mock_elapsed_time(Duration::from_millis(650));
}

fn render_at(app: &AppWindow, width: u32, height: u32, label: &str) -> (u32, u32, bool) {
    app.window().set_size(PhysicalSize::new(width, height));
    app.set_viewport_w(width as i32);
    app.set_viewport_h(height as i32);
    settle_ui();

    let snap = app
        .window()
        .take_snapshot()
        .expect("software renderer snapshot succeeds");
    let (w, h) = (snap.width(), snap.height());
    let bytes = snap.as_bytes();
    let has_non_zero = bytes.iter().any(|&b| b != 0);

    if let Ok(dir) = std::env::var("MARQUEE_E2E_SNAPSHOT_DIR") {
        if !dir.trim().is_empty() {
            let out_dir = PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&out_dir);
            if let Some(img) = image::RgbaImage::from_raw(w, h, bytes.to_vec()) {
                let _ = img.save(out_dir.join(format!("{label}.png")));
            }
        }
    }
    (w, h, has_non_zero)
}

fn render_720p(app: &AppWindow, label: &str) -> (u32, u32, bool) {
    render_at(app, 1280, 720, label)
}

fn scenario_fresh_boot_and_onboarding_wizard() {
    let dir = scratch_dir("fresh_boot");
    let t = TestApp::mount(dir.clone()).expect("mount fresh app");

    assert!(
        t.app.get_first_run(),
        "empty config dir starts in first-run"
    );
    assert!(t.app.get_show_wizard(), "wizard shows on fresh install");
    assert_eq!(t.app.get_games().row_count(), 0);
    assert!(t.app.global::<Theme>().get_dark(), "default theme is dark");

    // Verify accessibility/DOM query API works on the real Slint tree.
    let elems: Vec<ElementHandle> =
        ElementHandle::find_by_element_type_name(&t.app, "Text").collect();
    assert!(!elems.is_empty(), "Slint element tree is inspectable");

    let (w, h, non_zero) = render_720p(&t.app, "01_welcome_dark");
    assert_eq!((w, h), (1280, 720));
    assert!(non_zero, "rendered frame should contain visible pixels");

    // Walk through the first-run wizard steps: Welcome -> Controller -> Server -> Games -> Finish.
    assert_eq!(t.app.get_onboarding_step(), 0);
    t.app.invoke_wizard_activate(0); // Get started
    assert_eq!(t.app.get_onboarding_step(), 1);
    t.app.invoke_wizard_activate(2); // Next from Controller
    let next_step = t.app.get_onboarding_step();
    if next_step == 2 {
        t.app.invoke_wizard_activate(2); // Next from Server (Windows arcade)
    }
    assert_eq!(t.app.get_onboarding_step(), 3);
    let finish_slot = t.app.get_wizard_slots() - 1;
    t.app.invoke_wizard_activate(finish_slot);
    assert!(!t.app.get_show_wizard(), "wizard closes on Finish");
    assert!(t.app.get_welcome(), "empty library shows welcome hub");

    drop(t);
    cleanup_dir(&dir);
}

fn scenario_carousel_nav_favorites_reorder_and_persistence() {
    let dir = scratch_dir("carousel");
    let cover_a = dir.join("art").join("a.png");
    let banner_a = dir.join("art").join("a_banner.png");
    let cover_b = dir.join("art").join("b.png");
    write_solid_png(&cover_a, 64, 64, [230, 50, 60, 255]);
    write_solid_png(&banner_a, 160, 90, [40, 140, 240, 255]);
    write_solid_png(&cover_b, 64, 64, [50, 210, 120, 255]);

    let mut cfg = Config::default();
    cfg.settings.sort_mode = "manual".to_string();
    cfg.library.games = vec![
        make_game(
            "Alpha Beat",
            "alpha.exe",
            cover_a.to_str().unwrap(),
            banner_a.to_str().unwrap(),
        ),
        make_game("Beta Rhythm", "beta.exe", cover_b.to_str().unwrap(), ""),
        make_game("Gamma Arcade", "gamma.exe", "", ""),
    ];
    seed_config(&dir, &mut cfg);

    {
        let t = TestApp::mount(dir.clone()).expect("mount seeded carousel");
        assert!(!t.app.get_first_run());
        assert_eq!(t.app.get_games().row_count(), 3);
        assert_eq!(t.app.get_focused_index(), 0);
        assert_eq!(t.app.get_games().row_data(0).unwrap().name, "Alpha Beat");

        // All 3 games are Generic with 0 favorites -> no dead category/fav chips!
        assert_eq!(t.app.get_filter_chips().row_count(), 0);

        // Navigate right via gamepad -> focus moves to Beta Rhythm.
        t.send_pad_action(Action::NavRight, true);
        assert_eq!(t.app.get_focused_index(), 1);

        // Favorite Beta Rhythm via gamepad -> ★ Favorites chip appears dynamically.
        t.send_pad_action(Action::Favorite, true);
        assert!(t.app.get_games().row_data(1).unwrap().favorite);
        assert_eq!(t.app.get_filter_chips().row_count(), 1);
        assert_eq!(t.app.get_filter_chips().row_data(0).unwrap().id, "fav");

        // Reorder Beta Rhythm left to index 0 via gamepad.
        t.send_pad_action(Action::MoveLeft, true);
        assert_eq!(t.app.get_focused_index(), 0);
        assert_eq!(t.app.get_games().row_data(0).unwrap().name, "Beta Rhythm");
        assert_eq!(t.app.get_games().row_data(1).unwrap().name, "Alpha Beat");

        let (w, h, non_zero) = render_720p(&t.app, "02_carousel_seeded");
        assert_eq!((w, h), (1280, 720));
        assert!(non_zero);

        t.flush_saves();
    }

    // Remount on the same directory and verify favorite + reorder persisted.
    {
        let t = TestApp::mount(dir.clone()).expect("remount after save");
        assert_eq!(t.app.get_games().row_count(), 3);
        let first = t.app.get_games().row_data(0).unwrap();
        assert_eq!(first.name, "Beta Rhythm");
        assert!(first.favorite, "favorite persisted across reload");
    }

    cleanup_dir(&dir);
}

fn scenario_search_smart_chips_sort_and_selection_remove() {
    let dir = scratch_dir("search_remove");
    let mut g_sdvx = GameEntry {
        id: uuid::Uuid::new_v4(),
        name: "Sound Voltex".to_string(),
        folder: "C:\\Games\\SDVX".to_string(),
        ..GameEntry::default()
    };
    let g_iidx = GameEntry {
        id: uuid::Uuid::new_v4(),
        name: "Beatmania IIDX".to_string(),
        steam_appid: 12345,
        ..GameEntry::default()
    };
    let g_chuni = make_game("Chunithm", "chuni.exe", "", "");
    g_sdvx.favorite = true;

    let mut cfg = Config::default();
    cfg.settings.sort_mode = "manual".to_string();
    cfg.stats.games.insert(
        g_iidx.id,
        GameStats {
            launch_count: 10,
            play_seconds: 7200,
            last_played: 1_700_000_200,
            ..GameStats::default()
        },
    );
    cfg.stats.games.insert(
        g_sdvx.id,
        GameStats {
            launch_count: 3,
            play_seconds: 1800,
            last_played: 1_700_000_500,
            ..GameStats::default()
        },
    );
    cfg.library.games = vec![g_sdvx, g_iidx, g_chuni];
    seed_config(&dir, &mut cfg);

    let t = TestApp::mount(dir.clone()).expect("mount search/sort test");
    assert_eq!(t.app.get_games().row_count(), 3);

    // Mixed library (spice + steam + generic + favorite) populates only present kinds + series!
    let chip_ids: Vec<String> = (0..t.app.get_filter_chips().row_count())
        .map(|i| t.app.get_filter_chips().row_data(i).unwrap().id.to_string())
        .collect();
    assert!(chip_ids.contains(&"fav".to_string()));
    assert!(chip_ids.contains(&"kind:spice".to_string()));
    assert!(chip_ids.contains(&"kind:steam".to_string()));
    assert!(chip_ids.contains(&"kind:generic".to_string()));
    assert!(
        !chip_ids.contains(&"kind:sega".to_string()),
        "empty segatools category should be hidden"
    );

    // Cycle Sort mode: Manual -> Recently played -> Most played -> Manual.
    let prefs = t.app.global::<Prefs>();
    prefs.invoke_sort_selected(2); // Most played -> IIDX (7200s) first!
    assert_eq!(
        t.app.get_games().row_data(0).unwrap().name,
        "Beatmania IIDX"
    );
    prefs.invoke_sort_selected(1); // Recently played -> SDVX (last_played 500) first!
    assert_eq!(t.app.get_games().row_data(0).unwrap().name, "Sound Voltex");
    prefs.invoke_sort_selected(0); // Back to Manual

    // Filter by non-matching search string -> shows No matches + Clear search button.
    t.app.set_search_text("zzzzzz".into());
    t.app.invoke_search_changed();
    assert_eq!(t.app.get_games().row_count(), 0);
    let (w, h, non_zero) = render_720p(&t.app, "06_no_matches_clear");
    assert_eq!((w, h), (1280, 720));
    assert!(non_zero);

    // Click the real rendered "Clear search" button via Slint hit-testing!
    let clear_btn = ElementHandle::find_by_element_type_name(&t.app, "Text")
        .find(|el| el.accessible_label().as_deref() == Some("Clear search"))
        .expect("Clear search button text should be rendered in No matches state");
    clear_btn.mock_single_click(PointerEventButton::Left);
    assert!(
        t.app.get_search_text().is_empty(),
        "clicking Clear search clears active search"
    );
    assert_eq!(t.app.get_games().row_count(), 3);

    // Controller/keyboard Launch & Back also clear an active No matches search.
    t.app.set_search_text("zzzzzz".into());
    t.app.invoke_search_changed();
    assert_eq!(t.app.get_games().row_count(), 0);
    t.send_pad_action(Action::Launch, true);
    assert!(t.app.get_search_text().is_empty());
    assert_eq!(t.app.get_games().row_count(), 3);

    t.app.set_search_text("Chuni".into());
    t.app.invoke_search_changed();
    assert_eq!(t.app.get_games().row_count(), 1);
    assert_eq!(t.app.get_games().row_data(0).unwrap().name, "Chunithm");

    // Pressing Back (Escape / B) clears the active search in one press.
    t.send_pad_action(Action::Back, true);
    assert!(t.app.get_search_text().is_empty());
    assert_eq!(t.app.get_games().row_count(), 3);

    // Multi-select item 1 (Beatmania IIDX), request remove, confirm remove.
    t.app.global::<Selection>().invoke_toggle(1);
    assert_eq!(t.app.global::<Selection>().get_count(), 1);
    t.app
        .global::<Kiosk>()
        .invoke_guarded(GuardedAction::Remove);
    assert!(t.app.global::<Selection>().get_confirm_open());
    assert_eq!(t.app.global::<Selection>().get_remove_count(), 1);

    t.app.global::<Selection>().invoke_confirm_remove();
    assert!(!t.app.global::<Selection>().get_confirm_open());
    assert_eq!(t.app.get_games().row_count(), 2);
    assert_eq!(t.app.get_games().row_data(0).unwrap().name, "Sound Voltex");
    assert_eq!(t.app.get_games().row_data(1).unwrap().name, "Chunithm");

    t.flush_saves();
    drop(t);

    let t2 = TestApp::mount(dir.clone()).expect("remount after remove");
    assert_eq!(t2.app.get_games().row_count(), 2);
    drop(t2);
    cleanup_dir(&dir);
}

fn scenario_game_and_server_editors() {
    let dir = scratch_dir("editors");
    let exe = dir.join("my_game.exe");
    std::fs::write(&exe, b"stub").unwrap();

    let mut cfg = Config::default();
    cfg.settings.sort_mode = "manual".to_string();
    seed_config(&dir, &mut cfg);

    {
        let t = TestApp::mount(dir.clone()).expect("mount editors test");
        assert_eq!(t.app.get_games().row_count(), 0);

        t.app.invoke_game_add();
        assert!(t.app.get_game_editor_open());
        let ed = t.app.global::<GameEdit>();
        ed.set_kind(GameKind::Generic);
        ed.set_name("Test Rhythm Game".into());
        ed.set_target(exe.to_str().unwrap().into());
        ed.set_track("rhythm.exe".into());
        ed.set_rotation_index(4);
        ed.set_args("--launch-product=league_of_legends\n--launch-patchline=live".into());
        ed.invoke_save();

        assert!(
            !t.app.get_game_editor_open(),
            "editor closes after valid save (error: {})",
            ed.get_error()
        );
        assert_eq!(t.app.get_games().row_count(), 1);
        assert_eq!(
            t.app.get_games().row_data(0).unwrap().name,
            "Test Rhythm Game"
        );
        assert_eq!(
            t.cfg.borrow().library.games[0].args,
            vec![
                "--launch-product=league_of_legends".to_string(),
                "--launch-patchline=live".to_string(),
            ]
        );

        let srv = t.app.global::<Servers>();
        srv.invoke_add();
        assert!(t.app.get_server_editor_open());
        srv.set_name("Local Arcade".into());
        srv.set_url("http://127.0.0.1:8080".into());
        srv.set_pcbid("0120A0B1C2D3E4F5".into());
        srv.set_segatools(false);
        srv.invoke_save();

        assert!(
            !t.app.get_server_editor_open(),
            "server editor closes after valid save (error: {})",
            srv.get_error()
        );
        assert_eq!(srv.get_names().row_count(), 1);
        assert_eq!(srv.get_names().row_data(0).unwrap(), "Local Arcade");

        t.flush_saves();
    }

    {
        let t = TestApp::mount(dir.clone()).expect("remount after editors");
        assert_eq!(t.app.get_games().row_count(), 1);
        assert_eq!(
            t.app.get_games().row_data(0).unwrap().name,
            "Test Rhythm Game"
        );
        assert_eq!(
            t.cfg.borrow().library.games[0].args,
            vec![
                "--launch-product=league_of_legends".to_string(),
                "--launch-patchline=live".to_string(),
            ]
        );
        t.app.invoke_game_edit();
        assert!(t.app.get_game_editor_open());
        assert_eq!(t.cfg.borrow().library.games[0].screen_rotation, Some(270));
        assert_eq!(t.app.global::<GameEdit>().get_rotation_index(), 4);
        assert_eq!(t.app.global::<GameEdit>().get_track(), "rhythm.exe");
        assert_eq!(
            t.app.global::<GameEdit>().get_args(),
            "--launch-product=league_of_legends\n--launch-patchline=live"
        );
        t.app.set_game_editor_open(false);
        let srv = t.app.global::<Servers>();
        assert_eq!(srv.get_names().row_count(), 1);
        assert_eq!(srv.get_names().row_data(0).unwrap(), "Local Arcade");
    }

    cleanup_dir(&dir);
}

fn scenario_settings_theme_clock_and_reload() {
    let dir = scratch_dir("settings");
    let mut cfg = Config::default();
    cfg.library.servers.push(ServerProfile {
        name: "Default".to_string(),
        url: "http://127.0.0.1:8080".to_string(),
        pcbid: String::new(),
        segatools: false,
        keychip: String::new(),
        ..ServerProfile::default()
    });
    seed_config(&dir, &mut cfg);

    {
        let t = TestApp::mount(dir.clone()).expect("mount settings test");
        assert!(t.app.global::<Theme>().get_dark());
        assert!(
            t.app.get_welcome(),
            "empty library with a server still shows clean welcome hub"
        );

        let prefs = t.app.global::<Prefs>();
        let light_idx = (0..prefs.get_theme_names().row_count())
            .find(|&i| {
                prefs
                    .get_theme_names()
                    .row_data(i)
                    .is_some_and(|s| s.to_ascii_lowercase().contains("light"))
            })
            .expect("light theme choice exists") as i32;
        prefs.invoke_theme_selected(light_idx);
        assert!(
            !t.app.global::<Theme>().get_dark(),
            "theme switched to light"
        );

        let was_12h = t.cfg.borrow().settings.clock_12h;
        t.app.invoke_toggle_clock();
        assert_eq!(t.cfg.borrow().settings.clock_12h, !was_12h);

        let was_attract = prefs.get_attract();
        assert!(!prefs.get_launcher_updates());
        prefs.invoke_toggled(PrefToggle::LauncherUpdates, true);
        assert!(t.cfg.borrow().settings.launcher_updates);
        prefs.invoke_toggled(PrefToggle::Attract, !was_attract);
        assert_eq!(prefs.get_attract(), !was_attract);

        let (w, h, non_zero) = render_720p(&t.app, "03_light_theme");
        assert_eq!((w, h), (1280, 720));
        assert!(non_zero);

        t.flush_saves();
    }

    {
        let t = TestApp::mount(dir.clone()).expect("remount settings test");
        assert!(t.app.global::<Prefs>().get_launcher_updates());
        assert!(
            !t.app.global::<Theme>().get_dark(),
            "light theme persisted across reload"
        );
    }

    cleanup_dir(&dir);
}

fn scenario_failed_save_reload() {
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    let dir = scratch_dir("locked_reload");
    let mut cfg = Config::default();
    seed_config(&dir, &mut cfg);
    let t = TestApp::mount(dir.clone()).unwrap();
    t.app.set_settings_open(true);
    settle_ui();
    let prefs = t.app.global::<Prefs>();
    let original = t.cfg.borrow().settings.clock_12h;
    // Unix allows replacing an open file. Block the atomic rename with a
    // directory at the destination, keeping the previous settings to restore.
    #[cfg(target_os = "linux")]
    {
        std::fs::rename(t.path("settings.json"), t.path("saved.json")).unwrap();
        std::fs::create_dir(t.path("settings.json")).unwrap();
    }
    #[cfg(windows)]
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(t.path("settings.json"))
        .unwrap();
    t.app.invoke_toggle_clock();
    prefs.invoke_reload();
    settle_ui();
    assert!(t
        .app
        .global::<marquee_slint::Toast>()
        .get_msg()
        .contains("settings.json"));
    assert_eq!(t.cfg.borrow().settings.clock_12h, !original);
    #[cfg(windows)]
    drop(file);
    #[cfg(target_os = "linux")]
    {
        std::fs::remove_dir(t.path("settings.json")).unwrap();
        std::fs::rename(t.path("saved.json"), t.path("settings.json")).unwrap();
    }
    prefs.invoke_reload();
    settle_ui();
    assert_eq!(t.cfg.borrow().settings.clock_12h, !original);
    drop(t);
    cleanup_dir(&dir);
}

fn scenario_kiosk_pin_gate_and_controller_panel_nav() {
    let dir = scratch_dir("pin_and_nav");
    let mut cfg = Config::default();
    cfg.settings.kiosk_pin = marquee_slint::pin::make_record("1234");
    cfg.settings.kiosk_unlock_secs = 0;
    cfg.library.games = vec![make_game("Arcade One", "one.exe", "", "")];
    seed_config(&dir, &mut cfg);

    let t = TestApp::mount(dir.clone()).expect("mount pin/nav test");
    assert!(t.app.global::<Kiosk>().get_has_pin());
    let marquee = t.attach_marquee();
    for (name, window) in [("main", t.app.window()), ("marquee", marquee.window())] {
        window.dispatch_event(slint::platform::WindowEvent::CloseRequested);
        assert!(
            t.app.get_pin_open(),
            "{name} close must request the kiosk PIN"
        );
        assert_eq!(t.app.global::<Kiosk>().get_pending(), GuardedAction::Quit);
        t.send_pad_action(Action::Back, true);
        assert!(!t.app.get_pin_open());
    }
    t.app.set_preparing(true);
    t.app.invoke_mirror_changed();
    assert!(marquee.get_preparing());
    t.send_pad_action(Action::Settings, true);
    assert!(!t.app.get_pin_open(), "preparation owns cabinet input");
    assert!(render_at(&t.app, 960, 540, "preparing_launch").2);
    t.app.set_preparing(false);
    t.app.invoke_mirror_changed();
    assert!(!marquee.get_preparing());
    drop(marquee);

    // Requesting Settings while PIN-locked opens the PIN pad, not Settings.
    t.send_pad_action(Action::Settings, true);
    assert!(t.app.get_pin_open());
    assert!(!t.app.get_settings_open());

    let (w, h, non_zero) = render_720p(&t.app, "04_pin_pad");
    assert_eq!((w, h), (1280, 720));
    assert!(non_zero);

    // Wrong PIN shows error and keeps Settings closed.
    let kiosk = t.app.global::<Kiosk>();
    for d in ["9", "9", "9", "9"] {
        kiosk.invoke_digit(d.into());
    }
    kiosk.invoke_ok();
    assert!(t.app.get_pin_open());
    assert!(!t.app.get_settings_open());
    assert!(!kiosk.get_pad_error().is_empty());

    // Correct PIN unlocks and opens Settings!
    for d in ["1", "2", "3", "4"] {
        kiosk.invoke_digit(d.into());
    }
    kiosk.invoke_ok();
    assert!(!t.app.get_pin_open());
    assert!(t.app.get_settings_open());
    // Let Settings open change-handler settle before sending controller nav.
    settle_ui();

    // 4-way gamepad panel navigation inside Settings -> FocusRing appears on Sort.
    t.send_pad_action(Action::NavDown, true);
    let slot_after_down = t.app.global::<Nav>().get_settings();
    assert_ne!(
        slot_after_down,
        SettingsSlot::None,
        "4-way NavDown focuses a Settings slot"
    );
    t.send_pad_action(Action::NavDown, true);
    let slot_second = t.app.global::<Nav>().get_settings();
    assert_ne!(
        slot_second, slot_after_down,
        "second NavDown advances to the next Settings slot"
    );

    let toast = t.app.global::<marquee_slint::Toast>();
    toast.set_msg("Saved settings.json. You can continue using the launcher.".into());
    toast.set_ticks(100);
    for (width, height) in [(720, 960), (960, 540), (1280, 720)] {
        render_at(&t.app, width, height, &format!("toast_settings_{width}"));
        let (x, y, w, h) = element_rect(&t.app, "AppWindow::toast");
        let (panel_x, ..) = element_rect(&t.app, "AppWindow::settings-p");
        assert!(x >= 0. && y >= 0. && w > 0. && h > 0. && x + w <= panel_x);
    }
    let (w, h, non_zero) = render_720p(&t.app, "05_settings_panel_nav");
    assert_eq!((w, h), (1280, 720));
    assert!(non_zero);

    let prefs = t.app.global::<Prefs>();
    let nav = t.app.global::<Nav>();
    nav.set_settings(SettingsSlot::CheckLauncher);
    let before = toast.get_msg();
    t.send_pad_action(Action::Launch, true);
    assert!(prefs.get_launcher_newer());
    assert!(prefs.get_launcher_status().contains("2099.1.1.1"));
    assert!(!prefs.get_launcher_updates(), "manual checks don't opt in");
    assert_eq!(toast.get_msg(), before);
    t.send_pad_action(Action::NavDown, true);
    assert_eq!(nav.get_settings(), SettingsSlot::ViewLauncherRelease);
    t.send_pad_action(Action::Launch, true);
    assert!(!prefs.get_launcher_open_error().is_empty());
    assert!(!prefs.get_launcher_opening());
    assert_eq!(toast.get_msg(), before);
    prefs.invoke_toggled(PrefToggle::LauncherUpdates, true);
    prefs.invoke_toggled(PrefToggle::LauncherUpdates, false);
    assert!(
        prefs.get_launcher_newer(),
        "manual results survive preference changes"
    );
    prefs.invoke_check_launcher();
    assert!(prefs.get_launcher_open_error().is_empty());

    // Back closes Settings.
    t.send_pad_action(Action::Back, true);
    assert!(!t.app.get_settings_open());

    // Unlock again to test 2-button horizontal arcade pad (`vertical: false`).
    t.send_pad_action(Action::Settings, false);
    for d in ["1", "2", "3", "4"] {
        kiosk.invoke_digit(d.into());
    }
    kiosk.invoke_ok();
    assert!(t.app.get_settings_open());
    settle_ui();

    t.send_pad_action(Action::NavRight, false);
    assert_ne!(
        t.app.global::<Nav>().get_settings(),
        SettingsSlot::None,
        "2-button pad walks Settings slots with NavRight"
    );
    t.send_pad_action(Action::Back, false);
    assert!(!t.app.get_settings_open());

    // Stats panel (unguarded) opens and closes via controller.
    t.send_pad_action(Action::Stats, true);
    assert!(t.app.get_stats_open());
    t.send_pad_action(Action::Back, true);
    assert!(!t.app.get_stats_open());

    drop(t);
    cleanup_dir(&dir);
}

fn scenario_multi_resolution_and_session_recap() {
    let dir = scratch_dir("multi_res_recap");
    let mut g1 = GameEntry {
        id: uuid::Uuid::new_v4(),
        name: "Sound Voltex Exceed Gear".to_string(),
        folder: "C:\\Games\\SDVX".to_string(),
        favorite: true,
        ..GameEntry::default()
    };
    let g2 = GameEntry {
        id: uuid::Uuid::new_v4(),
        name: "beatmania IIDX Pinky Crush".to_string(),
        folder: "C:\\Games\\IIDX".to_string(),
        ..GameEntry::default()
    };
    let g3 = make_game("DDR World", "ddr.exe", "", "");
    g1.args = vec!["-ea".to_string()];

    let mut cfg = Config::default();
    cfg.stats.games.insert(
        g1.id,
        GameStats {
            launch_count: 24,
            play_seconds: 18_500,
            last_played: 1_700_000_000,
            last_session: 2_400,
            longest_session: 5_400,
            ..GameStats::default()
        },
    );
    cfg.library.games = vec![g1, g2, g3];
    seed_config(&dir, &mut cfg);

    let t = TestApp::mount(dir.clone()).expect("mount multi-res test");

    for (width, height) in [(960, 540), (720, 960)] {
        let (w, h, ok) = render_at(&t.app, width, height, &format!("compact_{width}x{height}"));
        assert!(ok);
        assert_eq!((w, h), (width, height));
    }

    // 1920x1080 desktop/cabinet layout.
    let (w, h, ok) = render_at(&t.app, 1920, 1080, "07_carousel_1080p");
    assert_eq!((w, h), (1920, 1080));
    assert!(ok);

    assert!(render_at(&t.app, 1024, 576, "compact_1024x576").2);
    t.app
        .set_focused_index(t.app.get_games().row_count() as i32);
    assert!(render_at(&t.app, 960, 540, "compact_add").2);
    t.app.set_focused_index(0);

    // 720x1280 portrait layout (vertical arcade cabinet / tate).
    let (w, h, ok) = render_at(&t.app, 720, 1280, "08_carousel_portrait");
    assert_eq!((w, h), (720, 1280));
    assert!(ok);

    // Session Recap overlay with milestone & record flourish.
    let recap = t.app.global::<Recap>();
    let completed = cfg.library.games[0].id.to_string();
    t.app.invoke_record_playtime(completed.clone().into(), 2415);
    assert_eq!(recap.get_game_id().as_str(), completed);
    assert_eq!(recap.get_game().as_str(), "Sound Voltex Exceed Gear");
    recap.set_session_secs(2415);
    recap.set_total_secs(20915);
    recap.set_plays(25);
    recap.set_longest_secs(5400);
    recap.set_new_record(true);
    recap.set_milestone("25 plays".into());
    recap.set_next_milestone("4h 11m to 10 hours".into());
    let heat: Vec<i32> = (0..140).map(|i| i % 5).collect();
    recap.set_heat(ModelRc::from(Rc::new(VecModel::from(heat))));
    recap.invoke_open();
    assert!(recap.get_shown());

    let (w, h, ok) = render_720p(&t.app, "09_session_recap");
    assert_eq!((w, h), (1280, 720));
    assert!(ok);
    assert!(!recap.get_play_focused());
    t.send_pad_action(Action::NavRight, true);
    assert!(recap.get_play_focused() && recap.get_paused());
    let remaining = recap.get_ticks();
    mock_elapsed_time(Duration::from_secs(2));
    assert_eq!(recap.get_ticks(), remaining);
    assert!(render_at(&t.app, 960, 540, "recap_compact").2);
    t.send_pad_action(Action::NavLeft, true);
    t.send_pad_action(Action::Launch, true);
    assert!(!recap.get_shown());

    // Keep the real replay routing but replace the final launch with a spy.
    // A marquee search leaves only another game on screen during the recap.
    let launches = Rc::new(std::cell::Cell::new(0));
    let seen = launches.clone();
    let weak = t.app.as_weak();
    t.app.on_launch(move || {
        let app = weak.upgrade().unwrap();
        let game = app
            .get_games()
            .row_data(app.get_focused_index() as usize)
            .unwrap();
        assert_eq!(game.name.as_str(), "Sound Voltex Exceed Gear");
        seen.set(seen.get() + 1);
    });
    for route in 0..3 {
        recap.invoke_open();
        t.app.set_search_text("DDR".into());
        t.app.invoke_search_changed();
        settle_ui();
        assert_eq!(t.app.get_games().row_count(), 1);
        t.send_pad_action(Action::NavRight, true);
        match route {
            0 => t.send_pad_action(Action::Launch, true),
            1 => {
                use slint::platform::WindowEvent;
                let window = t.app.window();
                window.dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
                window.dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
            }
            _ => ElementHandle::find_by_element_id(&t.app, "SessionRecap::replay-button")
                .next()
                .unwrap()
                .mock_single_click(PointerEventButton::Left),
        }
        settle_ui();
        assert!(!recap.get_shown());
        assert_eq!(launches.get(), route + 1);
    }
    recap.set_game_id(uuid::Uuid::new_v4().to_string().into());
    recap.invoke_open();
    t.send_pad_action(Action::NavRight, true);
    t.send_pad_action(Action::Launch, true);
    assert!(!recap.get_shown());
    assert_eq!(
        launches.get(),
        3,
        "missing game must never replay the selection"
    );

    drop(t);
    cleanup_dir(&dir);
}

fn scenario_art_cache_mrg1_and_marquee_window() {
    let dir = scratch_dir("art_and_marquee");
    config::set_config_dir_override(Some(dir.clone()));

    let banner = dir.join("red_banner.png");
    write_solid_png(&banner, 128, 72, [225, 35, 45, 255]);

    let first = artcache::ensure(banner.to_str().unwrap(), 128).expect("decode and cache art");
    assert_eq!((first.width, first.height), (128, 72));
    assert_eq!(first.rgba.len(), 128 * 72 * 4);
    let (acc_a, _acc_b) = first.accents.expect("saturated red yields accent");
    assert!(acc_a.0 > acc_a.1 && acc_a.0 > acc_a.2);

    assert!(artcache::is_cached(banner.to_str().unwrap(), 128));
    let second = artcache::ensure(banner.to_str().unwrap(), 128).expect("cache hit");
    assert_eq!(second, first);

    let marquee = MarqueeWindow::new().expect("create headless MarqueeWindow");
    marquee.window().set_size(PhysicalSize::new(1280, 400));
    settle_ui();
    marquee.global::<MultiTouch>().set_pinch_active(false);
    assert!(
        !marquee.global::<MultiTouch>().get_pinch_active(),
        "MultiTouch global accessible on MarqueeWindow"
    );
    let snap = marquee
        .window()
        .take_snapshot()
        .expect("marquee software snapshot succeeds");
    assert_eq!((snap.width(), snap.height()), (1280, 400));
    assert!(snap.as_bytes().iter().any(|&b| b != 0));

    config::set_config_dir_override(None);
    cleanup_dir(&dir);
}

fn scenario_search_sync_and_asio_buffer_options() {
    let dir = scratch_dir("search_sync_and_asio");
    let mut cfg = Config::default();
    cfg.library.games = vec![
        make_game("beatmania IIDX", "iidx.exe", "", ""),
        make_game("Sound Voltex", "sdvx.exe", "", ""),
        make_game("DanceDanceRevolution", "ddr.exe", "", ""),
    ];
    seed_config(&dir, &mut cfg);

    let t = TestApp::mount(dir.clone()).expect("mount search sync test");
    let marquee = t.attach_marquee();
    t.app.window().set_size(PhysicalSize::new(1280, 720));
    marquee.window().set_size(PhysicalSize::new(1280, 400));
    // Hide the three standalone controls without OS key injection. Search
    // must still open and accept on-screen keys in this state below.
    for available in [true, false] {
        marquee.set_has_keypad(available);
        settle_ui();
        for label in ["Numpad", "Top Row", "Keyboard"] {
            let present = ElementHandle::find_by_element_type_name(&marquee, "Text")
                .any(|el| el.accessible_label().as_deref() == Some(label));
            assert_eq!(present, available, "{label}");
        }
    }

    // 1. ASIO buffer dropdown offers 16 and 32 frames alongside Auto and larger sizes.
    let buf_opts: Vec<String> = t
        .app
        .global::<Audio>()
        .get_buffer_options()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        buf_opts,
        vec!["Auto", "16", "32", "64", "128", "256", "512", "1024", "2048"]
    );

    let flush_changes = || mock_elapsed_time(Duration::from_millis(1));

    // 2. Focusing the main window's search field opens search + OSD keyboard on the subscreen.
    assert!(!t.app.get_search_focused());
    assert!(!marquee.get_search_open());
    assert!(!marquee.get_kbd_open());

    t.app.invoke_focus_search();
    flush_changes();
    assert!(t.app.get_search_focused());
    assert!(marquee.get_search_open());
    assert!(marquee.get_kbd_open());

    // 3. Typing on the main window mirrors live to the subscreen and filters both views.
    t.app.set_search_text("voltex".into());
    flush_changes();
    assert_eq!(marquee.get_search_text().as_str(), "voltex");
    assert_eq!(t.app.get_games().row_count(), 1);
    assert_eq!(marquee.get_games().row_count(), 1);

    // 4. Leaving search focus on the main window closes subscreen search + OSD keyboard
    //    while keeping the query mirrored.
    t.app.invoke_unfocus_search();
    flush_changes();
    assert!(!t.app.get_search_focused());
    assert!(!marquee.get_search_open());
    assert!(!marquee.get_kbd_open());
    assert_eq!(marquee.get_search_text().as_str(), "voltex");

    // 5. Clicking the subscreen search button reopens search + OSD keyboard, preserves the
    //    active query, and focuses the main search field.
    marquee.set_search_open(true);
    marquee.invoke_search_toggled(true);
    flush_changes();
    assert!(marquee.get_search_open());
    assert!(marquee.get_kbd_open());
    assert!(t.app.get_search_focused());
    assert_eq!(marquee.get_search_text().as_str(), "voltex");

    // 6. Tapping keys on the subscreen OSD keyboard edits the shared query on both windows.
    marquee.invoke_kbd_key(8, false, false, false); // Backspace
    flush_changes();
    assert_eq!(t.app.get_search_text().as_str(), "volte");
    assert_eq!(marquee.get_search_text().as_str(), "volte");
    marquee.invoke_kbd_key(0x58, false, false, false); // 'x'
    flush_changes();
    assert_eq!(t.app.get_search_text().as_str(), "voltex");
    assert_eq!(marquee.get_search_text().as_str(), "voltex");

    // 7. Dismissing the OSD keyboard exits search focus on both windows without wiping the filter.
    marquee.set_search_open(false);
    marquee.invoke_search_kbd_closed();
    flush_changes();
    assert!(!marquee.get_search_open());
    assert!(!marquee.get_kbd_open());
    assert!(!t.app.get_search_focused());
    assert_eq!(t.app.get_search_text().as_str(), "voltex");

    // 8. Reopening via subscreen search button and closing it clears both windows and unfocuses main.
    marquee.set_search_open(true);
    marquee.invoke_search_toggled(true);
    flush_changes();
    assert!(t.app.get_search_focused());
    marquee.set_search_open(false);
    marquee.invoke_search_toggled(false);
    flush_changes();
    assert!(!t.app.get_search_focused());
    assert!(!marquee.get_search_open());
    assert!(!marquee.get_kbd_open());
    assert_eq!(t.app.get_search_text().as_str(), "");
    assert_eq!(marquee.get_search_text().as_str(), "");
    assert_eq!(t.app.get_games().row_count(), 3);
    assert_eq!(marquee.get_games().row_count(), 3);

    // Back from an empty search must still dismiss both keyboards.
    t.app.invoke_focus_search();
    flush_changes();
    t.send_pad_action(Action::Back, true);
    flush_changes();
    assert!(!t.app.get_search_focused());
    assert!(!marquee.get_search_open());

    // 9. Opening an overlay or starting a game blurs search and closes the subscreen OSD keyboard.
    t.app.invoke_focus_search();
    flush_changes();
    assert!(marquee.get_search_open());
    t.app.set_settings_open(true);
    flush_changes();
    assert!(!t.app.get_search_focused());
    assert!(!marquee.get_search_open());
    assert!(!marquee.get_kbd_open());
    t.app.set_settings_open(false);
    flush_changes();

    t.app.invoke_focus_search();
    flush_changes();
    assert!(marquee.get_search_open());
    t.app.set_running(true);
    flush_changes();
    assert!(!t.app.get_search_focused());
    assert!(!marquee.get_search_open());
    assert!(!marquee.get_kbd_open());

    t.app.set_waiting_label("Waiting for game".into());
    t.app.invoke_mirror_changed();
    flush_changes();
    marquee.set_stop_armed(true);
    t.app.set_waiting_label(Default::default());
    t.app.invoke_mirror_changed();
    flush_changes();
    assert!(
        !marquee.get_stop_armed(),
        "waiting confirmation must not carry into play"
    );

    drop(marquee);
    drop(t);
    cleanup_dir(&dir);
}

fn element_rect(app: &AppWindow, id: &str) -> (f32, f32, f32, f32) {
    let el = ElementHandle::find_by_element_id(app, id)
        .next()
        .unwrap_or_else(|| panic!("expected element `{id}` to exist"));
    let pos = el.absolute_position();
    let size = el.size();
    (pos.x, pos.y, size.width, size.height)
}

fn assert_unbounded_window_max_size(app: &AppWindow, context: &str) {
    use slint::private_unstable_api::re_exports::{
        min_max_size_for_layout_constraints, ItemTreeRc, Orientation, WindowInner,
    };
    let component = WindowInner::from_pub(app.window()).component();
    let pin = ItemTreeRc::borrow_pin(&component);
    let h = pin.as_ref().layout_info(Orientation::Horizontal);
    let v = pin.as_ref().layout_info(Orientation::Vertical);
    let (_min, max) = min_max_size_for_layout_constraints(h, v);
    assert!(
        max.is_none(),
        "{context}: AppWindow leaked a finite max-size constraint {max:?} (h.max={}, v.max={}), which breaks window maximize/resizing",
        h.max,
        v.max,
    );
}

fn scenario_window_max_size_unbounded() {
    let dir = scratch_dir("window_max_size");
    let mut cfg = Config::default();
    cfg.settings.fullscreen = false;
    cfg.library.games = vec![
        GameEntry {
            favorite: true,
            ..make_game("Alpha", "alpha.exe", "", "")
        },
        GameEntry {
            generic: false,
            ..make_game("Beta", "beta.exe", "", "")
        },
        GameEntry {
            generic: false,
            steam_appid: 12345,
            ..make_game("Gamma", "gamma.exe", "", "")
        },
    ];
    seed_config(&dir, &mut cfg);

    let t = TestApp::mount(dir.clone()).expect("mount populated app");
    t.app.set_warming(false);

    // Populated library with filter chips (landscape 720p, 1080p, 1440p, portrait 1080x1920).
    for (w, h, label) in [
        (1280, 720, "library 720p"),
        (1920, 1080, "library 1080p"),
        (2560, 1440, "library 1440p"),
        (1080, 1920, "library portrait"),
    ] {
        render_at(&t.app, w, h, &format!("layout_{w}x{h}"));
        assert_unbounded_window_max_size(&t.app, label);
        // Sort pill must sit immediately beside the filter chips, not pushed to the far right edge.
        let (bar_x, _, bar_w, _) = element_rect(&t.app, "AppWindow::topbar");
        let (flick_x, _, flick_w, _) = element_rect(&t.app, "AppWindow::chip-flick");
        let (pill_x, _, pill_w, _) = element_rect(&t.app, "AppWindow::sort-pill");
        assert!(
            (flick_x - bar_x).abs() <= 2.0,
            "{label}: filter chips should align with left padding (flick_x={flick_x}, bar_x={bar_x})"
        );
        let gap = pill_x - (flick_x + flick_w);
        assert!(
            (8.0..=28.0).contains(&gap),
            "{label}: sort-pill should sit right beside filter chips (gap={gap}, flick_w={flick_w}, pill_x={pill_x})"
        );
        if w >= 1920 {
            assert!(
                pill_x + pill_w < bar_x + bar_w - 200.0,
                "{label}: sort-pill must not hug the right edge of a wide window (pill_right={}, bar_right={})",
                pill_x + pill_w,
                bar_x + bar_w,
            );
        }
    }

    // Back to 720p for state transitions.
    render_720p(&t.app, "max_unbounded_720p");

    t.send_pad_action(Action::NavUp, true);
    assert_eq!(t.app.get_filter_focus(), 0);
    for _ in 1..t.app.get_filter_slots() {
        t.send_pad_action(Action::NavRight, true);
    }
    let sort = t.app.global::<Prefs>().get_sort_index();
    t.send_pad_action(Action::Launch, true);
    assert_ne!(t.app.global::<Prefs>().get_sort_index(), sort);
    t.send_pad_action(Action::NavDown, true);
    assert_eq!(t.app.get_filter_focus(), -1);

    // Clicking the sort pill still cycles sort modes cleanly.
    let before_sort = t.app.global::<Prefs>().get_sort_index();
    let pill = ElementHandle::find_by_element_id(&t.app, "AppWindow::sort-pill")
        .next()
        .expect("sort-pill exists");
    pill.mock_single_click(PointerEventButton::Left);
    settle_ui();
    assert_ne!(
        t.app.global::<Prefs>().get_sort_index(),
        before_sort,
        "clicking sort-pill should cycle the sort mode"
    );

    // Multi-selection bar active.
    t.app.global::<Selection>().invoke_toggle(0);
    settle_ui();
    assert_unbounded_window_max_size(&t.app, "selection bar");
    t.app.global::<Selection>().invoke_clear();
    settle_ui();

    // No-match search state.
    t.app.set_search_text("zzzz-no-such-game".into());
    t.app.invoke_search_changed();
    settle_ui();
    assert_unbounded_window_max_size(&t.app, "no-match search");
    t.app.set_search_text("".into());
    t.app.invoke_search_changed();
    settle_ui();

    // Slide-in panels open.
    t.app.set_settings_open(true);
    settle_ui();
    assert_unbounded_window_max_size(&t.app, "settings open");
    t.app.set_settings_open(false);
    settle_ui();

    // Overflowing filter chips (25 chips): chip-flick shrinks & scrolls, sort-pill stays
    // inside the padded right margin, and AppWindow max-size stays unbounded.
    let template_chip = t.app.get_filter_chips().row_data(0).unwrap();
    let many_chips: Vec<_> = (0..25)
        .map(|i| {
            let mut c = template_chip.clone();
            c.id = format!("chip-{i}").into();
            c.label = format!("Category {i:02}").into();
            c.active = i == 0;
            c
        })
        .collect();
    t.app
        .set_filter_chips(ModelRc::from(Rc::new(VecModel::from(many_chips))));
    render_at(&t.app, 1280, 720, "layout_overflow_chips_720p");
    assert_unbounded_window_max_size(&t.app, "overflowing filter chips");
    let (bar_x, _, bar_w, _) = element_rect(&t.app, "AppWindow::topbar");
    let (flick_x, _, flick_w, _) = element_rect(&t.app, "AppWindow::chip-flick");
    let (pill_x, _, pill_w, _) = element_rect(&t.app, "AppWindow::sort-pill");
    assert!(
        flick_w > 100.0 && flick_w < bar_w,
        "overflowing chip-flick should shrink to fit alongside sort-pill (flick_w={flick_w}, bar_w={bar_w})"
    );
    assert!(
        pill_x + pill_w <= bar_x + bar_w + 1.0,
        "sort-pill must stay within the right padding when chips overflow (pill_right={}, bar_right={})",
        pill_x + pill_w,
        bar_x + bar_w,
    );
    let overflow_gap = pill_x - (flick_x + flick_w);
    assert!(
        (8.0..=28.0).contains(&overflow_gap),
        "sort-pill should sit directly after shrunk chip-flick (gap={overflow_gap})"
    );
    ElementHandle::find_by_element_id(&t.app, "AppWindow::later-filters")
        .next()
        .expect("overflow scroll button")
        .mock_single_click(PointerEventButton::Left);
    settle_ui();
    assert!(
        ElementHandle::find_by_element_id(&t.app, "AppWindow::earlier-filters")
            .next()
            .is_some()
    );
    t.app.set_filter_focus(24);
    render_at(&t.app, 720, 960, "overflow_last_portrait");
    assert!(
        ElementHandle::find_by_element_id(&t.app, "AppWindow::later-filters")
            .next()
            .is_none()
    );
    t.app.set_filter_focus(-1);
    render_720p(&t.app, "overflow_last_720p");

    // Library with a single game (no smart filter chips at all): sort-pill aligns flush
    // with the left padding and AppWindow max-size remains unbounded.
    let first = t.app.get_games().row_data(0).unwrap();
    t.app
        .set_games(ModelRc::from(Rc::new(VecModel::from(vec![first]))));
    t.app
        .set_filter_chips(ModelRc::from(Rc::new(VecModel::default())));
    render_at(&t.app, 1920, 1080, "layout_empty_chips_1080p");
    assert_unbounded_window_max_size(&t.app, "populated library with empty filter chips");
    let (bar_x, _, _, _) = element_rect(&t.app, "AppWindow::topbar");
    let (pill_x, _, _, _) = element_rect(&t.app, "AppWindow::sort-pill");
    assert!(
        (pill_x - bar_x).abs() <= 2.0,
        "with no filter chips, sort-pill should align with left padding (pill_x={pill_x}, bar_x={bar_x})"
    );

    drop(t);
    cleanup_dir(&dir);
}

fn scenario_deferred_quick_bind() {
    let dir = scratch_dir("deferred_pad");
    let mut cfg = Config::default();
    cfg.library
        .games
        .push(make_game("Arcade One", "one.exe", "", ""));
    seed_config(&dir, &mut cfg);
    let t = TestApp::mount(dir.clone()).unwrap();
    let prefs = t.app.global::<Prefs>();
    let qb = t.app.global::<marquee_slint::QuickBind>();
    let tick = || mock_elapsed_time(Duration::from_millis(550));
    prefs.set_spice_updating(true);
    t.connect_pad("new-pad", "New controller");
    tick();
    assert!(!qb.get_open());
    prefs.set_spice_updating(false);
    t.app.set_preparing(true);
    tick();
    assert!(!qb.get_open());
    t.app.set_running(true);
    t.app.set_preparing(false);
    tick();
    assert!(!qb.get_open());
    assert!(!config::pad_exists(&t.cfg.borrow(), "new-pad"));
    t.app.set_running(false);
    tick();
    assert!(!qb.get_open());
    tick();
    assert!(qb.get_open());
    assert_eq!(qb.get_pad_name().as_str(), "New controller");
    assert!(config::pad_exists(&t.cfg.borrow(), "new-pad"));
    qb.invoke_dismiss();
    tick();
    tick();
    assert!(!qb.get_open());
    drop(t);
    cleanup_dir(&dir);
}

fn scenario_migration_navigation() {
    let dir = scratch_dir("migration_nav");
    let mut cfg = Config::default();
    cfg.library
        .games
        .push(make_game("Test game", "game.exe", "", ""));
    seed_config(&dir, &mut cfg);
    let t = TestApp::mount(dir.clone()).expect("mount migration test");
    t.app.set_migration_offer(true);
    settle_ui();
    t.send_pad_action(Action::NavLeft, false);
    assert_eq!(t.app.get_migration_focus(), 0);
    t.send_pad_action(Action::Launch, false);
    assert!(!t.app.get_migration_offer());
    t.app.set_migration_offer(true);
    settle_ui();
    t.send_pad_action(Action::Back, true);
    assert!(!t.app.get_migration_offer());
    assert_eq!(t.cfg.borrow().library.games.len(), 1);
    drop(t);
    cleanup_dir(&dir);
}

/// Attract mode's title card must come back at every step, not only show for
/// the first game: it fades out, takes the next game, and fades in again.
fn scenario_attract_title_returns_each_step() {
    let dir = scratch_dir("attract_title");
    let mut cfg = Config::default();
    cfg.library.games = ["Alpha", "Bravo", "Charlie"]
        .iter()
        .map(|n| make_game(n, "/bin/true", "", ""))
        .collect();
    seed_config(&dir, &mut cfg);

    {
        let t = TestApp::mount(dir.clone()).expect("mount attract test");
        t.app.window().set_size(PhysicalSize::new(1280, 720));
        settle_ui();
        // The card stops drawing once it is fully faded, and isn't found then.
        let opacity = || {
            ElementHandle::find_by_element_id(&t.app, "AppWindow::attract-card")
                .next()
                .map_or(0.0, |card| card.computed_opacity())
        };
        assert_eq!(opacity(), 0.0, "no title card outside attract mode");

        t.app.set_focused_index(0);
        t.app.global::<Attract>().set_on(true);
        mock_elapsed_time(Duration::from_millis(25));
        mock_elapsed_time(Duration::from_millis(1000));
        assert_eq!(opacity(), 1.0, "title shows for the first game");

        for step in [1, 2, 0] {
            t.app.set_focused_index(step);
            mock_elapsed_time(Duration::from_millis(25));
            mock_elapsed_time(Duration::from_millis(200));
            assert!(opacity() < 1.0, "title leaves at step to {step}");
            for _ in 0..10 {
                mock_elapsed_time(Duration::from_millis(150));
            }
            assert_eq!(opacity(), 1.0, "title is back after step to {step}");
        }
    }
    cleanup_dir(&dir);
}

/// Steps in quick succession (a held direction) use the longer rail travel;
/// a single step uses the normal one.
fn scenario_carousel_held_travel() {
    let dir = scratch_dir("carousel_held");
    let mut cfg = Config::default();
    cfg.library.games = (0..30)
        .map(|i| make_game(&format!("Game {i:02}"), "/bin/true", "", ""))
        .collect();
    seed_config(&dir, &mut cfg);

    {
        let t = TestApp::mount(dir.clone()).expect("mount held travel test");
        t.app.window().set_size(PhysicalSize::new(1280, 720));
        t.app.set_focused_index(10);
        settle_ui();
        settle_ui();
        // Where the drawn tiles are: they all move with the rail.
        let rail = || {
            ElementHandle::find_by_element_id(&t.app, "Carousel::tile")
                .map(|tile| tile.absolute_position().x)
                .collect::<Vec<f32>>()
        };
        let wait = |ms| mock_elapsed_time(Duration::from_millis(ms));
        // Whether the rail still moves 340 ms after the latest step: past the
        // normal travel (300 ms), within the held one (380 ms).
        let still_moving = || {
            for _ in 0..34 {
                wait(10);
            }
            let before = rail();
            wait(600);
            rail() != before
        };

        let start = rail();
        assert!(!start.is_empty(), "tiles are on screen");
        t.app.set_focused_index(11);
        assert!(!still_moving(), "a single step uses the normal travel");
        assert_ne!(rail(), start, "the rail moved");

        for i in 12..16 {
            t.app.set_focused_index(i);
            for _ in 0..8 {
                wait(10);
            }
        }
        t.app.set_focused_index(16);
        assert!(still_moving(), "quick steps use the held travel");

        t.app.set_focused_index(17);
        assert!(!still_moving(), "back to normal once the steps stop");
    }
    cleanup_dir(&dir);
}

#[test]
fn end_to_end_suite() {
    init_headless_backend();
    scenario_fresh_boot_and_onboarding_wizard();
    scenario_carousel_nav_favorites_reorder_and_persistence();
    scenario_search_smart_chips_sort_and_selection_remove();
    scenario_game_and_server_editors();
    scenario_settings_theme_clock_and_reload();
    scenario_failed_save_reload();
    scenario_kiosk_pin_gate_and_controller_panel_nav();
    scenario_multi_resolution_and_session_recap();
    scenario_art_cache_mrg1_and_marquee_window();
    scenario_search_sync_and_asio_buffer_options();
    scenario_window_max_size_unbounded();
    scenario_deferred_quick_bind();
    scenario_migration_navigation();
    scenario_attract_title_returns_each_step();
    scenario_carousel_held_travel();
}

#[cfg(target_os = "linux")]
#[test]
fn spice2tux_import() {
    use marquee_slint::{GameEditorSlot, Platform, Spice2tuxState, Toast};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    // Run with an isolated PATH and XDG data directory. Changing either in this
    // process would race the other headless scenarios and their background work.
    let Some(dir) = std::env::var_os("MARQUEE_SPICE2TUX_FIXTURE").map(PathBuf::from) else {
        let dir = scratch_dir("spice2tux");
        let bin = dir.join("bin/spice2tux");
        fs::create_dir(dir.join("bin")).unwrap();
        fs::write(
            &bin,
            r#"#!/bin/sh
printf '%s\n' "$@" > "$XDG_DATA_HOME/gui-args"
"#,
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "spice2tux_import", "--nocapture"])
            .env("MARQUEE_SPICE2TUX_FIXTURE", &dir)
            .env("XDG_DATA_HOME", &dir)
            .env("PATH", dir.join("bin"))
            .output()
            .unwrap();
        cleanup_dir(&dir);
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };

    init_headless_backend();
    let data = dir.join("spice2tux");
    fs::create_dir(&data).unwrap();
    let file = data.join("games.json");
    let folder = dir.join("second game");
    fs::create_dir(&folder).unwrap();
    let t = TestApp::mount(dir.join("config")).unwrap();
    let app = &t.app;
    let platform = app.global::<Platform>();
    let state = app.global::<Spice2tuxState>();
    let nav = app.global::<Nav>();
    let press = |action| {
        t.send_pad_action(action, true);
        settle_ui();
    };
    let check_gui = |expected: &str| {
        let args = dir.join("gui-args");
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::read_to_string(&args).as_deref().ok() != Some(expected) {
            assert!(
                Instant::now() < deadline,
                "expected spice2tux arguments {expected:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        fs::remove_file(args).unwrap();
    };
    let finish_read = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        // Pump all events queued before Quit, including the worker's result.
        while state.get_busy() {
            assert!(Instant::now() < deadline, "spice2tux read timed out");
            slint::quit_event_loop().unwrap();
            slint::run_event_loop().unwrap();
            std::thread::yield_now();
        }
        settle_ui();
    };

    app.set_onboarding_done(true);
    assert!(app.get_welcome());
    assert!(platform.get_has_subscreen() && !platform.get_has_touch_routing());
    assert!(
        platform.get_has_spice2tux()
            && platform.get_has_spice_updater()
            && platform.get_has_sounds()
    );
    assert_eq!(app.get_welcome_card_count(), 5);
    platform.set_linux(false);
    assert_eq!(app.get_welcome_card_count(), 4);
    platform.set_linux(true);
    platform.set_has_spice2tux(false);
    assert_eq!(app.get_welcome_card_count(), 4);
    platform.set_has_spice2tux(true);
    for _ in 0..4 {
        press(Action::NavRight);
    }
    assert_eq!(app.get_welcome_focus(), 4);
    let check_cards = |width, height, label| {
        render_at(app, width, height, label);
        let (left, top, w, h) = element_rect(app, "AppWindow::hero");
        let cards: Vec<_> = ElementHandle::find_by_element_type_name(app, "PathCard").collect();
        assert_eq!(cards.len(), 5);
        for card in cards {
            let pos = card.absolute_position();
            let size = card.size();
            assert!(pos.x > left && pos.x + size.width < left + w, "{label}");
            assert!(pos.y > top && pos.y + size.height < top + h, "{label}");
        }
    };
    check_cards(900, 720, "spice2tux_welcome");
    check_cards(1280, 720, "spice2tux_welcome_wide");
    press(Action::Launch);
    assert!(app.get_spice2tux_import_open());
    finish_read();
    assert_eq!(state.get_rows().row_count(), 0);
    assert!(state.get_error().is_empty());
    fs::write(&file, "[").unwrap();
    press(Action::NavDown);
    assert_eq!(nav.get_spice2tux(), 0);
    press(Action::Launch);
    finish_read();
    assert!(state.get_error().contains("games.json"));

    let games = serde_json::json!([
        {"name": "First", "model": "LDJ", "path": dir.join("first")},
        {"name": "Second", "path": folder}
    ]);
    fs::write(&file, games.to_string()).unwrap();
    press(Action::Launch);
    // Focus Cancel while the results are queued. It should stay focused as rows arrive.
    assert!(state.get_busy());
    press(Action::NavRight);
    assert_eq!(nav.get_spice2tux(), 1);
    finish_read();
    assert_eq!(nav.get_spice2tux(), 3);
    assert!(state.get_error().is_empty());
    assert_eq!(state.get_selected(), 2);
    assert!(state.get_guidance().contains("local play (-ea)"));
    press(Action::NavLeft);
    press(Action::NavLeft);
    assert_eq!(nav.get_spice2tux(), 1);
    press(Action::Launch);
    assert_eq!(state.get_selected(), 1);
    press(Action::NavDown);
    press(Action::Launch);
    assert_eq!(state.get_selected(), 0);
    assert!(state.get_guidance().is_empty());
    press(Action::Launch);
    assert_eq!(state.get_selected(), 1);
    render_720p(app, "spice2tux_import");
    press(Action::NavDown);
    press(Action::NavDown);
    assert_eq!(nav.get_spice2tux(), 4);
    press(Action::Launch);
    assert!(!app.get_spice2tux_import_open());
    assert_eq!(nav.get_spice2tux(), -1);
    assert_eq!(app.get_games().row_count(), 1);
    assert_eq!(app.get_games().row_data(0).unwrap().name, "Second");
    assert_eq!(app.global::<Toast>().get_msg(), "Imported 1 game");

    // The only spice2tux shortcut in Settings opens the GUI.
    press(Action::Settings);
    nav.set_settings(SettingsSlot::IncludePre);
    press(Action::NavDown);
    assert_eq!(nav.get_settings(), SettingsSlot::OpenSpice2tux);
    render_720p(app, "spice2tux_settings");
    for hidden in [
        "Import from spice2tux",
        "Manage touchscreen routing",
        "Touchscreen routing isn't supported on this Windows version.",
    ] {
        assert!(
            !ElementHandle::find_by_element_type_name(app, "Text")
                .any(|el| el.accessible_label().as_deref() == Some(hidden)),
            "{hidden}"
        );
    }
    press(Action::Launch);
    check_gui("--gui\n");
    press(Action::NavDown);
    assert_eq!(nav.get_settings(), SettingsSlot::PinField);
    press(Action::Back);

    // The editor shortcut uses the current draft folder, including spaces.
    press(Action::Edit);
    assert!(app.get_game_editor_open());
    app.global::<GameEdit>()
        .set_folder(format!("  {}  ", folder.display()).into());
    nav.set_game_editor(GameEditorSlot::Autoupdate);
    press(Action::NavDown);
    assert_eq!(nav.get_game_editor(), GameEditorSlot::Spice2tuxGui);
    render_720p(app, "spice2tux_editor");
    press(Action::Launch);
    check_gui(&format!("--gui\n--game\n{}\n", folder.display()));
    // The last art picker (or rotation on KDE) leads straight to the footer.
    nav.set_game_editor(if platform.get_has_rotation() {
        GameEditorSlot::Rotation
    } else {
        GameEditorSlot::BannerClear
    });
    press(Action::NavDown);
    assert_eq!(nav.get_game_editor(), GameEditorSlot::Delete);
    press(Action::Back);

    // Reopen from Add to your library. Skip the existing game on the way to Cancel.
    app.set_focused_index(1);
    app.set_add_focus(4);
    check_cards(900, 540, "spice2tux_add");
    press(Action::Launch);
    finish_read();
    assert!(app.get_spice2tux_import_open());
    assert!(state.get_rows().row_data(1).unwrap().already);
    state.invoke_toggle(1);
    assert_eq!(state.get_selected(), 1);
    press(Action::NavDown);
    press(Action::NavDown);
    press(Action::NavDown);
    assert_eq!(nav.get_spice2tux(), 3);
    press(Action::Back);
    assert!(!app.get_spice2tux_import_open());
    assert_eq!(app.get_add_focus(), 4);

    // The same action must respect the kiosk PIN.
    t.cfg.borrow_mut().settings.kiosk_pin = marquee_slint::pin::make_record("1234");
    press(Action::Launch);
    assert!(app.get_pin_open() && !app.get_spice2tux_import_open());
    assert_eq!(
        app.global::<Kiosk>().get_pending(),
        GuardedAction::Spice2tuxImport
    );
    press(Action::Back);
    drop(t);
    let restored = TestApp::mount(dir.join("config")).unwrap();
    assert_eq!(restored.cfg.borrow().library.games.len(), 1);
    assert_eq!(restored.cfg.borrow().library.games[0].name, "Second");
}
