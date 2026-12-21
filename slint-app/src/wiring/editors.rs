use crate::state::{mutate_library, mutate_library_and_stats, State};
use crate::ui_model::*;
use crate::{artcache, config, AppWindow, GameEdit, GameKind, Servers, TextLimits, ToastKind};
use slint::{ComponentHandle, Image, Model};
use std::path::Path;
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

fn assigned_count(cfg: &config::Config, id: Uuid) -> usize {
    cfg.library
        .games
        .iter()
        .filter(|game| game.server_id == Some(id))
        .count()
}

fn validate_server_edit(
    cfg: &config::Config,
    id: Uuid,
    segatools: bool,
) -> Result<(), &'static str> {
    let server = cfg
        .server_of(Some(id))
        .ok_or("This server was removed. Close the editor and add a new server.")?;
    if server.segatools != segatools && assigned_count(cfg, id) > 0 {
        return Err("Reassign the games using this server before changing its type.");
    }
    Ok(())
}

fn server_id_at(cfg: &config::Config, sega: bool, i: i32) -> Result<Option<Uuid>, &'static str> {
    // Only the explicit "Use segatools.ini" choice bypasses the profile.
    if sega && i == -1 {
        return Ok(None);
    }
    let mut profiles = cfg
        .library
        .servers
        .iter()
        .filter(|s| s.segatools == sega)
        .peekable();
    if !sega && profiles.peek().is_none() {
        return Err(
            "Add a spice2x server in Settings → Servers → Add server, then select it here.",
        );
    }
    let server = usize::try_from(i)
        .ok()
        .and_then(|index| profiles.nth(index))
        .ok_or(if sega {
            "Choose a segatools server or select Use segatools.ini."
        } else {
            "Choose a spice2x server for this game."
        })?;
    if server.id.is_nil() || server.validate_connection().is_err() {
        return Err(if sega {
            "Check the address and keychip in Settings → Servers or choose another server."
        } else {
            "Check the service URL and PCBID in Settings → Servers or choose another server."
        });
    }
    Ok(Some(server.id))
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
        track_image: app.global::<GameEdit>().get_track().trim().to_string(),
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
            server_id_at(cfg, true, ge.get_server_index_sega())?,
        ),
        GameKind::Steam => build_steam_game_entry(app, base),
        GameKind::Spice => {
            // A scan can import games before the first profile exists. Allow
            // editing those rows without assigning an unrelated server.
            if ge.get_server_index() == -1
                && (cfg!(target_os = "linux")
                    || editing_game_id.is_some_and(|id| {
                        cfg.library
                            .games
                            .iter()
                            .any(|g| g.id == id && g.is_spice() && g.server_id.is_none())
                    }))
            {
                return build_spice_game_entry(app, base, None);
            }
            build_spice_game_entry(app, base, server_id_at(cfg, false, ge.get_server_index())?)
        }
    }
}

/// ~2× the on-screen preview box (56px cover / 100px banner) — avoids full-tile decode work.
const EDITOR_COVER_EDGE: u32 = 128;
const EDITOR_BANNER_EDGE: u32 = 200;

/// Disk-cache edges the editor's banner preview can read instead of decoding:
/// its own, the hero's usual buckets and the second screen's.
const EDITOR_BANNER_CACHED: [u32; 7] = [768, 1024, 1280, 1536, BANNER_MAX_EDGE, 1792, 2048];

/// Reuse art already decoded for the carousel hero, so the editor preview doesn't
/// blank-then-pop. Anything else (a warm cache entry included: a 1600px one is
/// ~10 MB of reading) loads through `load_editor_art_async`.
fn editor_banner_preview(app: &AppWindow, source: &str) -> (Image, bool) {
    if let Some(image) = super::hero::cached_banner(app, source) {
        return (image, true);
    }
    (Image::default(), false)
}

