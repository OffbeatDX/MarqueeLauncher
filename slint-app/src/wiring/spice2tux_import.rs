//! Import the Linux runner's saved library without scanning game folders.
use super::scan::{add_games, ImportServers, LOCAL_PLAY_GUIDANCE};
use crate::config::{Config, GameEntry};
use crate::spice2tux::{self, SavedGame};
use crate::state::State;
use crate::{AppWindow, Nav, Spice2tuxRow, Spice2tuxState};
use marquee_core::library::norm_path;
use slint::{ComponentHandle, Model, VecModel};
use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use uuid::Uuid;

thread_local! {
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

fn existing_folders(games: &[GameEntry]) -> HashSet<String> {
    games
        .iter()
        .filter(|g| !g.folder.trim().is_empty())
        .map(|g| norm_path(&g.folder))
        .collect()
}

fn import_row(game: SavedGame, existing: &HashSet<String>) -> Spice2tuxRow {
    let folder = game.path.to_string_lossy();
    let already = existing.contains(&norm_path(&folder));
    let detail = if game.model.is_empty() {
        game.path.display().to_string()
    } else {
        format!("{}  ·  {}", game.model, game.path.display())
    };
    Spice2tuxRow {
        name: game.name.into(),
        folder: folder.as_ref().into(),
        detail: detail.into(),
        checked: !already,
        already,
    }
}

// Saved paths come from JSON strings, so the model holds the complete path.
fn entry(row: Spice2tuxRow, servers: ImportServers) -> GameEntry {
    GameEntry {
        id: Uuid::new_v4(),
        name: row.name.to_string(),
        server_id: servers.spice,
        folder: row.folder.to_string(),
        exe: spice2tux::detected_exe(Path::new(row.folder.as_str())),
        ..GameEntry::default()
    }
}

fn selected(row: &Spice2tuxRow) -> bool {
    row.checked && !row.already
}

fn guidance(servers: ImportServers, count: i32) -> &'static str {
    if servers.spice.is_none() && count > 0 {
        LOCAL_PLAY_GUIDANCE
    } else {
        ""
    }
}

fn update_selection(app: &AppWindow, servers: ImportServers) {
    let state = app.global::<Spice2tuxState>();
    let count = state.get_rows().iter().filter(selected).count() as i32;
    state.set_selected(count);
    state.set_guidance(guidance(servers, count).into());
}

