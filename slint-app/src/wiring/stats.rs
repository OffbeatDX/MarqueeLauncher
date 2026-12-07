use crate::state::State;
use crate::{AppWindow, StatRow, Stats};
use slint::{ComponentHandle, ModelRc, VecModel};

pub(crate) use marquee_core::session::{humanize_duration as humanize, HEAT_WEEKS};
use std::rc::Rc;

pub(crate) fn install(app: &AppWindow, st: &State) {
    let app_weak = app.as_weak();
    let cfg = st.cfg.clone();
    app.on_open_stats(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let c = cfg.borrow();

        let total_games = c.library.games.len();
        let total_seconds: u64 = c.stats.games.values().map(|s| s.play_seconds).sum();
        let total_launches: u64 = c.stats.games.values().map(|s| s.launch_count as u64).sum();

        // (name, play_seconds, launch..., last_played)
        let entries: Vec<(&str, u64, u64)> = c
            .library
            .games
            .iter()
            .map(|g| {
                let s = c.stats_of(g.id);
                (g.name.as_str(), s.play_seconds, s.last_played)
            })
            .collect();

        let max_secs = entries.iter().map(|e| e.1).max().unwrap_or(0).max(1);
        let mut top: Vec<&(&str, u64, u64)> = entries.iter().filter(|e| e.1 > 0).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let top_rows: Vec<StatRow> = top
            .into_iter()
            .take(5)
            .map(|e| StatRow {
                name: e.0.into(),
                value: humanize(e.1).into(),
                frac: (e.1 as f32 / max_secs as f32).clamp(0.0, 1.0),
            })
            .collect();

        let mut recent: Vec<&(&str, u64, u64)> = entries.iter().filter(|e| e.2 > 0).collect();
        recent.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
        let recent_rows: Vec<StatRow> = recent
            .into_iter()
            .take(5)
            .map(|e| StatRow {
                name: e.0.into(),
                value: crate::clock::format_date(e.2).into(),
                frac: 0.0,
            })
            .collect();

        app.global::<Stats>()
            .set_total_games(total_games.to_string().into());
        app.global::<Stats>()
            .set_total_playtime(humanize(total_seconds).into());
        app.global::<Stats>()
            .set_total_launches(total_launches.to_string().into());
        app.global::<Stats>()
            .set_top(ModelRc::from(Rc::new(VecModel::from(top_rows))));
        app.global::<Stats>()
            .set_recent(ModelRc::from(Rc::new(VecModel::from(recent_rows))));
        app.global::<Stats>()
            .set_heat(ModelRc::from(Rc::new(VecModel::from(
                c.heat(None, HEAT_WEEKS),
            ))));
        app.global::<Stats>()
            .set_streak(c.streak().min(i32::MAX as u32) as i32);
        app.set_settings_open(false);
        app.set_controls_open(false);
        app.set_stats_open(true);
    });
}

#[cfg(test)]
mod tests {
    use super::humanize;

    #[test]
    fn humanize_buckets() {
        assert_eq!(humanize(0), "<1m");
        assert_eq!(humanize(59), "<1m");
        assert_eq!(humanize(60), "1m");
        assert_eq!(humanize(3599), "59m");
        assert_eq!(humanize(3600), "1h 0m");
        assert_eq!(humanize(3600 + 25 * 60), "1h 25m");
    }
}