/// Editor preview pixels for `path`: the first valid disk-cache entry among
/// `cached`, else a fresh decode at `edge`. Runs on a worker.
fn editor_art(path: &str, edge: u32, cached: &[u32]) -> Option<Pixels> {
    let keys = artcache::preview_keys(path, cached);
    cached_or_decode(keys, path, edge)
}

fn cached_or_decode(
    keys: impl IntoIterator<Item = std::path::PathBuf>,
    path: &str,
    edge: u32,
) -> Option<Pixels> {
    keys.into_iter()
        .find_map(|k| artcache::read_raw(&k))
        .map(cached_to_pixels)
        .or_else(|| decode_rgba(path, edge))
}

fn load_editor_art_async(
    app_weak: slint::Weak<AppWindow>,
    path: String,
    edge: u32,
    is_cover: bool,
    cached: &'static [u32],
) {
    if path.trim().is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let decoded = std::panic::catch_unwind(|| editor_art(&path, edge, cached)).unwrap_or(None);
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
            let img = decoded.map(Image::from_rgba8).unwrap_or_default();
            if is_cover {
                app.global::<GameEdit>().set_cover_img(img);
            } else {
                app.global::<GameEdit>().set_banner_img(img);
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
            let Some(s) = c.library.servers.get(i as usize) else {
                return;
            };
            editing_server_id.set(Some(s.id));
            populate_server_editor(&app, Some(s), assigned_count(&c, s.id));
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
            populate_server_editor(&app, None, 0);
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
            if let Some(id) = editing_server_id.get() {
                if let Err(message) = validate_server_edit(&cfg.borrow(), id, segatools) {
                    app.global::<Servers>().set_error(message.into());
                    return;
                }
            }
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
            let profile = config::ServerProfile {
                id: editing_server_id.get().unwrap_or_else(Uuid::new_v4),
                name,
                url,
                pcbid,
                segatools,
                keychip,
            };
            if let Err(message) = profile.validate_connection() {
                app.global::<Servers>().set_error(message.into());
                return;
            }
            finish_save(
                Some(&app),
                "library",
                mutate_library(&cfg, |c| match editing_server_id.get() {
                    None => c.library.servers.push(profile),
                    Some(sid) => {
                        if let Some(s) = c.library.servers.iter_mut().find(|s| s.id == sid) {
                            *s = profile;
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
                .unwrap_or(
                    if cfg!(target_os = "linux") && g.server_id.is_some() && g.is_spice() {
                        -2
                    } else {
                        -1
                    },
                );
            let sega_idx = c
                .library
                .servers
                .iter()
                .filter(|s| s.segatools)
                .position(|s| Some(s.id) == g.server_id)
                .map(|i| i as i32)
                // A broken reference needs an explicit choice, including
                // when the user wants to switch back to the existing INI.
                .unwrap_or(if g.segatools && g.server_id.is_some() {
                    -2
                } else {
                    -1
                });
            let cover = view.games.row_data(idx).filter(|gm| gm.has_cover);
            let needs_cover = cover.is_none() && !g.icon_path.trim().is_empty();
            let cover_img = cover.map(|gm| gm.cover).unwrap_or_default();
            let banner_source = banner_path(g).to_string();
            let (banner_img, banner_ready) = editor_banner_preview(&app, &banner_source);
            editing_game_id.set(Some(g.id));
            populate_game_editor(&app, Some(g), cover_img, banner_img, spice_idx, sega_idx);
            if needs_cover {
                load_editor_art_async(
                    app.as_weak(),
                    g.icon_path.clone(),
                    EDITOR_COVER_EDGE,
                    true,
                    &[],
                );
            }
            if !banner_ready && !banner_source.is_empty() {
                load_editor_art_async(
                    app.as_weak(),
                    banner_source,
                    EDITOR_BANNER_EDGE,
                    false,
                    &EDITOR_BANNER_CACHED,
                );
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
            let spice_idx = cfg
                .borrow()
                .library
                .servers
                .iter()
                .filter(|s| !s.segatools)
                .position(|s| !s.id.is_nil() && s.validate_connection().is_ok())
                .map_or(-1, |i| i as i32);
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
            // Keep the row's decoded cover when the file is unchanged; a new one
            // is decoded off the UI thread once the row is in place.
            let kept_cover = editing_id.and_then(|id| {
                let c = cfg.borrow();
                let pos = c.library.games.iter().position(|g| g.id == id)?;
                reusable_cover(
                    view.games.row_data(pos).as_ref(),
                    &c.library.games[pos].icon_path,
                    &entry.icon_path,
                )
            });
            let ui_game = to_ui_game_with_cover(&cfg.borrow(), &entry, kept_cover);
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
                invalidate_cover(game_id);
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
                        view.update_row(gi, to_ui_game_with_cover(&cfg.borrow(), &g, None));
                        refresh_covers();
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
        app.global::<GameEdit>().on_open_spice2tux(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let folder = app.global::<GameEdit>().get_folder();
            let folder = folder.trim();
            if let Err(e) =
                crate::spice2tux::open_gui((!folder.is_empty()).then_some(Path::new(folder)))
            {
                toast(&app, ToastKind::Error, e);
            }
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
                    load_editor_art_async(app.as_weak(), p, EDITOR_COVER_EDGE, true, &[]);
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
                    load_editor_art_async(app.as_weak(), p, EDITOR_BANNER_EDGE, false, &[]);
                },
            );
        });
    }
}

fn populate_server_editor(
    app: &AppWindow,
    server: Option<&config::ServerProfile>,
    assigned: usize,
) {
    let se = app.global::<Servers>();
    let s = server.cloned().unwrap_or_default();
    se.set_is_new(server.is_none());
    se.set_assigned_count(assigned as i32);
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
    ge.set_exe_index(if matches!(g.exe.as_str(), "spice.exe" | "spice") {
        1
    } else {
        0
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(segatools: bool) -> config::ServerProfile {
        config::ServerProfile {
            id: Uuid::new_v4(),
            segatools,
            url: "http://localhost:8080/".into(),
            pcbid: "1234".into(),
            ..Default::default()
        }
    }

    #[test]
    fn assigned_server_type_is_locked_until_the_last_game_moves() {
        for sega in [false, true] {
            let mut cfg = config::Config::default();
            let server = profile(sega);
            let id = server.id;
            cfg.library.servers.push(server);
            let game = config::GameEntry {
                server_id: Some(id),
                segatools: sega,
                ..Default::default()
            };
            cfg.library.games = vec![game.clone(), game];
            assert_eq!(assigned_count(&cfg, id), 2);
            assert!(validate_server_edit(&cfg, id, sega).is_ok());
            assert!(validate_server_edit(&cfg, id, !sega).is_err());
            cfg.library.games[0].server_id = None;
            assert!(validate_server_edit(&cfg, id, !sega).is_err());
            cfg.library.games[1].server_id = None;
            assert!(validate_server_edit(&cfg, id, !sega).is_ok());
            cfg.library.servers.clear();
            assert!(validate_server_edit(&cfg, id, sega).is_err());
        }
    }

    #[test]
    fn picker_requires_a_matching_profile_except_for_explicit_ini_use() {
        let mut cfg = config::Config::default();
        let sega = profile(true);
        let spice = profile(false);
        cfg.library.servers.push(sega.clone());
        assert!(server_id_at(&cfg, false, 0)
            .unwrap_err()
            .contains("Settings"));
        assert_eq!(server_id_at(&cfg, true, -1), Ok(None));
        assert!(server_id_at(&cfg, true, -2).is_err());
        assert!(server_id_at(&cfg, true, 1).is_err());
        cfg.library.servers.push(spice.clone());
        assert_eq!(server_id_at(&cfg, true, 0), Ok(Some(sega.id)));
        assert_eq!(server_id_at(&cfg, false, 0), Ok(Some(spice.id)));
        assert!(server_id_at(&cfg, false, -1).is_err());
        assert!(server_id_at(&cfg, false, 1).is_err());
        cfg.library.servers[0].keychip = "abc\ndef".into();
        cfg.library.servers[1].pcbid.clear();
        assert!(server_id_at(&cfg, true, 0).is_err());
        assert!(server_id_at(&cfg, false, 0).is_err());
        cfg.library.servers = vec![sega, spice];
        cfg.library.servers[0].url = "http:///".into();
        cfg.library.servers[1].url = "   ".into();
        assert!(server_id_at(&cfg, true, 0).is_err());
        assert!(server_id_at(&cfg, false, 0).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_spice_entry_can_switch_profiles_without_losing_arguments() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let editor = app.global::<GameEdit>();
        editor.set_name("Local".into());
        editor.set_kind(GameKind::Spice);
        editor.set_folder("/games/popn".into());
        editor.set_args("-scard".into());
        let mut cfg = config::Config::default();
        let server = profile(false);
        cfg.library.servers.push(server.clone());
        editor.set_server_index(-1);
        let local = build_game_entry_from_editor(&app, &cfg, None).unwrap();
        assert_eq!(local.server_id, None);
        editor.set_server_index(0);
        let remote = build_game_entry_from_editor(&app, &cfg, Some(local.id)).unwrap();
        assert_eq!(remote.server_id, Some(server.id));
        assert_eq!(remote.args, ["-scard"]);
        editor.set_server_index(-2);
        assert!(build_game_entry_from_editor(&app, &cfg, Some(local.id)).is_err());
    }

    #[test]
    fn generic_script_retains_tracking_on_edit_and_allows_clearing_it() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let entry = config::GameEntry {
            id: Uuid::new_v4(),
            name: "Game".into(),
            exe: "start.cmd".into(),
            generic: true,
            track_image: "Game.exe".into(),
            ..Default::default()
        };
        populate_game_editor(&app, Some(&entry), Image::default(), Image::default(), 0, 0);
        let editor = app.global::<GameEdit>();
        editor.set_name("Renamed game".into());
        let save = || {
            build_game_entry_from_editor(&app, &config::Config::default(), Some(entry.id)).unwrap()
        };
        assert_eq!(save().track_image, "Game.exe");
        editor.set_track("  Other.exe  ".into());
        assert_eq!(save().track_image, "Other.exe");
        editor.set_track("".into());
        assert!(save().track_image.is_empty());
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "marquee-editors-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A raw `MRG1` cache entry of `w`x`h` opaque pixels.
    fn entry(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"MRG1".to_vec();
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&[0u8; 8]);
        b.extend(std::iter::repeat_n(255u8, (w * h * 4) as usize));
        b
    }

    #[test]
    fn editor_art_prefers_a_cached_entry_then_decodes() {
        let dir = scratch("art");
        let src = dir.join("banner.png");
        image::RgbaImage::from_pixel(8, 4, image::Rgba([10, 20, 30, 255]))
            .save(&src)
            .unwrap();
        let src = src.to_string_lossy().into_owned();
        let missing = dir.join("missing.rgba");
        let torn = dir.join("torn.rgba");
        std::fs::write(&torn, b"MRG1").unwrap();
        let good = dir.join("good.rgba");
        std::fs::write(&good, entry(2, 1)).unwrap();

        // The first valid entry wins over decoding the source.
        let px = cached_or_decode([missing.clone(), torn.clone(), good], &src, 4).unwrap();
        assert_eq!((px.width(), px.height()), (2, 1));
        // No usable entry: decoded fresh, downscaled to the edge.
        let px = cached_or_decode([missing.clone(), torn], &src, 4).unwrap();
        assert_eq!((px.width(), px.height()), (4, 2));
        assert!(cached_or_decode([missing], "", 4).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