fn rescan(app: &AppWindow, cfg: &Config) {
    let generation = GENERATION.get().wrapping_add(1);
    GENERATION.set(generation);
    let state = app.global::<Spice2tuxState>();
    state.set_busy(true);
    state.set_error(Default::default());
    state.set_rows(Default::default());
    state.set_selected(0);
    state.set_guidance(Default::default());
    let nav = app.global::<Nav>();
    if nav.get_spice2tux() > 0 {
        nav.set_spice2tux(0);
    }
    let existing = existing_folders(&cfg.library.games);
    let servers = ImportServers::new(&cfg.library.servers);
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let result = spice2tux::saved_games();
        let _ = weak.upgrade_in_event_loop(move |app| {
            if GENERATION.get() != generation {
                return;
            }
            let state = app.global::<Spice2tuxState>();
            state.set_busy(false);
            if !app.get_spice2tux_import_open() {
                return;
            }
            match result {
                Ok(games) => {
                    let rows: Vec<_> = games
                        .into_iter()
                        .map(|g| import_row(g, &existing))
                        .collect();
                    // Keep focus on Cancel or Import if the user moved there during the read.
                    let nav = app.global::<Nav>();
                    let footer = nav.get_spice2tux();
                    let count = rows.len() as i32;
                    state.set_rows(Rc::new(VecModel::from(rows)).into());
                    if footer > 0 {
                        nav.set_spice2tux(footer + count);
                    }
                    update_selection(&app, servers);
                }
                Err(error) => state.set_error(error.into()),
            }
        });
    });
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let state = app.global::<Spice2tuxState>();
    let weak = app.as_weak();
    state.on_open_import(move || {
        let Some(app) = weak.upgrade() else { return };
        app.set_spice2tux_import_open(true);
        app.global::<Spice2tuxState>().invoke_rescan();
    });

    let weak = app.as_weak();
    let cfg = st.cfg.clone();
    state.on_rescan(move || {
        let Some(app) = weak.upgrade() else { return };
        rescan(&app, &cfg.borrow());
    });

    let weak = app.as_weak();
    let cfg = st.cfg.clone();
    state.on_toggle(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let rows = app.global::<Spice2tuxState>().get_rows();
        let Ok(i) = usize::try_from(i) else { return };
        let Some(mut row) = rows.row_data(i) else {
            return;
        };
        if !row.already {
            row.checked = !row.checked;
            rows.set_row_data(i, row);
            update_selection(&app, ImportServers::new(&cfg.borrow().library.servers));
        }
    });

    let weak = app.as_weak();
    let st = st.clone();
    state.on_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let state = app.global::<Spice2tuxState>();
        if !app.get_spice2tux_import_open() || state.get_busy() {
            return;
        }
        let servers = ImportServers::new(&st.cfg.borrow().library.servers);
        let picks = state
            .get_rows()
            .iter()
            .filter(selected)
            .map(|row| entry(row, servers))
            .collect();
        add_games(&app, &st, picks);
        app.set_spice2tux_import_open(false);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerProfile;
    use crate::e2e::{cleanup_dir, scratch_dir};

    fn game(path: &Path) -> SavedGame {
        SavedGame {
            path: path.into(),
            name: "IIDX".into(),
            model: "LDJ".into(),
            profile: "custom".into(),
        }
    }

    fn server() -> ServerProfile {
        ServerProfile {
            id: Uuid::new_v4(),
            url: "http://localhost/".into(),
            pcbid: "1234".into(),
            ..Default::default()
        }
    }

    #[test]
    fn folders_ignore_case_and_trailing_separators_and_skip_empty_entries() {
        let existing = existing_folders(&[
            GameEntry::default(),
            GameEntry {
                folder: " /Games/IIDX// ".into(),
                ..Default::default()
            },
        ]);
        assert_eq!(existing.len(), 1);
        let old = import_row(game(Path::new("/games/iidx")), &existing);
        assert!(old.already && !old.checked);
        assert_eq!(old.detail, "LDJ  ·  /games/iidx");
        let mut new = game(Path::new("/games/other"));
        new.model.clear();
        let new = import_row(new, &existing);
        assert!(!new.already && new.checked);
        assert_eq!(new.detail, "/games/other");
    }

    #[test]
    fn entries_use_the_installed_executable_and_first_valid_spice_server() {
        let dir = scratch_dir("spice2tux_entry");
        let row = import_row(game(&dir), &HashSet::new());
        std::fs::write(dir.join("spice.exe"), []).unwrap();
        let local = entry(row.clone(), ImportServers::new(&[]));
        assert!(local.is_spice() && !local.id.is_nil());
        assert_eq!(local.name, "IIDX");
        assert_eq!(local.folder, dir.to_string_lossy());
        assert_eq!(local.exe, "spice.exe");
        assert_eq!(local.server_id, None);

        let invalid = ServerProfile {
            pcbid: String::new(),
            ..server()
        };
        let sega = ServerProfile {
            segatools: true,
            url: "example.com".into(),
            ..server()
        };
        let nil = ServerProfile {
            id: Uuid::nil(),
            ..server()
        };
        let valid = server();
        let id = valid.id;
        let servers = ImportServers::new(&[invalid, sega, nil, valid, server()]);
        std::fs::write(dir.join("spice64.exe"), []).unwrap();
        let online = entry(row, servers);
        assert_ne!(online.id, local.id);
        assert_eq!(online.server_id, Some(id));
        assert_eq!(online.exe, "spice64.exe");
        cleanup_dir(&dir);
    }

    #[test]
    fn local_play_guidance_requires_selected_new_games_and_no_usable_profile() {
        let servers = ImportServers::new(&[]);
        assert_eq!(guidance(servers, 0), "");
        assert_eq!(
            guidance(servers, 1),
            "spice2x games will use local play (-ea). To play online, add a profile in Settings → Servers and choose it in Edit → Server."
        );
        assert_eq!(guidance(ImportServers::new(&[server()]), 2), "");
    }
}
