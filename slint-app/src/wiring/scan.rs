use crate::config::GameEntry;
use crate::scan::{FoundGame, FoundKind};
use crate::state::{mutate_library, State};
use crate::ui_model::*;
use crate::{AppWindow, ScanRow, ScanState, ToastKind};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use uuid::Uuid;

struct ScanItem {
    game: FoundGame,
    checked: bool,
    already: bool,
}

thread_local! {
    static SCAN: RefCell<Vec<ScanItem>> = const { RefCell::new(Vec::new()) };
    static SCAN_GEN: Cell<u64> = const { Cell::new(0) };
}

/// Normalize a folder path for dupe detection: lowercase, unify slashes, trim
/// trailing separators.
use marquee_core::library::norm_path;

fn push_rows(app: &AppWindow) {
    SCAN.with(|s| {
        let s = s.borrow();
        let rows: Vec<ScanRow> = s
            .iter()
            .map(|it| ScanRow {
                name: it.game.name.as_str().into(),
                folder: it.game.folder.to_string_lossy().as_ref().into(),
                kind: match it.game.kind {
                    FoundKind::Spice2x => "spice2x",
                    FoundKind::Segatools => "segatools",
                }
                .into(),
                checked: it.checked,
                already: it.already,
            })
            .collect();
        let selected = s.iter().filter(|it| it.checked && !it.already).count() as i32;
        app.global::<ScanState>()
            .set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        app.global::<ScanState>().set_selected(selected);
    });
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State {
        cfg, view, asio, ..
    } = st;

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<ScanState>().on_pick_root(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(folder) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            let my_gen = SCAN_GEN.with(|g| {
                let n = g.get().wrapping_add(1);
                g.set(n);
                n
            });
            app.set_scan_open(true);
            app.global::<ScanState>().set_busy(true);
            app.global::<ScanState>()
                .set_rows(ModelRc::from(Rc::new(VecModel::<ScanRow>::default())));
            app.global::<ScanState>().set_selected(0);
            let existing: Vec<String> = cfg
                .borrow()
                .library
                .games
                .iter()
                .map(|g| norm_path(&g.folder))
                .collect();
            let aw = app.as_weak();
            std::thread::spawn(move || {
                let found = crate::scan::scan_root(&folder, 4);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(app) = aw.upgrade() else { return };
                    if SCAN_GEN.with(|g| g.get()) != my_gen {
                        return;
                    }
                    let items: Vec<ScanItem> = found
                        .into_iter()
                        .map(|g| {
                            let already = existing
                                .iter()
                                .any(|e| *e == norm_path(&g.folder.to_string_lossy()));
                            ScanItem {
                                checked: !already,
                                already,
                                game: g,
                            }
                        })
                        .collect();
                    SCAN.with(|s| *s.borrow_mut() = items);
                    app.global::<ScanState>().set_busy(false);
                    push_rows(&app);
                });
            });
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<ScanState>().on_toggle(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if i < 0 {
                return;
            }
            SCAN.with(|s| {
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
        app.global::<ScanState>().on_import(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let picks: Vec<(bool, String, String, String)> = SCAN.with(|s| {
                s.borrow()
                    .iter()
                    .filter(|it| it.checked && !it.already)
                    .map(|it| {
                        (
                            matches!(it.game.kind, FoundKind::Segatools),
                            it.game.exe.clone(),
                            it.game.folder.to_string_lossy().into_owned(),
                            it.game.name.clone(),
                        )
                    })
                    .collect()
            });
            if picks.is_empty() {
                app.set_scan_open(false);
                return;
            }
            let count = picks.len();
            let r = mutate_library(&cfg, |c| {
                let spice_server = c
                    .library
                    .servers
                    .iter()
                    .find(|s| !s.segatools)
                    .map(|s| s.id);
                let sega_server = c.library.servers.iter().find(|s| s.segatools).map(|s| s.id);
                for (sega, exe, folder, name) in &picks {
                    let entry = if *sega {
                        GameEntry {
                            id: Uuid::new_v4(),
                            name: name.clone(),
                            server_id: sega_server,
                            folder: folder.clone(),
                            exe: exe.clone(),
                            segatools: true,
                            ..GameEntry::default()
                        }
                    } else {
                        GameEntry {
                            id: Uuid::new_v4(),
                            name: name.clone(),
                            server_id: spice_server,
                            folder: folder.clone(),
                            exe: exe.clone(),
                            ..GameEntry::default()
                        }
                    };
                    c.library.games.push(entry);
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
            app.set_scan_open(false);
            toast(
                &app,
                ToastKind::Success,
                format!(
                    "Imported {count} {}",
                    if count == 1 { "game" } else { "games" }
                ),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::norm_path;

    #[test]
    fn norm_path_unifies_slashes_case_and_trailing() {
        assert_eq!(norm_path("C:\\Games\\IIDX\\"), "c:/games/iidx");
        assert_eq!(norm_path("C:/Games/IIDX"), "c:/games/iidx");
        assert_eq!(norm_path("  D:/A/B//  "), "d:/a/b");
        assert_eq!(norm_path("C:\\Games\\IIDX"), norm_path("c:/games/iidx/"));
    }
}
