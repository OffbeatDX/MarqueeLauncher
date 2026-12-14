//! Attract mode UI driver: delegates state machine, idle clocks, display
//! keep-awake, and shuffle ordering to `marquee_core::attract`, and drives
//! the Slint `Attract` global and timer.

use crate::config::Config;
use crate::state::State;
use crate::ui_model::attract_blocked;
use crate::{AppWindow, Attract};
use marquee_core::attract::{
    advance, attract_due, next_shuffled, on_input, phase, set_state, system_idle, Phase,
    DRIFT_TAIL, TICK, WATCH,
};
pub(crate) use marquee_core::attract::{input_within, keep_display_awake};
use slint::{ComponentHandle, Model, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Move to `next` and show it: `Attract.on` drives the presentation, and
/// `Attract.swallow` makes the window hand every key, click and tap to
/// [`intercept`] instead of acting on it.
fn set_phase(app: &AppWindow, next: Phase, idle_after: Duration) {
    set_state(next, idle_after);
    let g = app.global::<Attract>();
    g.set_on(next == Phase::Showing);
    g.set_swallow(next != Phase::Off);
}

/// An input reached the launcher (a key, a click or tap in the main window,
/// a controller action). True when it must do nothing else: it ended attract
/// mode, or arrived while the library was still coming back.
pub(crate) fn intercept(app: &AppWindow) -> bool {
    let was = phase();
    let (next, swallow) = on_input(was, Instant::now());
    if next != was {
        set_phase(app, next, Duration::ZERO);
    }
    swallow
}

pub(crate) fn install(app: &AppWindow, st: &State) -> Rc<Timer> {
    let app_weak = app.as_weak();
    let cfg: Rc<RefCell<Config>> = st.cfg.clone();
    let view = st.view.clone();
    let last_step = Cell::new(Instant::now());
    let last_awake = Cell::new(Instant::now());
    let order = RefCell::new(Vec::<i32>::new());
    let pos = Cell::new(0usize);

    let timer = Rc::new(Timer::default());
    let timer_weak = Rc::downgrade(&timer);
    timer.start(TimerMode::Repeated, TICK, move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let (enabled, idle_after, step_every, shuffle) = {
            let c = cfg.borrow();
            (
                c.settings.attract,
                c.settings.attract_idle_secs.max(10),
                c.settings.attract_step_secs.max(2),
                c.settings.attract_shuffle,
            )
        };
        let idle_after = Duration::from_secs(idle_after as u64);
        let step_every = Duration::from_secs(step_every as u64);
        let n = view.model.row_count() as i32;
        let can_show = enabled
            && n > 0
            && !attract_blocked(&app)
            && !app.get_show_wizard()
            && !app.get_welcome();
        let due = can_show
            && attract_due(
                system_idle(),
                crate::gamepad::since_last_activity(),
                idle_after,
            );
        let was = phase();
        let now = Instant::now();
        let next = advance(was, can_show, due, now);
        if next == Phase::Showing && was != Phase::Showing {
            // Starting: show a game (not the add screen) for a full step
            // before moving on, its art drifting through the step and the
            // cross-fade into the next.
            if app.get_focused_index() >= n {
                app.set_focused_index(0);
            }
            app.global::<Attract>()
                .set_drift_time((step_every + DRIFT_TAIL).as_millis() as i64);
            last_step.set(now);
            set_state(was, idle_after);
        }
        if next != was {
            set_phase(&app, next, idle_after);
            // Quick while it shows, so input is noticed at once; slow again
            // once the library is back.
            if let Some(t) = timer_weak.upgrade() {
                t.set_interval(if next == Phase::Off { TICK } else { WATCH });
            }
        }
        if next != Phase::Showing {
            return;
        }
        // Keep the display on while it cycles. (Never while a game runs: that
        // blocks attract mode, and the game owns the display then.)
        if was != Phase::Showing || last_awake.get().elapsed() >= TICK {
            keep_display_awake();
            last_awake.set(now);
        }
        if n < 2 || last_step.get().elapsed() < step_every {
            return;
        }
        let i = app.get_focused_index();
        let to = if shuffle {
            let mut order = order.borrow_mut();
            let mut p = pos.get();
            let r = next_shuffled(&mut order, &mut p, n, i, crate::shuffle::time_seed());
            pos.set(p);
            r
        } else if i + 1 >= n {
            0
        } else {
            i + 1
        };
        app.set_focused_index(to);
        last_step.set(Instant::now());
    });
    timer
}
