//! Quick-bind: a new controller does nothing until it's bound, and a cabinet
//! may have no keyboard to open the Controls panel with. So when a connected
//! controller has no profile, a dialog asks for its essential buttons one at
//! a time (left, right, launch, back), then optionally up and down, using the
//! same capture the Controls panel uses. The first-run wizard's controller
//! step runs the same flow.
//!
//! The pad being bound can't navigate yet, so the dialog drives itself: each
//! capture moves to the next step, a press of the button just bound to Back
//! skips the optional steps, and a press already used earlier in the flow is
//! refused. Keyboard, mouse and touch can dismiss it ("Not now", or "Ignore"
//! to stop asking about that controller).
//!
//! Turntable or stick: a browse-left bound to an axis is read either as a
//! position (a stick: pushed past the deadzone is a held direction) or as
//! motion (a turntable or knob: every bit of travel is a step), and the two
//! look alike while being captured. So when browse-left lands on an axis, the
//! flow asks once, right after Back is bound, whether that control spins
//! freely: Launch's input answers yes, Back's no (or the dialog's buttons).
//! The answer sets the profile's `relative_axis`. A button bind for
//! browse-left asks nothing and leaves the profile as it was.
//!
//! Waiting its turn: the dialog takes the screen and the input, and a launch
//! being prepared gives up when a dialog opens over it. So an automatic offer
//! that arrives while the launcher is busy (a launch, a spice2x update, a
//! game, another dialog) is held back: one retry timer looks again until the
//! launcher has stayed idle, then offers whatever is still connected and
//! unbound. The wizard's button starts the flow directly, as before.

use super::persist::persist_settings;
use crate::config;
use crate::state::State;
use crate::ui_model::*;
use crate::{AppWindow, BindRow, QuickBind, ToastKind};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use marquee_core::quickbind::{
    answer, asks, axis_name, bound, judge, spin_axis, Flow, Outcome, ESSENTIAL, STEPS,
};

/// How often a held-back offer looks again.
const RETRY: Duration = Duration::from_millis(500);
/// The pace once the launcher has stayed busy past `QUICK_LOOKS`: a game can
/// run for hours, and nothing is waiting on a quick answer while it does.
const RETRY_SLOW: Duration = Duration::from_secs(2);
const QUICK_LOOKS: u32 = 20;
/// Idle looks in a row before a held-back offer opens. An update handing over
/// to the launch, or the launch to the game, is never taken for idle.
const SETTLE: u32 = 2;

#[derive(Default)]
struct Ctx {
    flow: Option<Flow>,
    /// Controllers dismissed with "Not now" this session.
    dismissed: HashSet<String>,
    /// An automatic offer waiting for the launcher to be idle.
    deferred: Deferred,
}

/// An automatic offer held back because the launcher was busy. It names no
/// controller: what is connected and unbound is read again at every look, so
/// one that was unplugged, bound or ignored meanwhile is never offered.
#[derive(Debug, Default, PartialEq)]
struct Deferred {
    /// An offer is held back, and the one retry timer is scheduled.
    waiting: bool,
    /// Held since the last look: the controller that just connected may not
    /// be in the input thread's list yet, so one look may find nothing.
    fresh: bool,
    /// Looks so far that didn't find an idle launcher.
    busy_looks: u32,
    /// Idle looks in a row.
    calm: u32,
}

/// What a look at a held-back offer decides.
#[derive(Debug, PartialEq)]
enum Look {
    /// Not idle for long enough yet: look again after this long.
    Wait(Duration),
    /// Idle for long enough: offer now. The retry timer ends.
    Offer,
    /// Nothing left to offer. The retry timer ends.
    Drop,
}

impl Deferred {
    /// Hold an offer back. True when the retry timer has to be started: it
    /// is already scheduled when an earlier offer is still waiting.
    fn hold(&mut self) -> bool {
        self.fresh = true;
        !std::mem::replace(&mut self.waiting, true)
    }

