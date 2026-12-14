//! Bulk "Import Steam Games" — a multi-select over the installed Steam library.
//!
//! Mirrors `wiring/scan.rs`: a thread-local holds the scanned items, a generation
//! counter guards async results, and confirm builds `GameEntry`s and refreshes the
//! carousel. Cover/banner art is fetched on a background worker after the import
//! (Steam art is a network round-trip per game) and attached in one batch.

use crate::config::{Config, GameEntry};
use crate::state::{mutate_library, mutate_settings, State, View};
use crate::steam::InstalledGame;
use crate::ui_model::*;
use crate::{AppWindow, SteamImportRow, SteamState, ToastKind};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use uuid::Uuid;

struct Item {
    game: InstalledGame,
    checked: bool,
    already: bool,
}

thread_local! {
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
    // Only the latest scan may replace the candidate list. Imported games
    // remain eligible for art across rescans, subject to the UUID/AppID check.
    static GEN: Cell<u64> = const { Cell::new(0) };
}

fn bump_gen() -> u64 {
    GEN.with(|g| {
        let n = g.get().wrapping_add(1);
        g.set(n);
        n
    })
}

fn push_rows(app: &AppWindow) {
    ITEMS.with(|s| {
        let s = s.borrow();
        let rows: Vec<SteamImportRow> = s
            .iter()
            .map(|it| SteamImportRow {
                appid: it.game.appid.min(i32::MAX as u32) as i32,
                name: it.game.name.as_str().into(),
                exe: it.game.exe.as_str().into(),
                checked: it.checked,
                already: it.already,
            })
            .collect();
        let selected = s.iter().filter(|it| it.checked && !it.already).count() as i32;
        app.global::<SteamState>()
            .set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        app.global::<SteamState>().set_selected(selected);
    });
}

/// Scan the installed Steam library on a background thread, deduping against games
/// already in the library (by AppID). `open_modal` also flips the modal open — used
/// by the welcome-hub card, where the modal isn't up yet.
fn run_scan(app: &AppWindow, cfg: &Rc<RefCell<Config>>, open_modal: bool) {
    let my_gen = bump_gen();
    if open_modal {
        app.set_steam_import_open(true);
    }
    app.global::<SteamState>().set_busy(true);
    app.global::<SteamState>().set_rows(ModelRc::from(Rc::new(
        VecModel::<SteamImportRow>::default(),
    )));
    app.global::<SteamState>().set_selected(0);

    let extra = cfg.borrow().settings.steam_libraries.clone();
    let existing: Vec<u32> = cfg
        .borrow()
        .library
        .games
        .iter()
        .map(|g| g.steam_appid)
        .filter(|a| *a > 0)
        .collect();
    let aw = app.as_weak();
    std::thread::spawn(move || {
        let found = crate::steam::installed_games(&extra);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = aw.upgrade() else { return };
            if GEN.with(|g| g.get()) != my_gen {
                return;
            }
            let items: Vec<Item> = found
                .into_iter()
                .map(|g| {
                    let already = existing.contains(&g.appid);
                    Item {
                        checked: !already,
                        already,
                        game: g,
                    }
                })
                .collect();
            ITEMS.with(|s| *s.borrow_mut() = items);
            app.global::<SteamState>().set_busy(false);
            push_rows(&app);
        });
    });
}

