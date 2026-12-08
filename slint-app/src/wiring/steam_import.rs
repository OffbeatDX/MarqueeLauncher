//! Bulk "Import Steam Games" — a multi-select over the installed Steam library.
//!
//! Mirrors `wiring/scan.rs`: a thread-local holds the scanned items, a generation
//! counter guards async results, and confirm builds `GameEntry`s and refreshes the
//! carousel. Cover/banner art is fetched on a background worker after the import
//! (Steam art is a network round-trip per game) and attached in one batch.

use crate::config::{Config, GameEntry};
use crate::state::{mutate_library, mutate_settings, State};
use crate::steam::InstalledGame;
use crate::ui_model::*;
use crate::{AppWindow, SteamImportRow, SteamState, ToastKind};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use uuid::Uuid;

struct Item {
    game: InstalledGame,
    checked: bool,
    already: bool,
}

thread_local! {
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
    // Bumped on every (re)scan and on confirm; async workers capture it and bail if
    // it has moved on, so a stale scan or art batch never clobbers newer state.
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

            // Fetch cover/banner art off-thread (a network round-trip per game). Only
            // Send data (game UUIDs + appids) crosses the thread boundary; the patch
            // back into the library stays valid even across subsequent reorders/deletes.
            let jobs: Vec<(String, u32)> = jobs
                .into_iter()
                .map(|(id, appid)| (id.to_string(), appid))
                .collect();
            let aw = app.as_weak();
            std::thread::spawn(move || {
                for (game_id, appid) in jobs {
                    if let Ok((cover, banner)) = crate::steam::fetch_art(appid) {
                        let awi = aw.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(app) = awi.upgrade() else { return };
                            app.global::<SteamState>().invoke_art_fetched(
                                game_id.into(),
                                appid as i32,
                                cover.into(),
                                banner.unwrap_or_default().into(),
                            );
                        });
                    }
                }
            });
        });
    }

    // Patch fetched Steam art back into an imported game (mirrors editors.rs's
    // steam-art-fetched, without the per-game toast).
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.global::<SteamState>()
            .on_art_fetched(move |game_id, appid, cover, banner| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let Ok(id) = Uuid::parse_str(game_id.as_str()) else {
                    return;
                };
                let appid = appid as u32;
                let needs_patch =
                    cfg.borrow().library.games.iter().any(|g| {
                        g.id == id && g.steam_appid == appid && g.icon_path.trim().is_empty()
                    });
                if !needs_patch {
                    return;
                }
                let mut patched_idx = None;
                finish_save(
                    Some(&app),
                    "library",
                    mutate_library(&cfg, |c| {
                        patched_idx = crate::wiring::editors::patch_steam_art(
                            &mut c.library.games,
                            id,
                            appid,
                            &cover,
                            &banner,
                        );
                    }),
                );
                let Some(gi) = patched_idx else {
                    return;
                };
                if let Some(g) = cfg.borrow().library.games.get(gi).cloned() {
                    if gi < view.games.row_count() {
                        view.update_row(gi, to_ui_game(&cfg.borrow(), &g, false));
                    }
                }
                if view.display_of(gi) == Some(app.get_focused_index()) {
                    crate::wiring::hero::invalidate_and_refresh(&app);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