    /// One look by the retry timer: `busy` is whether the launcher is, and
    /// `eligible` whether a connected controller still wants the offer.
    fn look(&mut self, busy: bool, eligible: bool) -> Look {
        let fresh = std::mem::take(&mut self.fresh);
        if !self.waiting || !(eligible || fresh) {
            *self = Self::default();
            return Look::Drop;
        }
        if busy || !eligible {
            self.calm = 0;
            self.busy_looks = self.busy_looks.saturating_add(1);
            return Look::Wait(if self.busy_looks > QUICK_LOOKS {
                RETRY_SLOW
            } else {
                RETRY
            });
        }
        self.calm += 1;
        if self.calm < SETTLE {
            return Look::Wait(RETRY);
        }
        *self = Self::default();
        Look::Offer
    }
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let ctx: Rc<RefCell<Ctx>> = Rc::default();
    let qb = app.global::<QuickBind>();

    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_check(move |id, name| {
            if let Some(app) = app_weak.upgrade() {
                offer(&app, &st, &ctx, Some((id.to_string(), name.to_string())));
            }
        });
    }
    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_start(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            // The wizard's button: the detected controller, bound or not.
            let devices = connected(&st);
            let pick = {
                let c = st.cfg.borrow();
                devices
                    .iter()
                    .find(|(id, _)| !config::pad_exists(&c, id))
                    .or(devices.first())
                    .cloned()
            };
            if let Some((id, name)) = pick {
                begin(&app, &st, &ctx, id, name);
            }
        });
    }
    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_poll(move || {
            if let Some(app) = app_weak.upgrade() {
                poll(&app, &st, &ctx);
            }
        });
    }
    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_skip(move || {
            if let Some(app) = app_weak.upgrade() {
                finish(&app, &st, &ctx);
            }
        });
    }
    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_answer(move |spins| {
            if let Some(app) = app_weak.upgrade() {
                if asking(&ctx) {
                    set_spins(&app, &st, &ctx, spins);
                }
            }
        });
    }
    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_dismiss(move || {
            if let Some(app) = app_weak.upgrade() {
                stop(&app, &st, &ctx, false);
            }
        });
    }
    {
        let (app_weak, st, ctx) = (app.as_weak(), st.clone(), ctx.clone());
        qb.on_ignore(move || {
            if let Some(app) = app_weak.upgrade() {
                stop(&app, &st, &ctx, true);
            }
        });
    }

    // Controllers already plugged in at startup raise no connect event: look
    // once the splash has cleared.
    schedule_startup_check(app.as_weak());
}

fn schedule_startup_check(app_weak: slint::Weak<AppWindow>) {
    slint::Timer::single_shot(Duration::from_millis(1500), move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        if app.get_warming() {
            schedule_startup_check(app_weak);
        } else {
            app.global::<QuickBind>().invoke_check("".into(), "".into());
        }
    });
}

/// The connected controllers, (id, name), from the input thread.
fn connected(st: &State) -> Vec<(String, String)> {
    st.gp_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .connected
        .clone()
}

/// A launch is on its way, or a game has the screen: being prepared, running
/// (or its spice2x config window open), or crashed and about to be relaunched.
fn launching(app: &AppWindow, st: &State) -> bool {
    // One lock at a time, each released before the next.
    let session = st
        .pid_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    let relaunch = st
        .relaunch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pending
        .is_some();
    app.get_running() || app.get_preparing() || super::launch::preparing() || session || relaunch
}

/// Not a moment to open the dialog: something else has the screen or the
/// input, or is about to. Opening it over a launch being prepared (or the
/// update before one) would cancel that launch.
fn busy(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>) -> bool {
    let controls = app.global::<crate::Controls>();
    let prefs = app.global::<crate::Prefs>();
    let capturing =
        !controls.get_capturing_kb().is_empty() || !controls.get_pad_capturing_action().is_empty();
    let binding = ctx.borrow().flow.is_some();
    binding
        || app.get_warming()
        || launching(app, st)
        || prefs.get_spice_updating()
        || overlay_open(app)
        || app.global::<crate::Recap>().get_shown()
        || app.global::<crate::Selection>().get_confirm_open()
        || app.global::<crate::Nav>().get_popup_count() > 0
        || capturing
}

