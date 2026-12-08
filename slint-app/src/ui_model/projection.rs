use super::image::{load_image, BANNER_MAX_EDGE, COVER_MAX_EDGE};
use crate::config::{Config, GameEntry};
use crate::{AppWindow, Game, GameKind, Servers};
use slint::ComponentHandle;
use slint::{Color, Image, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;

pub(crate) type Rgb = (u8, u8, u8);

use crate::config::{THEME_DARK, THEME_LIGHT};
pub(crate) use marquee_core::library::{
    banner_path, known_series, monogram, resolved_series, series_info, SORT_NAMES,
};

pub(crate) const THEME_NAMES: &[&str] = &[THEME_DARK, THEME_LIGHT];

pub(crate) fn refresh_servers(app: &AppWindow, cfg: &Config, games_model: &Rc<VecModel<Game>>) {
    let server_names: Vec<SharedString> = cfg
        .library
        .servers
        .iter()
        .map(|s| s.name.as_str().into())
        .collect();
    let server_urls: Vec<SharedString> = cfg
        .library
        .servers
        .iter()
        .map(|s| s.url.as_str().into())
        .collect();
    let server_kinds: Vec<SharedString> = cfg
        .library
        .servers
        .iter()
        .map(|s| {
            if s.segatools {
                "segatools".into()
            } else {
                "spice2x".into()
            }
        })
        .collect();
    app.global::<Servers>()
        .set_names(ModelRc::from(Rc::new(VecModel::from(server_names))));
    app.global::<Servers>()
        .set_urls(ModelRc::from(Rc::new(VecModel::from(server_urls))));
    app.global::<Servers>()
        .set_kinds(ModelRc::from(Rc::new(VecModel::from(server_kinds))));
    let spice_names: Vec<SharedString> = cfg
        .library
        .servers
        .iter()
        .filter(|s| !s.segatools)
        .map(|s| s.name.as_str().into())
        .collect();
    let sega_names: Vec<SharedString> = cfg
        .library
        .servers
        .iter()
        .filter(|s| s.segatools)
        .map(|s| s.name.as_str().into())
        .collect();
    app.global::<Servers>()
        .set_names_spice(ModelRc::from(Rc::new(VecModel::from(spice_names))));
    app.global::<Servers>()
        .set_names_sega(ModelRc::from(Rc::new(VecModel::from(sega_names))));
    let health: Vec<i32> = vec![-1; cfg.library.servers.len()];
    app.global::<Servers>()
        .set_health(ModelRc::from(Rc::new(VecModel::from(health))));
    let ping: Vec<i32> = vec![0; cfg.library.servers.len()];
    app.global::<Servers>()
        .set_ping_ms(ModelRc::from(Rc::new(VecModel::from(ping))));

    for i in 0..games_model.row_count() {
        if let Some(mut g) = games_model.row_data(i) {
            let ge = cfg.library.games.get(i);
            let want = ge
                .and_then(|ge| cfg.server_of(ge.server_id))
                .map(|s| s.name.as_str())
                .unwrap_or("");
            let want_index = ge.map_or(-1, |ge| server_index(cfg, ge));
            if g.server != want || g.server_index != want_index {
                g.server = want.into();
                g.server_index = want_index;
                games_model.set_row_data(i, g);
            }
        }
    }
}

/// Where a game's server sits in `library.servers` (and so in the Servers
/// global's per-server lists), or -1 when it has none.
fn server_index(cfg: &Config, g: &GameEntry) -> i32 {
    g.server_id
        .and_then(|id| cfg.library.servers.iter().position(|s| s.id == id))
        .map_or(-1, |i| i as i32)
}

pub(crate) fn to_ui_game(cfg: &Config, g: &GameEntry, with_banner: bool) -> Game {
    let (cover, has_cover) = load_image(&g.icon_path, COVER_MAX_EDGE);
    let (banner, has_banner) = if with_banner {
        load_image(banner_path(g), BANNER_MAX_EDGE)
    } else {
        (Image::default(), false)
    };
    build_game(cfg, g, cover, has_cover, banner, has_banner)
}

/// How a saved game launches, in the same precedence `launch.rs` uses.
pub(crate) fn game_kind(g: &GameEntry) -> GameKind {
    if g.generic {
        GameKind::Generic
    } else if g.segatools {
        GameKind::Segatools
    } else if g.steam_appid > 0 {
        GameKind::Steam
    } else {
        GameKind::Spice
    }
}

pub(crate) fn to_ui_game_no_art(cfg: &Config, g: &GameEntry) -> Game {
    build_game(cfg, g, Image::default(), false, Image::default(), false)
}

fn build_game(
    cfg: &Config,
    g: &GameEntry,
    cover: Image,
    has_cover: bool,
    banner: Image,
    has_banner: bool,
) -> Game {
    let stats = cfg.stats_of(g.id);
    let server_name = cfg
        .server_of(g.server_id)
        .map(|s| s.name.as_str())
        .unwrap_or("");
    let (series, rgb) = resolved_series(g);
    Game {
        name: g.name.clone().into(),
        series: series.into(),
        letter: monogram(&g.name).into(),
        path: g.folder.clone().into(),
        exe: if g.steam_appid > 0 {
            format!("Steam · AppID {}", g.steam_appid).into()
        } else {
            g.exe.clone().into()
        },
        server: SharedString::from(server_name),
        server_index: server_index(cfg, g),
        tint_a: darken(rgb, 0.62),
        tint_b: darken(rgb, 0.30),
        cover,
        banner,
        has_cover,
        has_banner,
        kind: game_kind(g),
        play_count: stats.launch_count.min(i32::MAX as u32) as i32,
        last_played: stats.last_played.min(i32::MAX as u64) as i32,
        play_seconds: stats.play_seconds.min(i32::MAX as u64) as i32,
        last_session: stats.last_session.min(i32::MAX as u64) as i32,
        longest_session: stats.longest_session.min(i32::MAX as u64) as i32,
        last_played_date: crate::clock::format_date(stats.last_played).into(),
        favorite: g.favorite,
        selected: false,
    }
}

pub(crate) fn darken((r, g, b): Rgb, f: f32) -> Color {
    let s = |c: u8| (c as f32 * f).round().clamp(0.0, 255.0) as u8;
    Color::from_rgb_u8(s(r), s(g), s(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_kind_follows_launch_precedence() {
        let base = GameEntry::default();
        assert_eq!(game_kind(&base), GameKind::Spice);
        let steam = GameEntry {
            steam_appid: 570,
            ..GameEntry::default()
        };
        assert_eq!(game_kind(&steam), GameKind::Steam);
        let sega = GameEntry {
            segatools: true,
            ..steam.clone()
        };
        assert_eq!(game_kind(&sega), GameKind::Segatools);
        let generic = GameEntry {
            generic: true,
            ..sega.clone()
        };
        assert_eq!(game_kind(&generic), GameKind::Generic);
    }

    #[test]
    fn series_known_and_fallback() {
        assert_eq!(series_info("beatmania IIDX").0, "IIDX");
        assert_eq!(series_info("IIDX Infinitas (watame)").0, "IIDX");
        assert_eq!(series_info("SOUND VOLTEX").0, "SDVX");
        assert_eq!(series_info("Taiko Drum").0, "TAIKO");
        assert_eq!(series_info("Supercalifragilistic").0, "SUPERCALIF");
    }

    #[test]
    fn known_series_only_for_keyword_matches() {
        assert_eq!(
            known_series("IIDX32 CGDev").map(|(l, _)| l),
            Some("IIDX".into())
        );
        assert_eq!(
            known_series("chase chase jokers").map(|(l, _)| l),
            Some("CCJ".into())
        );
        assert!(known_series("Taiko Drum").is_none());
        assert!(known_series("Portal 2").is_none());
    }

    #[test]
    fn monogram_first_alnum() {
        assert_eq!(monogram("beatmania"), "B");
        assert_eq!(monogram("  3rd mix"), "3");
        assert_eq!(monogram("???"), "?");
    }
}
