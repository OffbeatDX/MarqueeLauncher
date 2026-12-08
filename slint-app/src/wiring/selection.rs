use crate::state::{mutate_library_and_stats, State};
use crate::ui_model::*;
use crate::{AppWindow, Selection, ToastKind};
use slint::{ComponentHandle, Model};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use uuid::Uuid;

/// How many names the remove dialog lists before "and N more".
const NAMES_SHOWN: usize = 6;

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State { cfg, view, .. } = st;
    // The games the open remove dialog is about, by id: the carousel can still
    // move behind it, so the focused game at confirm time may not be the one named.
    let pending: Rc<RefCell<Vec<Uuid>>> = Rc::default();

    {
        let app_weak = app.as_weak();
        view.on_selection(move |n| {
            if let Some(app) = app_weak.upgrade() {
                app.global::<Selection>().set_count(n as i32);
            }
        });
    }

    {
        let view = view.clone();
        app.global::<Selection>().on_toggle(move |d| {
            let Some(src) = view.source_index(d) else {
                return;
            };
            let on = view.games.row_data(src).is_some_and(|g| !g.selected);
            view.set_selected(src, on);
            view.anchor.set(d);
        });
    }

    {
        let app_weak = app.as_weak();
        let view = view.clone();
        app.global::<Selection>().on_extend(move |d, additive| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let n = view.model.row_count() as i32;
            if d < 0 || d >= n {
                return;
            }
            // Like a file list: the run starts at the last tile clicked, or the
            // focused one; Shift alone replaces the picks, Ctrl+Shift adds to them.
            let a = match view.anchor.get() {
                a if (0..n).contains(&a) => a,
                _ => app.get_focused_index().clamp(0, n - 1),
            };
            if !additive {
                view.clear_selection();
            }
            for i in a.min(d)..=a.max(d) {
                if let Some(src) = view.source_index(i) {
                    view.set_selected(src, true);
                }
            }
            view.anchor.set(a);
        });
    }

    {
        let view = view.clone();
        app.global::<Selection>().on_clear(move || {
            view.clear_selection();
            view.anchor.set(-1);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        let pending = pending.clone();
        app.global::<Selection>().on_request_remove(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let mut targets = view.selected_sources();
            if targets.is_empty() {
                targets.extend(focused_game_index(&app, &view));
            }
            let c = cfg.borrow();
            let games: Vec<_> = targets
                .iter()
                .filter_map(|&i| c.library.games.get(i))
                .collect();
            if games.is_empty() {
                return;
            }
            let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
            *pending.borrow_mut() = games.iter().map(|g| g.id).collect();
            let sel = app.global::<Selection>();
            sel.set_confirm_focus(0);
            sel.set_remove_count(games.len() as i32);
            sel.set_remove_names(name_list(&names).into());
            sel.set_confirm_open(true);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.global::<Selection>().on_confirm_remove(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            app.global::<Selection>().set_confirm_open(false);
            let ids: HashSet<Uuid> = pending.take().into_iter().collect();
            if ids.is_empty() {
                return;
            }
            // Keep focus on the same game when it survives.
            let focused_id = focused_game_index(&app, &view)
                .and_then(|i| cfg.borrow().library.games.get(i).map(|g| g.id))
                .filter(|id| !ids.contains(id));
            // Source rows line up with library.games, so drop them by the same
            // indices, back to front.
            let doomed: Vec<usize> = cfg
                .borrow()
                .library
                .games
                .iter()
                .enumerate()
                .filter(|(_, g)| ids.contains(&g.id))
                .map(|(i, _)| i)
                .collect();
            finish_save(
                Some(&app),
                "library",
                mutate_library_and_stats(&cfg, |c| {
                    c.library.games.retain(|g| !ids.contains(&g.id));
                    for id in &ids {
                        c.stats.games.remove(id);
                    }
                }),
            );
            for &i in doomed.iter().rev() {
                if i < view.games.row_count() {
                    view.games.remove(i);
                }
            }
            view.rebuild();
            rebuild_chips(&app, &view, &cfg.borrow());

            let n = view.model.row_count() as i32;
            let survivor = focused_id
                .and_then(|id| cfg.borrow().library.games.iter().position(|g| g.id == id))
                .and_then(|src| view.display_of(src));
            let at = survivor.unwrap_or_else(|| app.get_focused_index().min(n - 1).max(0));
            app.set_focused_index(at);
            app.invoke_focus_changed();
            crate::wiring::hero::invalidate_and_refresh(&app);

            let removed = doomed.len();
            toast(
                &app,
                ToastKind::Success,
                if removed == 1 {
                    "Removed 1 game".to_string()
                } else {
                    format!("Removed {removed} games")
                },
            );
        });
    }
}

/// The remove dialog's list: one name per line, the overflow summed up.
fn name_list(names: &[&str]) -> String {
    let mut lines: Vec<String> = names
        .iter()
        .take(NAMES_SHOWN)
        .map(|n| format!("• {n}"))
        .collect();
    if names.len() > NAMES_SHOWN {
        lines.push(format!("and {} more", names.len() - NAMES_SHOWN));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_list_lists_a_few_then_counts_the_rest() {
        assert_eq!(name_list(&["A"]), "• A");
        assert_eq!(name_list(&["A", "B"]), "• A\n• B");
        let many = ["1", "2", "3", "4", "5", "6", "7", "8"];
        assert_eq!(name_list(&many), "• 1\n• 2\n• 3\n• 4\n• 5\n• 6\nand 2 more");
        assert_eq!(name_list(&many[..6]).lines().count(), 6);
    }
}