/// The first of `candidates` to offer the flow to: no profile yet, not
/// ignored, and not dismissed this session.
fn pick(
    st: &State,
    ctx: &Rc<RefCell<Ctx>>,
    candidates: Vec<(String, String)>,
) -> Option<(String, String)> {
    let c = st.cfg.borrow();
    let cx = ctx.borrow();
    candidates.into_iter().find(|(id, _)| {
        !config::pad_exists(&c, id)
            && !c.settings.ignored_pads.iter().any(|i| i == id)
            && !cx.dismissed.contains(id)
    })
}

/// Offer the flow for a connected controller with no profile: `hint` is one
/// that just connected (it may not be in the input thread's list yet). While
/// the launcher is busy the offer is held back instead (see `Deferred`).
fn offer(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>, hint: Option<(String, String)>) {
    let mut candidates = connected(st);
    if let Some(h) = hint.filter(|(id, _)| !id.is_empty()) {
        candidates.insert(0, h);
    }
    // Nothing to offer (the usual case: a known controller reconnecting)
    // holds nothing back and starts no timer.
    let Some((id, name)) = pick(st, ctx, candidates) else {
        return;
    };
    // An offer already waiting has the turn: this one joins it.
    let waiting = ctx.borrow().deferred.waiting;
    if waiting || busy(app, st, ctx) {
        if ctx.borrow_mut().deferred.hold() {
            schedule_look(app.as_weak(), st.clone(), ctx.clone(), RETRY);
        }
        return;
    }
    begin(app, st, ctx, id, name);
}

/// The retry timer of a held-back offer: one look after `delay`, which either
/// schedules the next or ends the chain. `Deferred::hold` starts it, and only
/// while none is scheduled, so there is never more than one.
fn schedule_look(
    app_weak: slint::Weak<AppWindow>,
    st: State,
    ctx: Rc<RefCell<Ctx>>,
    delay: Duration,
) {
    slint::Timer::single_shot(delay, move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let is_busy = busy(&app, &st, &ctx);
        let eligible = pick(&st, &ctx, connected(&st)).is_some();
        let next = ctx.borrow_mut().deferred.look(is_busy, eligible);
        match next {
            Look::Wait(delay) => schedule_look(app_weak, st, ctx, delay),
            Look::Offer => offer(&app, &st, &ctx, None),
            Look::Drop => {}
        }
    });
}

fn begin(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>, id: String, name: String) {
    let added = !config::pad_exists(&st.cfg.borrow(), &id);
    if added {
        persist_settings(Some(app), &st.cfg, |c| config::add_pad(c, &id, &name));
    }
    let display = config::pad_name(&st.cfg.borrow(), &id).unwrap_or_else(|| name.clone());
    ctx.borrow_mut().flow = Some(Flow {
        id,
        name: display,
        added,
        step: 0,
        got: Vec::new(),
        spins: None,
    });
    capture(st, ctx);
    show(app, ctx, "");
}

/// Ask the input thread for the next press on the flow's controller.
fn capture(st: &State, ctx: &Rc<RefCell<Ctx>>) {
    let Some(id) = ctx.borrow().flow.as_ref().map(|f| f.id.clone()) else {
        return;
    };
    let mut s = st
        .gp_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    s.captured = None;
    s.capture = Some(id);
}

