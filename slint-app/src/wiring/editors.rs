use crate::state::{mutate_library, mutate_library_and_stats, State};
use crate::ui_model::*;
use crate::{artcache, config, AppWindow, GameEdit, GameKind, Servers, TextLimits, ToastKind};
use slint::{ComponentHandle, Image, Model};
use uuid::Uuid;

fn rotation_to_index(r: Option<i32>) -> i32 {
    match r {
        Some(0) => 1,
        Some(90) => 2,
        Some(180) => 3,
        Some(270) => 4,
        _ => 0,
    }
}
fn index_to_rotation(i: i32) -> Option<i32> {
    match i {
        1 => Some(0),
        2 => Some(90),
        3 => Some(180),
        4 => Some(270),
        _ => None,
    }
}

/// Patch freshly fetched Steam cover/banner art onto `id` iff it still exists,
/// matches `appid`, and has no user-chosen cover yet. Returns the live index.
pub(crate) fn patch_steam_art(
    games: &mut [config::GameEntry],
    id: Uuid,
    appid: u32,
    cover: &str,
    banner: &str,
) -> Option<usize> {
    let idx = games.iter().position(|g| g.id == id)?;
    let g = &mut games[idx];
    if g.steam_appid == appid && g.icon_path.trim().is_empty() {
        g.icon_path = cover.to_string();
        if g.banner.is_none() && !banner.is_empty() {
            g.banner = Some(banner.to_string());
        }
        Some(idx)
    } else {
        None
    }
}

fn server_id_at(cfg: &config::Config, sega: bool, i: i32) -> Option<Uuid> {
    if i < 0 {
        return None;
    }
    cfg.library
        .servers
        .iter()
        .filter(|s| s.segatools == sega)
        .nth(i as usize)
        .map(|s| s.id)
}

fn base_game_entry_from_editor(app: &AppWindow, id: Uuid) -> config::GameEntry {
    let cover = app.global::<GameEdit>().get_cover_path().trim().to_string();
    let banner = app
        .global::<GameEdit>()
        .get_banner_path()
        .trim()
        .to_string();
    let banner = if banner.is_empty() {
        None
    } else {
        Some(banner)
    };
    config::GameEntry {
        id,
        name: app.global::<GameEdit>().get_name().trim().to_string(),
        icon_path: cover,
        banner,
        screen_rotation: index_to_rotation(app.global::<GameEdit>().get_rotation_index()),
        touch_main: app.global::<GameEdit>().get_touch_main(),
        ..config::GameEntry::default()
    }
}

fn parse_editor_args(app: &AppWindow) -> Vec<String> {
    app.global::<GameEdit>()
        .get_args()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn build_generic_game_entry(
    app: &AppWindow,
    base: config::GameEntry,
) -> Result<config::GameEntry, &'static str> {
    let target = app.global::<GameEdit>().get_target().trim().to_string();
    if target.is_empty() {
        return Err("Choose a program to launch.");
    }
    Ok(config::GameEntry {
        server_id: None,
        folder: app.global::<GameEdit>().get_workdir().trim().to_string(),
        exe: target,
        args: parse_editor_args(app),
        generic: true,
        ..base
    })
}

fn build_segatools_game_entry(
    app: &AppWindow,
    base: config::GameEntry,
    server_id: Option<Uuid>,
) -> Result<config::GameEntry, &'static str> {
    let folder = app.global::<GameEdit>().get_folder().trim().to_string();
    if folder.is_empty() {
        return Err("Game folder is required.");
    }
    if !crate::segatools::has_ini(std::path::Path::new(&folder)) {
        return Err("No segatools.ini found in that folder.");
    }
    let target = app.global::<GameEdit>().get_target().trim().to_string();
    if target.is_empty() {
        return Err("Choose a start script (.bat).");
    }
    Ok(config::GameEntry {
        server_id,
        folder,
        exe: target,
        segatools: true,
        track_image: app.global::<GameEdit>().get_track().trim().to_string(),
        ..base
    })
}

