use crate::config::{GameEntry, ServerProfile};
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

fn selected_games(items: &[ScanItem]) -> impl Iterator<Item = &FoundGame> {
    items
        .iter()
        .filter(|it| it.checked && !it.already)
        .map(|it| &it.game)
}

pub(super) const LOCAL_PLAY_GUIDANCE: &str = "spice2x games will use local play (-ea). To play online, add a profile in Settings → Servers and choose it in Edit → Server.";

#[derive(Clone, Copy)]
pub(super) struct ImportServers {
    pub(super) spice: Option<Uuid>,
    sega: Option<Uuid>,
}

impl ImportServers {
    pub(super) fn new(profiles: &[ServerProfile]) -> Self {
        let first = |sega| {
            profiles
                .iter()
                .find(|s| s.segatools == sega && !s.id.is_nil() && s.validate_connection().is_ok())
                .map(|s| s.id)
        };
        Self {
            spice: first(false),
            sega: first(true),
        }
    }

    fn guidance(self, items: &[ScanItem]) -> String {
        let mut lines = Vec::new();
        if self.spice.is_none() && selected_games(items).any(|g| g.kind == FoundKind::Spice2x) {
            lines.push(if cfg!(target_os = "linux") {
                LOCAL_PLAY_GUIDANCE
            } else {
                "spice2x games will import without a server. Add or fix one in Settings → Servers, then select it in Edit → Server for each game."
            });
        }
        if selected_games(items).any(|g| g.kind == FoundKind::Segatools) {
            if self.sega.is_none() {
                lines.push("segatools games will use their existing segatools.ini.");
            }
            lines.push(if cfg!(target_os = "linux") {
                "Tracking ends when the script exits. Use Edit → Game process for a native executable, or leave it empty for Wine."
            } else {
                "Tracking ends when the segatools script exits. If the game keeps running, find its .exe name in Task Manager → Details and enter it in Edit → Game process."
            });
        }
        lines.join("\n")
    }

    fn entry(self, game: &FoundGame) -> GameEntry {
        let segatools = game.kind == FoundKind::Segatools;
        GameEntry {
            id: Uuid::new_v4(),
            name: game.name.clone(),
            server_id: if segatools { self.sega } else { self.spice },
            folder: game.folder.to_string_lossy().into_owned(),
            exe: game.exe.clone(),
            segatools,
            // The scan identifies a start script, never the process to track or stop.
            ..GameEntry::default()
        }
    }
}

fn push_rows(app: &AppWindow, servers: ImportServers) {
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
        let selected = selected_games(&s).count() as i32;
        app.global::<ScanState>()
            .set_guidance(servers.guidance(&s).into());
        app.global::<ScanState>()
            .set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        app.global::<ScanState>().set_selected(selected);
    });
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let cfg = &st.cfg;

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
            app.global::<ScanState>().set_guidance("".into());
            let servers = ImportServers::new(&cfg.borrow().library.servers);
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
                    push_rows(&app, servers);
                });
            });
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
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
            push_rows(&app, ImportServers::new(&cfg.borrow().library.servers));
        });
    }

    {
        let app_weak = app.as_weak();
        let st = st.clone();
        app.global::<ScanState>().on_import(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let servers = ImportServers::new(&st.cfg.borrow().library.servers);
            let picks: Vec<_> = SCAN.with(|s| {
                selected_games(&s.borrow())
                    .map(|g| servers.entry(g))
                    .collect()
            });
            add_games(&app, &st, picks);
            app.set_scan_open(false);
        });
    }
}

/// Both arcade importers append one batch and focus the last game in display order.
pub(super) fn add_games(app: &AppWindow, st: &State, picks: Vec<GameEntry>) {
    if picks.is_empty() {
        return;
    }
    let count = picks.len();
    let result = mutate_library(&st.cfg, |c| c.library.games.extend(picks));
    let saved = result.is_ok();
    finish_save(Some(app), "library", result);

    let last_src = st.cfg.borrow().library.games.len() - 1;
    apply_config(app, &st.view, &st.cfg.borrow(), &st.asio);
    // Settings can open the importer over a filtered library.
    if st.view.display_of(last_src).is_none() {
        app.invoke_filter_chip("clear".into());
    }
    if let Some(d) = st.view.display_of(last_src) {
        app.set_focused_index(d);
    }
    warm_covers(app, &st.view, &st.cfg);
    crate::wiring::hero::invalidate_and_refresh(app);
    app.invoke_focus_changed();
    if saved {
        toast(
            app,
            ToastKind::Success,
            format!(
                "Imported {count} {}",
                if count == 1 { "game" } else { "games" }
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: FoundKind) -> ScanItem {
        ScanItem {
            game: FoundGame {
                kind,
                name: "Game".into(),
                folder: "games/test".into(),
                exe: match kind {
                    FoundKind::Segatools => "start.bat",
                    FoundKind::Spice2x => "spice64.exe",
                }
                .into(),
            },
            checked: true,
            already: false,
        }
    }

    #[test]
    fn guidance_follows_only_selected_new_games() {
        let mut items = [item(FoundKind::Segatools), item(FoundKind::Spice2x)];
        let servers = ImportServers::new(&[]);
        let guidance = servers.guidance(&items);
        assert!(guidance.contains("Edit → Game process"));
        assert!(guidance.contains("segatools.ini"));
        assert!(guidance.contains("Edit → Server"));
        items[0].checked = false;
        assert!(!servers.guidance(&items).contains("Game process"));
        items[1].already = true;
        assert!(servers.guidance(&items).is_empty());
    }

    #[test]
    fn import_skips_unusable_profiles_and_never_guesses_a_tracking_target() {
        let sega = ServerProfile {
            id: Uuid::new_v4(),
            segatools: true,
            url: "example.com".into(),
            ..Default::default()
        };
        let spice = ServerProfile {
            id: Uuid::new_v4(),
            url: "http://localhost/".into(),
            pcbid: "1234".into(),
            ..Default::default()
        };
        let invalid = ServerProfile {
            id: Uuid::new_v4(),
            url: "http://localhost/".into(),
            ..Default::default()
        };
        let game = item(FoundKind::Spice2x);
        let servers = ImportServers::new(&[invalid.clone(), sega.clone()]);
        assert_eq!(servers.entry(&game.game).server_id, None);
        let servers = ImportServers::new(&[invalid, sega.clone(), spice.clone()]);
        let script = item(FoundKind::Segatools);
        let entry = servers.entry(&script.game);
        assert_eq!(entry.server_id, Some(sega.id));
        assert_eq!(entry.exe, "start.bat");
        assert!(entry.track_image.is_empty());
        assert!(servers.guidance(&[script]).contains("Game process"));
        assert_eq!(servers.entry(&game.game).server_id, Some(spice.id));
        assert!(servers.guidance(&[game]).is_empty());
    }

    #[test]
    fn norm_path_unifies_slashes_case_and_trailing() {
        assert_eq!(norm_path("C:\\Games\\IIDX\\"), "c:/games/iidx");
        assert_eq!(norm_path("C:/Games/IIDX"), "c:/games/iidx");
        assert_eq!(norm_path("  D:/A/B//  "), "d:/a/b");
        assert_eq!(norm_path("C:\\Games\\IIDX"), norm_path("c:/games/iidx/"));
    }
}