fn poll(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>) {
    // The wizard's controller step shows what's plugged in.
    let devices = connected(st);
    {
        let c = st.cfg.borrow();
        let unbound = devices.iter().find(|(id, _)| !config::pad_exists(&c, id));
        let shown = unbound.or(devices.first());
        let qb = app.global::<QuickBind>();
        qb.set_detected_name(
            shown
                .map(|(id, n)| config::pad_name(&c, id).unwrap_or_else(|| n.clone()))
                .unwrap_or_default()
                .into(),
        );
        qb.set_detected_bound(shown.is_some() && unbound.is_none());
    }

    if ctx.borrow().flow.is_none() {
        return;
    }
    let input = {
        let mut s = st
            .gp_shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.captured.take()
    };
    let Some(input) = input else {
        return;
    };
    if asking(ctx) {
        let reply = {
            let cx = ctx.borrow();
            let Some(f) = cx.flow.as_ref() else {
                return;
            };
            answer(&f.got, &input)
        };
        match reply {
            Some(spins) => set_spins(app, st, ctx, spins),
            None => {
                capture(st, ctx);
                show(app, ctx, "Press Launch for yes, or Back for no");
            }
        }
        return;
    }
    let outcome = {
        let cx = ctx.borrow();
        let Some(f) = cx.flow.as_ref() else {
            return;
        };
        judge(&f.got, f.step, &input)
    };
    match outcome {
        Outcome::Taken(label) => {
            capture(st, ctx);
            show(app, ctx, &format!("Already bound to {label} — try another"));
        }
        Outcome::Finish => finish(app, st, ctx),
        Outcome::Bind => {
            let (id, action, done) = {
                let mut cx = ctx.borrow_mut();
                let Some(f) = cx.flow.as_mut() else {
                    return;
                };
                f.got.push((f.step, input.clone()));
                let action = STEPS[f.step].0;
                f.step += 1;
                (f.id.clone(), action, f.step >= STEPS.len())
            };
            persist_settings(Some(app), &st.cfg, |c| {
                config::set_pad_binding(c, &id, action, &input)
            });
            if done {
                finish(app, st, ctx);
            } else {
                capture(st, ctx);
                show(app, ctx, "");
            }
        }
    }
}

fn asking(ctx: &Rc<RefCell<Ctx>>) -> bool {
    ctx.borrow()
        .flow
        .as_ref()
        .is_some_and(|f| asks(&f.got, f.step, f.spins))
}

/// The question's answer: read the browse-left axis as motion (`spins`) or as
/// a position, then go on to the optional steps.
fn set_spins(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>, spins: bool) {
    let id = {
        let mut cx = ctx.borrow_mut();
        let Some(f) = cx.flow.as_mut() else {
            return;
        };
        f.spins = Some(spins);
        f.id.clone()
    };
    persist_settings(Some(app), &st.cfg, |c| {
        config::set_pad_relative(c, &id, spins)
    });
    capture(st, ctx);
    show(app, ctx, "");
}

/// Project the flow into the dialog.
fn show(app: &AppWindow, ctx: &Rc<RefCell<Ctx>>, error: &str) {
    let qb = app.global::<QuickBind>();
    let cx = ctx.borrow();
    let Some(f) = cx.flow.as_ref() else {
        qb.set_open(false);
        return;
    };
    let (_, label, optional) = STEPS[f.step.min(STEPS.len() - 1)];
    let question = asks(&f.got, f.step, f.spins);
    qb.set_pad_name(f.name.as_str().into());
    qb.set_step(f.step as i32);
    qb.set_essential(ESSENTIAL as i32);
    qb.set_total(STEPS.len() as i32);
    qb.set_question(question);
    if question {
        let axis = axis_name(spin_axis(&f.got).unwrap_or_default());
        let key = |action| pretty_pad(bound(&f.got, action).unwrap_or_default());
        qb.set_prompt("Does it spin freely?".into());
        qb.set_detail(
            format!(
                "Does {axis} spin freely (turntable or knob)? Press {} for yes, \
                 or {} for a stick/lever that springs back.",
                key("launch"),
                key("back"),
            )
            .into(),
        );
        qb.set_optional(false);
    } else {
        qb.set_prompt(label.into());
        qb.set_detail("".into());
        qb.set_optional(optional);
    }
    qb.set_error(error.into());
    let rows: Vec<BindRow> = f
        .got
        .iter()
        .map(|(s, input)| BindRow {
            action: STEPS[*s].0.into(),
            label: STEPS[*s].1.into(),
            pretty: pretty_pad(input).into(),
            bound: true,
        })
        .collect();
    qb.set_done(ModelRc::from(Rc::new(VecModel::from(rows))));
    qb.set_open(true);
}