fn build_steam_game_entry(
    app: &AppWindow,
    base: config::GameEntry,
) -> Result<config::GameEntry, &'static str> {
    let appid: u32 = app
        .global::<GameEdit>()
        .get_steam_appid()
        .trim()
        .parse()
        .unwrap_or(0);
    if appid == 0 {
        return Err("Enter a valid Steam AppID.");
    }
    Ok(config::GameEntry {
        server_id: None,
        folder: String::new(),
        exe: String::new(),
        steam_appid: appid,
        track_image: app.global::<GameEdit>().get_track().trim().to_string(),
        ..base
    })
}

fn build_spice_game_entry(
    app: &AppWindow,
    base: config::GameEntry,
    server_id: Option<Uuid>,
) -> Result<config::GameEntry, &'static str> {
    let folder = app.global::<GameEdit>().get_folder().trim().to_string();
    if folder.is_empty() {
        return Err("Game folder is required.");
    }
    let args = parse_editor_args(app);
    if args
        .iter()
        .flat_map(|l| l.split_whitespace())
        .any(|t| t == "-url" || t == "-p")
    {
        return Err("Remove -url and -p — they're added automatically from the server.");
    }
    Ok(config::GameEntry {
        server_id,
        folder,
        exe: if app.global::<GameEdit>().get_exe_index() == 1 {
            "spice.exe".into()
        } else {
            "spice64.exe".into()
        },
        args,
        auto_update: app.global::<GameEdit>().get_autoupdate(),
        ..base
    })
}

fn build_game_entry_from_editor(
    app: &AppWindow,
    cfg: &config::Config,
    editing_game_id: Option<Uuid>,
) -> Result<config::GameEntry, &'static str> {
    if app.global::<GameEdit>().get_name().trim().is_empty() {
        return Err("Name is required.");
    }
    let base = base_game_entry_from_editor(app, editing_game_id.unwrap_or_else(Uuid::new_v4));
    let ge = app.global::<GameEdit>();
    match ge.get_kind() {
        GameKind::Generic => build_generic_game_entry(app, base),
        GameKind::Segatools => build_segatools_game_entry(
            app,
            base,
            server_id_at(cfg, true, ge.get_server_index_sega()),
        ),
        GameKind::Steam => build_steam_game_entry(app, base),
        GameKind::Spice => {
            build_spice_game_entry(app, base, server_id_at(cfg, false, ge.get_server_index()))
        }
    }
}

/// ~2× the on-screen preview box (56px cover / 100px banner) — avoids full-tile decode work.
const EDITOR_COVER_EDGE: u32 = 128;
const EDITOR_BANNER_EDGE: u32 = 200;

/// Reuse art already decoded for the carousel hero, or a warm art-cache entry, so the
/// editor preview doesn't blank-then-pop while a fresh decode runs at a new cache key.
fn editor_banner_preview(app: &AppWindow, source: &str) -> (Image, bool) {
    if source.trim().is_empty() {
        return (Image::default(), false);
    }
    if app.get_hero_has_banner() {
        return (app.get_hero_banner(), true);
    }
    for edge in [EDITOR_BANNER_EDGE, 768, 1024, 1600] {
        if artcache::is_cached(source, edge) {
            if let Some(art) = artcache::ensure(source, edge) {
                return (Image::from_rgba8(cached_to_pixels(art)), true);
            }
        }
    }
    (Image::default(), false)
}