/// A library path as the file system compares it: Windows ignores case and
/// slash direction, Unix file names are case-sensitive. A trailing separator
/// never makes a different folder.
#[cfg(windows)]
fn norm_path(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

#[cfg(not(windows))]
fn norm_path(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() && !p.is_empty() {
        "/".into()
    } else {
        t.into()
    }
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State {
        cfg, view, asio, ..
    } = st;

    // Welcome-hub card: open the modal and scan.
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<SteamState>().on_open_scan(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            run_scan(&app, &cfg, true);
        });
    }

    // "Rescan" button inside the modal.
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<SteamState>().on_rescan(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            run_scan(&app, &cfg, false);
        });
    }

    // "Add library…": register an extra Steam library folder, then rescan.
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<SteamState>().on_add_library(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(folder) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            let root = if folder.join("steamapps").is_dir() {
                folder
            } else if folder
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
            {
                folder
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or(folder)
            } else {
                toast(&app, ToastKind::Error, "No steamapps folder found there");
                return;
            };
            let path = root.to_string_lossy().into_owned();
            finish_save(
                Some(&app),
                "settings",
                mutate_settings(&cfg, |c| {
                    if !c
                        .settings
                        .steam_libraries
                        .iter()
                        .any(|l| norm_path(l) == norm_path(&path))
                    {
                        c.settings.steam_libraries.push(path.clone());
                    }
                }),
            );
            run_scan(&app, &cfg, false);
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<SteamState>().on_toggle(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if i < 0 {
                return;
            }
            ITEMS.with(|s| {
                if let Some(it) = s.borrow_mut().get_mut(i as usize) {
                    if !it.already {
                        it.checked = !it.checked;
                    }
                }
            });
            push_rows(&app);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        let asio = asio.clone();
        app.global::<SteamState>().on_confirm(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let picks: Vec<(u32, String, String)> = ITEMS.with(|s| {
                s.borrow()
                    .iter()
                    .filter(|it| it.checked && !it.already)
                    .map(|it| (it.game.appid, it.game.exe.clone(), it.game.name.clone()))
                    .collect()
            });
            if picks.is_empty() {
                app.set_steam_import_open(false);
                return;
            }
            let count = picks.len();
            let jobs: Vec<(Uuid, u32)> = picks
                .iter()
                .map(|(appid, _, _)| (Uuid::new_v4(), *appid))
                .collect();
            let r = mutate_library(&cfg, |c| {
                for ((id, _), (appid, exe, name)) in jobs.iter().zip(picks.iter()) {
                    c.library.games.push(GameEntry {
                        id: *id,
                        name: name.clone(),
                        server_id: None,
                        folder: String::new(),
                        exe: String::new(),
                        steam_appid: *appid,
                        track_image: exe.clone(),
                        ..GameEntry::default()
                    });
                }
            });
            finish_save(Some(&app), "library", r);

            let last_src = cfg.borrow().library.games.len().saturating_sub(1);
            apply_config(&app, &view, &cfg.borrow(), &asio);
            warm_covers(&app, &view, &cfg);
            crate::wiring::hero::invalidate_and_refresh(&app);
            if let Some(d) = view.display_of(last_src) {
                app.set_focused_index(d);
            }
            app.invoke_focus_changed();
            app.set_steam_import_open(false);
            toast(
                &app,
                ToastKind::Success,
                format!(
                    "Imported {count} {}",
                    if count == 1 { "game" } else { "games" }
                ),
            );

            // A bounded channel keeps cached imports from flooding the UI.
            let (tx, rx) = mpsc::sync_channel(ART_BATCH * 2);
            std::thread::spawn(move || {
                for (id, appid) in jobs {
                    if let Ok((cover, banner)) = crate::steam::fetch_art(appid) {
                        if tx
                            .send(Art {
                                id,
                                appid,
                                cover,
                                banner: banner.unwrap_or_default(),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            });
            drain_art(app.as_weak(), view.clone(), cfg.clone(), rx, ART_INTERVAL);
        });
    }
}

const ART_BATCH: usize = 32;
const ART_INTERVAL: Duration = Duration::from_secs(1);

struct Art {
    id: Uuid,
    appid: u32,
    cover: String,
    banner: String,
}

fn patch_batch(games: &mut [GameEntry], batch: Vec<Art>) -> Vec<usize> {
    let mut by_id: std::collections::HashMap<_, _> = batch.into_iter().map(|a| (a.id, a)).collect();
    let mut patched = Vec::new();
    for (i, game) in games.iter_mut().enumerate() {
        let Some(art) = by_id.remove(&game.id) else {
            continue;
        };
        if art.cover.is_empty() && (art.banner.is_empty() || game.banner.is_some()) {
            continue;
        }
        if crate::wiring::editors::patch_steam_art(
            std::slice::from_mut(game),
            art.id,
            art.appid,
            &art.cover,
            &art.banner,
        )
        .is_some()
        {
            patched.push(i);
        }
    }
    patched
}

fn drain_art(
    app: slint::Weak<AppWindow>,
    view: Rc<View>,
    cfg: Rc<RefCell<Config>>,
    rx: mpsc::Receiver<Art>,
    delay: Duration,
) {
    slint::Timer::single_shot(delay, move || {
        let Some(window) = app.upgrade() else { return };
        let mut batch = Vec::new();
        let mut done = false;
        while batch.len() < ART_BATCH {
            match rx.try_recv() {
                Ok(art) => batch.push(art),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        // Let cached imports catch up one batch per frame. Network-bound
        // imports can accumulate updates for a second between snapshots.
        let next = if batch.len() == ART_BATCH {
            Duration::from_millis(16)
        } else {
            ART_INTERVAL
        };
        if !batch.is_empty() {
            let patched = patch_batch(&mut cfg.borrow_mut().library.games, batch);
            if !patched.is_empty() {
                let result = cfg.borrow().queue_library();
                finish_save(Some(&window), "library", result);
                let mut focused = false;
                for gi in patched {
                    if gi >= view.games.row_count() {
                        continue;
                    }
                    let row = {
                        let c = cfg.borrow();
                        let mut row = to_ui_game_with_cover(&c, &c.library.games[gi], None);
                        row.selected = view.games.row_data(gi).is_some_and(|g| g.selected);
                        row
                    };
                    view.update_row(gi, row);
                    focused |= view.display_of(gi) == Some(window.get_focused_index());
                }
                refresh_covers();
                if focused {
                    crate::wiring::hero::invalidate_and_refresh(&window);
                }
            }
        }
        if !done {
            drain_art(app, view, cfg, rx, next);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_uses_current_order_and_skips_removed_edited_and_reassigned_games() {
        let mut games: Vec<_> = (1..=4)
            .rev()
            .map(|n| GameEntry {
                id: Uuid::from_u128(n),
                steam_appid: n as u32,
                ..GameEntry::default()
            })
            .collect();
        games[0].banner = Some("custom".into());
        games[1].icon_path = "custom".into();
        games[2].steam_appid = 42;
        let batch = (1..=5)
            .map(|n| Art {
                id: Uuid::from_u128(n),
                appid: n as u32,
                cover: format!("{n}.jpg"),
                banner: "steam".into(),
            })
            .collect();
        assert_eq!(patch_batch(&mut games, batch), vec![0, 3]);
        assert_eq!(games[0].banner.as_deref(), Some("custom"));
        assert_eq!(games[1].icon_path, "custom");
        assert!(games[2].icon_path.is_empty());
        assert_eq!(games[3].icon_path, "1.jpg");
    }

    fn game(appid: u32) -> InstalledGame {
        InstalledGame {
            appid,
            name: format!("Game {appid}"),
            exe: format!("g{appid}.exe"),
        }
    }

    #[test]
    fn library_paths_compare_like_the_file_system() {
        assert_eq!(norm_path("/games/Steam/"), norm_path("/games/Steam"));
        #[cfg(windows)]
        {
            assert_eq!(norm_path(r"D:\SteamLibrary"), norm_path("d:/steamlibrary/"));
        }
        #[cfg(not(windows))]
        {
            assert_ne!(norm_path("/games/Steam"), norm_path("/games/steam"));
            assert_eq!(norm_path("/"), "/");
        }
    }

    #[test]
    fn already_imported_appids_are_deduped() {
        let existing: Vec<u32> = vec![10, 20];
        let found = [game(10), game(30)];
        let items: Vec<(u32, bool)> = found
            .iter()
            .map(|g| (g.appid, existing.contains(&g.appid)))
            .collect();
        assert_eq!(items, vec![(10, true), (30, false)]);
        // Only not-already games default to checked.
        let checked: Vec<u32> = found
            .iter()
            .filter(|g| !existing.contains(&g.appid))
            .map(|g| g.appid)
            .collect();
        assert_eq!(checked, vec![30]);
    }
}