fn end_capture(st: &State) {
    let mut s = st
        .gp_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    s.capture = None;
    s.captured = None;
    s.reprime = true;
}

/// All steps done, or the optional ones skipped: the controller is ready.
fn finish(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>) {
    end_capture(st);
    let Some(f) = ctx.borrow_mut().flow.take() else {
        return;
    };
    app.global::<QuickBind>().set_open(false);
    rebuild_pad_profiles(app, &st.cfg.borrow(), &st.gp_shared);
    let note = if f.got.len() >= ESSENTIAL {
        format!("{} is ready — customize more in Controls", f.name)
    } else {
        format!("{} saved — finish binding in Controls", f.name)
    };
    toast(app, ToastKind::Success, note);
}

/// "Not now" (`ignore` false) or "Ignore this controller".
fn stop(app: &AppWindow, st: &State, ctx: &Rc<RefCell<Ctx>>, ignore: bool) {
    end_capture(st);
    let Some(f) = ctx.borrow_mut().flow.take() else {
        app.global::<QuickBind>().set_open(false);
        return;
    };
    app.global::<QuickBind>().set_open(false);
    ctx.borrow_mut().dismissed.insert(f.id.clone());
    persist_settings(Some(app), &st.cfg, |c| {
        // Nothing bound: drop the empty profile, so the controller is
        // offered again next time (unless it's ignored).
        if f.added && f.got.is_empty() {
            config::remove_pad(c, &f.id);
        }
        if ignore && !c.settings.ignored_pads.contains(&f.id) {
            c.settings.ignored_pads.push(f.id.clone());
        }
    });
    rebuild_pad_profiles(app, &st.cfg.borrow(), &st.gp_shared);
    if ignore {
        toast(
            app,
            ToastKind::Info,
            format!("Ignoring {} — you can still add it in Controls", f.name),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_start_with_the_essentials() {
        assert_eq!(
            STEPS[..ESSENTIAL].iter().map(|s| s.0).collect::<Vec<_>>(),
            config::ESSENTIAL_PAD_ACTIONS
        );
        let essential: Vec<&str> = STEPS[..ESSENTIAL].iter().map(|s| s.0).collect();
        assert_eq!(essential, ["nav-left", "nav-right", "launch", "back"]);
        assert!(STEPS[..ESSENTIAL].iter().all(|s| !s.2));
        assert!(STEPS[ESSENTIAL..].iter().all(|s| s.2));
        for (action, _, _) in STEPS {
            assert!(
                config::ACTIONS.iter().any(|a| a.id == *action),
                "{action} isn't an action"
            );
        }
    }

    #[test]
    fn a_press_already_used_is_refused() {
        let got = vec![(0, "b1".to_string())];
        assert_eq!(judge(&got, 1, "b2"), Outcome::Bind);
        assert_eq!(judge(&got, 1, "b1"), Outcome::Taken("Browse left"));
    }

    fn flow(binds: &[&str]) -> Vec<(usize, String)> {
        binds
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.to_string()))
            .collect()
    }

    #[test]
    fn an_axis_on_browse_left_asks_whether_it_spins() {
        // A turntable or a stick: asked once the essentials are bound.
        let got = flow(&["a0-", "a0+", "b0", "b1"]);
        assert_eq!(spin_axis(&got), Some("a0-"));
        assert!(!asks(&got[..3], 3, None), "not before Back is bound");
        assert!(asks(&got, ESSENTIAL, None));
        assert!(!asks(&got, ESSENTIAL, Some(true)), "asked only once");
        assert!(!asks(&got, ESSENTIAL, Some(false)));
        assert_eq!(axis_name("a0-"), "Axis 0");
        assert_eq!(axis_name("a12+"), "Axis 12");
        // Buttons (a dpad, arcade buttons) ask nothing.
        let buttons = flow(&["b4", "b5", "b0", "b1"]);
        assert_eq!(spin_axis(&buttons), None);
        assert!(!asks(&buttons, ESSENTIAL, None));
        // Only browse-left decides: an axis elsewhere doesn't matter.
        let mixed = flow(&["b4", "a0+", "b0", "b1"]);
        assert!(!asks(&mixed, ESSENTIAL, None));
    }

    #[test]
    fn launch_answers_yes_and_back_no() {
        let got = flow(&["a0-", "a0+", "b0", "b1"]);
        assert_eq!(answer(&got, "b0"), Some(true));
        assert_eq!(answer(&got, "b1"), Some(false));
        // Anything else (the turntable itself, another button) isn't an answer.
        assert_eq!(answer(&got, "a0+"), None);
        assert_eq!(answer(&got, "b7"), None);
    }

    #[test]
    fn back_skips_only_the_optional_steps() {
        let got: Vec<(usize, String)> = ["a0-", "a0+", "b0", "b1"]
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.to_string()))
            .collect();
        // Back again on "up": done.
        assert_eq!(judge(&got, 4, "b1"), Outcome::Finish);
        assert_eq!(judge(&got, 4, "b2"), Outcome::Bind);
        // Launch again on "up": refused, not a skip.
        assert_eq!(judge(&got, 4, "b0"), Outcome::Taken("Launch / select"));
        // On a required step, Back's button is just taken.
        let early = vec![(3, "b1".to_string())];
        assert_eq!(judge(&early, 2, "b1"), Outcome::Taken("Back / close"));
        assert_eq!(judge(&got, STEPS.len(), "b9"), Outcome::Finish);
    }

    #[test]
    fn a_held_back_offer_waits_for_a_settled_idle_launcher() {
        let mut d = Deferred::default();
        assert!(d.hold(), "the first offer held back starts the timer");
        assert!(!d.hold(), "a second one joins it: still one timer");
        // The launch is prepared, then the game runs.
        assert_eq!(d.look(true, true), Look::Wait(RETRY));
        assert_eq!(d.look(true, true), Look::Wait(RETRY));
        // A gap between an update and the launch it hands over to isn't
        // idle: the count starts again.
        for _ in 1..SETTLE {
            assert_eq!(d.look(false, true), Look::Wait(RETRY));
        }
        assert_eq!(d.look(true, true), Look::Wait(RETRY));
        for _ in 1..SETTLE {
            assert_eq!(d.look(false, true), Look::Wait(RETRY));
        }
        assert_eq!(d.look(false, true), Look::Offer);
        // Offered once: nothing is left waiting, and a later one starts over.
        assert_eq!(d, Deferred::default());
        assert_eq!(d.look(false, true), Look::Drop);
        assert!(d.hold());
    }

    #[test]
    fn a_held_back_offer_ends_when_nothing_is_left_to_offer() {
        // Unplugged (or bound in Controls, or ignored) while the game ran.
        let mut d = Deferred::default();
        d.hold();
        assert_eq!(d.look(true, true), Look::Wait(RETRY));
        assert_eq!(d.look(true, false), Look::Drop);
        assert_eq!(d, Deferred::default());
        // Just connected and not in the input thread's list yet: one look
        // may find nothing, and offers nothing even on an idle launcher.
        assert!(d.hold());
        assert_eq!(d.look(false, false), Look::Wait(RETRY));
        assert_eq!(d.look(false, false), Look::Drop);
        assert!(d.hold());
        assert_eq!(d.look(false, false), Look::Wait(RETRY));
        for _ in 1..SETTLE {
            assert_eq!(d.look(false, true), Look::Wait(RETRY));
        }
        assert_eq!(d.look(false, true), Look::Offer);
    }

    #[test]
    fn a_long_wait_looks_less_often() {
        let mut d = Deferred::default();
        d.hold();
        for _ in 0..QUICK_LOOKS {
            assert_eq!(d.look(true, true), Look::Wait(RETRY));
        }
        assert_eq!(d.look(true, true), Look::Wait(RETRY_SLOW));
        assert_eq!(d.look(true, true), Look::Wait(RETRY_SLOW));
        // The game ends: settling is at the quick pace again.
        for _ in 1..SETTLE {
            assert_eq!(d.look(false, true), Look::Wait(RETRY));
        }
        assert_eq!(d.look(false, true), Look::Offer);
    }

    /// An idle launcher with one connected controller that has no profile.
    fn unbound_pad() -> (AppWindow, State, Rc<RefCell<Ctx>>) {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        app.set_warming(false);
        let st = State::with_volume(
            config::Config::default(),
            marquee_asio_shared::SharedSettings::inert(),
            None,
        );
        st.gp_shared.lock().unwrap().connected = vec![("pad-1".into(), "Pad".into())];
        (app, st, Rc::default())
    }

    #[test]
    fn a_launch_an_update_and_a_game_are_not_idle() {
        let (app, st, ctx) = unbound_pad();
        assert!(!busy(&app, &st, &ctx));

        app.set_preparing(true);
        assert!(busy(&app, &st, &ctx));
        app.set_preparing(false);

        let prefs = app.global::<crate::Prefs>();
        prefs.set_spice_updating(true);
        assert!(busy(&app, &st, &ctx));
        prefs.set_spice_updating(false);

        app.set_running(true);
        assert!(busy(&app, &st, &ctx));
        app.set_running(false);

        // A crashed game waiting out its relaunch delay.
        st.relaunch.lock().unwrap().pending = Some(uuid::Uuid::new_v4());
        assert!(busy(&app, &st, &ctx));
        *st.relaunch.lock().unwrap() = Default::default();

        app.global::<crate::Recap>().set_shown(true);
        assert!(busy(&app, &st, &ctx));
        app.global::<crate::Recap>().set_shown(false);

        assert!(!busy(&app, &st, &ctx));
    }

    #[test]
    fn a_controller_connecting_during_a_launch_is_held_back() {
        use i_slint_backend_testing::mock_elapsed_time;
        let (app, st, ctx) = unbound_pad();
        let qb = app.global::<QuickBind>();
        let tick = RETRY + Duration::from_millis(50);
        let held = |ctx: &Rc<RefCell<Ctx>>| ctx.borrow().deferred.waiting;

        app.set_preparing(true);
        offer(&app, &st, &ctx, Some(("pad-1".into(), "Pad".into())));
        // The same controller reported again: nothing more is started.
        offer(&app, &st, &ctx, None);
        assert!(!qb.get_open());
        assert!(held(&ctx));

        // Prepared, and straight into the game: still held.
        for _ in 0..3 {
            mock_elapsed_time(tick);
        }
        app.set_running(true);
        app.set_preparing(false);
        for _ in 0..3 {
            mock_elapsed_time(tick);
        }
        assert!(!qb.get_open());
        assert!(ctx.borrow().flow.is_none());
        assert!(held(&ctx));

        // Unplugged while the game runs: the wait ends and its timer with it.
        st.gp_shared.lock().unwrap().connected.clear();
        mock_elapsed_time(tick);
        assert_eq!(ctx.borrow().deferred, Deferred::default());
        mock_elapsed_time(tick);
        assert!(!qb.get_open());
        assert!(!config::pad_exists(&st.cfg.borrow(), "pad-1"));
    }

    #[test]
    fn a_known_controller_holds_nothing_back() {
        let (app, st, ctx) = unbound_pad();
        // Dismissed this session, and nothing connected: no offer, no timer.
        ctx.borrow_mut().dismissed.insert("pad-1".into());
        app.set_preparing(true);
        offer(&app, &st, &ctx, Some(("pad-1".into(), "Pad".into())));
        st.gp_shared.lock().unwrap().connected.clear();
        offer(&app, &st, &ctx, None);
        assert_eq!(ctx.borrow().deferred, Deferred::default());
        assert!(!app.global::<QuickBind>().get_open());
    }
}