fn load_editor_art_async(
    app_weak: slint::Weak<AppWindow>,
    path: String,
    edge: u32,
    is_cover: bool,
) {
    if path.trim().is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let decoded = decode_rgba(&path, edge);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if !app.get_game_editor_open() {
                return;
            }
            let current = if is_cover {
                app.global::<GameEdit>().get_cover_path()
            } else {
                app.global::<GameEdit>().get_banner_path()
            };
            if current.as_str() != path {
                return;
            }
            if let Some(px) = decoded {
                let img = Image::from_rgba8(px);
                if is_cover {
                    app.global::<GameEdit>().set_cover_img(img);
                } else {
                    app.global::<GameEdit>().set_banner_img(img);
                }
            }
        });
    });
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State {
        cfg,
        view,
        editing_server_id,
        editing_game_id,
        ..
    } = st;

    app.global::<TextLimits>().on_clamp_lines(|text, max| {
        let max = max.max(0) as usize;
        let parts: Vec<&str> = text.split('\n').collect();
        if parts.len() <= max {
            text
        } else {
            parts[..max].join("\n").into()
        }
    });
    app.global::<TextLimits>()
        .on_line_count(|text| text.split('\n').count() as i32);
    app.global::<TextLimits>()
        .on_mask(|n| "*".repeat(n.max(0) as usize).into());

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_server_id = editing_server_id.clone();
        app.global::<Servers>().on_edit(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let c = cfg.borrow();
            let idx = i.max(0) as usize;
            let Some(s) = c.library.servers.get(idx) else {
                return;
            };
            editing_server_id.set(Some(s.id));
            populate_server_editor(&app, Some(s));
        });
    }

    {
        let app_weak = app.as_weak();
        let editing_server_id = editing_server_id.clone();
        app.global::<Servers>().on_add(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            editing_server_id.set(None);
            populate_server_editor(&app, None);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_server_id = editing_server_id.clone();
        let view = view.clone();
        app.global::<Servers>().on_save(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let name = app.global::<Servers>().get_name().trim().to_string();
            let url = app.global::<Servers>().get_url().trim().to_string();
            let segatools = app.global::<Servers>().get_segatools();
            let pcbid = if segatools {
                String::new()
            } else {
                app.global::<Servers>().get_pcbid().trim().to_string()
            };
            let keychip = if segatools {
                app.global::<Servers>().get_keychip().trim().to_string()
            } else {
                String::new()
            };
            if name.is_empty() || url.is_empty() {
                app.global::<Servers>().set_error(
                    if segatools {
                        "Name and server address are required."
                    } else {
                        "Name and service URL are required."
                    }
                    .into(),
                );
                return;
            }
            if !segatools && pcbid.is_empty() {
                app.global::<Servers>()
                    .set_error("PCBID is required for spice2x servers.".into());
                return;
            }
            finish_save(
                Some(&app),
                "library",
                mutate_library(&cfg, |c| match editing_server_id.get() {
                    None => c.library.servers.push(config::ServerProfile {
                        id: Uuid::new_v4(),
                        name: name.clone(),
                        url,
                        pcbid,
                        segatools,
                        keychip,
                    }),
                    Some(sid) => {
                        if let Some(s) = c.library.servers.iter_mut().find(|s| s.id == sid) {
                            s.name = name.clone();
                            s.url = url;
                            s.pcbid = pcbid;
                            s.segatools = segatools;
                            s.keychip = keychip;
                        }
                    }
                }),
            );
            app.set_server_editor_open(false);
            refresh_servers(&app, &cfg.borrow(), &view.games);
            view.rebuild();
            app.global::<Servers>().invoke_check();
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_server_id = editing_server_id.clone();
        let view = view.clone();
        app.global::<Servers>().on_delete(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if let Some(sid) = editing_server_id.take() {
                finish_save(
                    Some(&app),
                    "library",
                    mutate_library(&cfg, |c| {
                        if let Some(i) = c.library.servers.iter().position(|s| s.id == sid) {
                            let removed = c.library.servers.remove(i);
                            for g in c
                                .library
                                .games
                                .iter_mut()
                                .filter(|g| g.server_id == Some(removed.id))
                            {
                                g.server_id = None;
                            }
                        }
                    }),
                );
            }
            app.set_server_editor_open(false);
            refresh_servers(&app, &cfg.borrow(), &view.games);
            view.rebuild();
            app.global::<Servers>().invoke_check();
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_game_id = editing_game_id.clone();
        let view = view.clone();
        app.on_game_edit(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(idx) = focused_game_index(&app, &view) else {
                return;
            };
            clear_search(&app, &view);
            let pos = view.display_of(idx).unwrap_or(idx as i32);
            app.set_focused_index(pos);
            let c = cfg.borrow();
            let Some(g) = c.library.games.get(idx) else {
                return;
            };
            let spice_idx = c
                .library
                .servers
                .iter()
                .filter(|s| !s.segatools)
                .position(|s| Some(s.id) == g.server_id)
                .map(|i| i as i32)
                .unwrap_or(-1);
            let sega_idx = c
                .library
                .servers
                .iter()
                .filter(|s| s.segatools)
                .position(|s| Some(s.id) == g.server_id)
                .map(|i| i as i32)
                .unwrap_or(-1);
            let cover_img = view
                .games
                .row_data(idx)
                .map(|gm| gm.cover)
                .unwrap_or_default();
            let banner_source = banner_path(g).to_string();
            let (banner_img, banner_ready) = editor_banner_preview(&app, &banner_source);
            editing_game_id.set(Some(g.id));
            populate_game_editor(&app, Some(g), cover_img, banner_img, spice_idx, sega_idx);
            if !banner_ready && !banner_source.is_empty() {
                load_editor_art_async(app.as_weak(), banner_source, EDITOR_BANNER_EDGE, false);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_game_id = editing_game_id.clone();
        let view = view.clone();
        app.on_game_add(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            clear_search(&app, &view);
            let spice_idx = if cfg.borrow().library.servers.iter().any(|s| !s.segatools) {
                0
            } else {
                -1
            };
            editing_game_id.set(None);
            populate_game_editor(
                &app,
                None,
                Image::default(),
                Image::default(),
                spice_idx,
                -1,
            );
            // A new entry defaults to spice2x; where this build can't run the
            // arcade kinds (and the picker hides them), start on Generic.
            app.global::<GameEdit>()
                .set_kind(if crate::platform::HAS_ARCADE {
                    GameKind::Spice
                } else {
                    GameKind::Generic
                });
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_game_id = editing_game_id.clone();
        let view = view.clone();
        app.global::<GameEdit>().on_save(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let editing_id = editing_game_id.get();
            let mut entry = match build_game_entry_from_editor(&app, &cfg.borrow(), editing_id) {
                Ok(e) => e,
                Err(msg) => {
                    app.global::<GameEdit>().set_error(msg.into());
                    return;
                }
            };
            // The editor has no favourite control, so an edit keeps the game's
            // own; replacing the whole entry used to clear it.
            if let Some(id) = editing_id {
                if let Some(old) = cfg.borrow().library.games.iter().find(|g| g.id == id) {
                    entry.favorite = old.favorite;
                }
            }
            let game_id = entry.id;
            let fetch_appid = if entry.steam_appid > 0 && entry.icon_path.trim().is_empty() {
                entry.steam_appid
            } else {
                0
            };
            let ui_game = to_ui_game(&cfg.borrow(), &entry, false);
            let mut saved_idx = None;
            let mut pushed_new = false;
            finish_save(
                Some(&app),
                "library",
                mutate_library(&cfg, |c| {
                    if let Some(id) = editing_id {
                        if let Some(pos) = c.library.games.iter().position(|g| g.id == id) {
                            c.library.games[pos] = entry;
                            saved_idx = Some(pos);
                            return;
                        }
                    }
                    c.library.games.push(entry);
                    saved_idx = Some(c.library.games.len() - 1);
                    pushed_new = true;
                }),
            );
            if let Some(new_idx) = saved_idx {
                if pushed_new {
                    view.games.push(ui_game);
                    view.rebuild();
                } else if new_idx < view.games.row_count() {
                    view.update_row(new_idx, ui_game);
                }
                rebuild_chips(&app, &view, &cfg.borrow());
                let pos = view
                    .display_of(new_idx)
                    .unwrap_or_else(|| (view.model.row_count() as i32 - 1).max(0));
                app.set_focused_index(pos);
            }
            app.set_game_editor_open(false);
            crate::wiring::hero::invalidate_and_refresh(&app);

            if fetch_appid > 0 {
                let app_weak = app_weak.clone();
                let game_id_str = game_id.to_string();
                std::thread::spawn(move || {
                    let result = crate::steam::fetch_art(fetch_appid);
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(app) = app_weak.upgrade() else {
                            return;
                        };
                        match result {
                            Ok((cover, banner)) => {
                                app.global::<GameEdit>().invoke_steam_art_fetched(
                                    game_id_str.into(),
                                    fetch_appid as i32,
                                    cover.into(),
                                    banner.unwrap_or_default().into(),
                                )
                            }
                            Err(e) => {
                                log::warn!("{e}");
                                toast(&app, ToastKind::Error, e);
                            }
                        }
                    });
                });
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.global::<GameEdit>()
            .on_steam_art_fetched(move |game_id, appid, cover, banner| {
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
                        patched_idx =
                            patch_steam_art(&mut c.library.games, id, appid, &cover, &banner);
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
                toast(&app, ToastKind::Success, "Fetched Steam art");
            });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let editing_game_id = editing_game_id.clone();
        let view = view.clone();
        app.global::<GameEdit>().on_delete(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if let Some(id) = editing_game_id.take() {
                let mut removed_idx = None;
                let existed = cfg.borrow().library.games.iter().any(|g| g.id == id);
                if existed {
                    finish_save(
                        Some(&app),
                        "library",
                        mutate_library_and_stats(&cfg, |c| {
                            if let Some(i) = c.library.games.iter().position(|g| g.id == id) {
                                let removed = c.library.games.remove(i);
                                c.stats.games.remove(&removed.id);
                                removed_idx = Some(i);
                            }
                        }),
                    );
                }
                if let Some(i) = removed_idx {
                    if i < view.games.row_count() {
                        view.games.remove(i);
                    }
                    view.rebuild();
                    rebuild_chips(&app, &view, &cfg.borrow());
                    let n = view.model.row_count() as i32;
                    app.set_focused_index(app.get_focused_index().clamp(0, n));
                    app.invoke_focus_changed();
                }
            }
            app.set_game_editor_open(false);
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<GameEdit>().on_browse_folder(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(folder) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            app.global::<GameEdit>()
                .set_folder(folder.to_string_lossy().into_owned().into());
            if app.global::<GameEdit>().get_is_new() {
                match crate::scan::detect_dir(&folder) {
                    Some((crate::scan::FoundKind::Spice2x, exe)) => {
                        app.global::<GameEdit>().set_kind(GameKind::Spice);
                        app.global::<GameEdit>()
                            .set_exe_index(if exe == "spice.exe" { 1 } else { 0 });
                    }
                    Some((crate::scan::FoundKind::Segatools, bat)) => {
                        app.global::<GameEdit>().set_kind(GameKind::Segatools);
                        if !bat.trim().is_empty() {
                            app.global::<GameEdit>().set_target(bat.into());
                        }
                    }
                    None => {}
                }
                if app.global::<GameEdit>().get_name().trim().is_empty() {
                    app.global::<GameEdit>()
                        .set_name(crate::scan::leaf_name(&folder).into());
                }
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.global::<GameEdit>().on_browse_workdir(move || {
            pick_into(
                &app_weak,
                || rfd::FileDialog::new().pick_folder(),
                |app, p| app.global::<GameEdit>().set_workdir(p.into()),
            );
        });
    }
    {
        let app_weak = app.as_weak();
        app.global::<GameEdit>().on_browse_target(move || {
            pick_into(
                &app_weak,
                || {
                    let dialog = rfd::FileDialog::new();
                    // Elsewhere a program often has no extension (or is a .sh
                    // or .AppImage), so there's no filter to offer.
                    #[cfg(windows)]
                    let dialog = dialog.add_filter("Programs", &["exe", "bat", "cmd", "ps1"]);
                    dialog.pick_file()
                },
                |app, p| app.global::<GameEdit>().set_target(p.into()),
            );
        });
    }
    {
        let app_weak = app.as_weak();
        app.global::<GameEdit>().on_choose_cover(move || {
            pick_into(
                &app_weak,
                || {
                    rfd::FileDialog::new()
                        .add_filter("Images", &["png", "jpg", "jpeg", "ico", "webp"])
                        .pick_file()
                },
                |app, p| {
                    app.global::<GameEdit>().set_cover_path(p.as_str().into());
                    load_editor_art_async(app.as_weak(), p, EDITOR_COVER_EDGE, true);
                },
            );
        });
    }
    {
        let app_weak = app.as_weak();
        app.global::<GameEdit>().on_choose_banner(move || {
            pick_into(
                &app_weak,
                || {
                    rfd::FileDialog::new()
                        .add_filter("Images", &["png", "jpg", "jpeg", "ico", "webp"])
                        .pick_file()
                },
                |app, p| {
                    app.global::<GameEdit>().set_banner_path(p.as_str().into());
                    load_editor_art_async(app.as_weak(), p, EDITOR_BANNER_EDGE, false);
                },
            );
        });
    }
}

fn populate_server_editor(app: &AppWindow, server: Option<&config::ServerProfile>) {
    let se = app.global::<Servers>();
    let s = server.cloned().unwrap_or_default();
    se.set_is_new(server.is_none());
    se.set_title(s.name.as_str().into());
    se.set_name(s.name.as_str().into());
    se.set_url(s.url.as_str().into());
    se.set_pcbid(s.pcbid.as_str().into());
    se.set_segatools(s.segatools);
    se.set_keychip(s.keychip.as_str().into());
    se.set_error("".into());
    app.set_server_editor_open(true);
}

/// Fill the game editor from `game`, or with a new game's defaults.
fn populate_game_editor(
    app: &AppWindow,
    game: Option<&config::GameEntry>,
    cover_img: slint::Image,
    banner_img: slint::Image,
    spice_server_idx: i32,
    sega_server_idx: i32,
) {
    let ge = app.global::<GameEdit>();
    let g = game.cloned().unwrap_or_default();
    let kind = game_kind(&g);
    ge.set_is_new(game.is_none());
    ge.set_title(g.name.as_str().into());
    ge.set_kind(kind);
    ge.set_name(g.name.as_str().into());
    // A generic game's folder is its working folder; the others' is the game's.
    let (folder, workdir) = if kind == GameKind::Generic {
        ("", g.folder.as_str())
    } else {
        (g.folder.as_str(), "")
    };
    ge.set_folder(folder.into());
    ge.set_workdir(workdir.into());
    // The launched program: segatools' start script or a generic target. A
    // spice game's `exe` is the spice binary, picked by exe_index instead.
    ge.set_target(match kind {
        GameKind::Generic | GameKind::Segatools => g.exe.as_str().into(),
        GameKind::Spice | GameKind::Steam => "".into(),
    });
    ge.set_exe_index(if g.exe == "spice.exe" { 1 } else { 0 });
    ge.set_server_index(spice_server_idx);
    ge.set_server_index_sega(sega_server_idx);
    ge.set_autoupdate(g.auto_update);
    ge.set_rotation_index(rotation_to_index(g.screen_rotation));
    ge.set_touch_main(g.touch_main);
    ge.set_args(g.args.join("\n").into());
    ge.set_track(g.track_image.as_str().into());
    ge.set_steam_appid(if g.steam_appid > 0 {
        g.steam_appid.to_string().into()
    } else {
        "".into()
    });
    ge.set_cover_img(cover_img);
    ge.set_cover_path(g.icon_path.as_str().into());
    ge.set_banner_img(banner_img);
    ge.set_banner_path(game.map(banner_path).unwrap_or("").into());
    ge.set_error("".into());
    app.set_game_editor_open(true);
}

fn pick_into(
    app_weak: &slint::Weak<AppWindow>,
    pick: impl FnOnce() -> Option<std::path::PathBuf>,
    set: impl FnOnce(&AppWindow, String),
) {
    let Some(app) = app_weak.upgrade() else {
        return;
    };
    if let Some(p) = pick() {
        set(&app, p.to_string_lossy().into_owned());
    }
}
