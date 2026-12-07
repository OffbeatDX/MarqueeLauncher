use super::persist::persist_library;
use crate::config::Config;
use crate::state::{SortMode, State, View};
use crate::ui_model::*;
use crate::{AppWindow, GameKind};
use slint::{ComponentHandle, Model};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State { cfg, view, .. } = st;

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_game_folder(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(idx) = focused_game_index(&app, &view) else {
                return;
            };
            let c = cfg.borrow();
            let Some(game) = c.library.games.get(idx) else {
                return;
            };
            let dir = if !game.folder.trim().is_empty() {
                std::path::PathBuf::from(&game.folder)
            } else {
                Path::new(&game.exe)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default()
            };
            if !dir.as_os_str().is_empty() {
                if let Err(e) = crate::platform::open_folder(&dir) {
                    toast(&app, crate::ToastKind::Error, e);
                }
            }
        });
    }

    app.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_move_game(move |dir| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if view.is_filtered() || view.sort_mode.get() != SortMode::Manual {
                return;
            }
            let n = view.games.row_count() as i32;
            let from = app.get_focused_index();
            let to = from + dir;
            if from < 0 || from >= n || to < 0 || to >= n {
                return;
            }
            persist_library(Some(&app), &cfg, |c| {
                c.library.games.swap(from as usize, to as usize)
            });
            if let (Some(a), Some(b)) = (
                view.games.row_data(from as usize),
                view.games.row_data(to as usize),
            ) {
                view.games.set_row_data(from as usize, b);
                view.games.set_row_data(to as usize, a);
            }
            view.rebuild();
            app.set_focused_index(to);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_reorder_games(move |from, to| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if view.is_filtered() || view.sort_mode.get() != SortMode::Manual {
                return;
            }
            let n = view.games.row_count() as i32;
            if from < 0 || from >= n || to < 0 || to >= n || from == to {
                return;
            }
            persist_library(Some(&app), &cfg, |c| {
                let g = c.library.games.remove(from as usize);
                let at = (to as usize).min(c.library.games.len());
                c.library.games.insert(at, g);
            });
            if let Some(row) = view.games.row_data(from as usize) {
                view.games.remove(from as usize);
                let at = (to as usize).min(view.games.row_count());
                view.games.insert(at, row);
            }
            view.rebuild();
            app.set_focused_index(to);
        });
    }

    {
        let app_weak = app.as_weak();
        let view = view.clone();
        // The game focused when the search began, for when it's cleared from
        // a query that matched nothing (so nothing is focused then).
        let before_search: Rc<Cell<Option<usize>>> = Rc::default();
        app.on_search_changed(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            // By source index: after the rebuild the same display index can
            // name a different game.
            let focused = focused_game_index(&app, &view);
            let was_searching = !view.search.borrow().is_empty();
            let n_before = view.model.row_count() as i32;
            let on_add = n_before > 0 && app.get_focused_index() >= n_before;
            *view.search.borrow_mut() = app.get_search_text().to_lowercase();
            let searching = !view.search.borrow().is_empty();
            if searching && !was_searching {
                before_search.set(focused);
            }
            let kept = view.rebuild_keeping(focused);
            let n = view.model.row_count() as i32;
            let pos = if searching {
                kept.unwrap_or(0)
            } else {
                let origin = before_search.take();
                kept.or_else(|| origin.and_then(|s| view.display_of(s)))
                    .unwrap_or(if on_add { n } else { 0 })
            };
            app.set_focused_index(pos.clamp(0, n));
            app.invoke_focus_changed();
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_toggle_favorite(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(idx) = focused_game_index(&app, &view) else {
                return;
            };
            toggle_favorite_at(Some(&app), &cfg, &view, idx);
            let n = view.model.row_count() as i32;
            let pos = view.display_of(idx).unwrap_or(0).clamp(0, (n - 1).max(0));
            app.set_focused_index(pos);
            app.invoke_focus_changed();
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_filter_chip(move |id| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let focused = focused_game_index(&app, &view);
            {
                let mut f = view.filter.borrow_mut();
                let id = id.as_str();
                if id == "clear" {
                    f.favorites = false;
                    f.kind = None;
                    f.series = None;
                    view.search.borrow_mut().clear();
                    app.set_search_text(Default::default());
                } else if id == "fav" {
                    f.favorites = !f.favorites;
                } else if let Some(k) = id.strip_prefix("kind:") {
                    let kind = match k {
                        "spice" => GameKind::Spice,
                        "sega" => GameKind::Segatools,
                        "steam" => GameKind::Steam,
                        "generic" => GameKind::Generic,
                        _ => return,
                    };
                    f.kind = if f.kind == Some(kind) {
                        None
                    } else {
                        Some(kind)
                    };
                } else if let Some(s) = id.strip_prefix("series:") {
                    f.series = if f.series.as_deref() == Some(s) {
                        None
                    } else {
                        Some(s.to_string())
                    };
                }
            }
            // Stay on the focused game when the chip still shows it.
            app.set_focused_index(view.rebuild_keeping(focused).unwrap_or(0));
            app.invoke_focus_changed();
            rebuild_chips(&app, &view, &cfg.borrow());
        });
    }
}

/// Flip a game's favorite flag by source index, persist the library, and mirror
/// the change into the view model so the tiles update without a full reload.
/// Returns the new state. Shared by the main window's favorite action and the
/// marquee's long-press; the caller handles any focus movement it wants.
pub(crate) fn toggle_favorite_at(
    app: Option<&AppWindow>,
    cfg: &Rc<RefCell<Config>>,
    view: &View,
    idx: usize,
) -> bool {
    let mut new_fav = false;
    persist_library(app, cfg, |c| {
        if let Some(g) = c.library.games.get_mut(idx) {
            g.favorite = !g.favorite;
            new_fav = g.favorite;
        }
    });
    if let Some(mut g) = view.games.row_data(idx) {
        g.favorite = new_fav;
        // In place unless the Favorites filter now hides (or shows) it.
        view.update_row(idx, g);
    }
    if let Some(app) = app {
        rebuild_chips(app, view, &cfg.borrow());
    }
    new_fav
}
