//! Pure multi-touch contact classification and pinch-to-zoom state machine
//! for the second-screen marquee window.

pub const MAIN_WINDOW_TITLE: &str = "Marquee Launcher";
pub const GRID_WINDOW_TITLE: &str = "Marquee Launcher — Quick Launch";

/// Extra touch contacts tracked alongside the primary pointer contact.
pub const MT_SLOTS: usize = 3;

/// Bounds for a live pinch gesture relative to the initial two-finger span.
pub const PINCH_MIN_FACTOR: f32 = 0.3;
pub const PINCH_MAX_FACTOR: f32 = 3.0;

#[derive(Clone, Copy, Debug)]
struct PinchState {
    initial_span: f32,
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    (dx * dx + dy * dy).sqrt()
}

/// UI action decoded from one contact event without holding any mutex.
#[derive(Clone, Debug, PartialEq)]
pub enum TouchAct {
    Down(f32, f32),
    Move(f32, f32),
    Up(f32, f32),
    /// `(slot, still_down, x, y)` in logical pixels.
    Slot(usize, bool, f32, f32),
    /// A pinch just began: abort the primary's press so a zoom doesn't launch a tile.
    PinchStart,
    /// Live pinch factor while two fingers move.
    PinchScale(f32),
    /// Pinch ended; commit this multiplier into the persisted tile scale.
    PinchEnd(f32),
}

#[derive(Default)]
pub struct TouchState {
    primary: Option<u32>,
    primary_pos: Option<(f32, f32)>,
    slots: [Option<u32>; MT_SLOTS],
    slot_pos: [Option<(f32, f32)>; MT_SLOTS],
    pinch: Option<PinchState>,
    pinch_scale: f32,
}

impl TouchState {
    pub fn classify(&mut self, id: u32, down: bool, up: bool, x: f32, y: f32) -> Option<TouchAct> {
        if down {
            if self.primary.is_none() {
                self.primary = Some(id);
                self.primary_pos = Some((x, y));
                return Some(TouchAct::Down(x, y));
            }
            let s = self.slots.iter().position(Option::is_none)?;
            self.slots[s] = Some(id);
            self.slot_pos[s] = Some((x, y));
            return Some(TouchAct::Slot(s, true, x, y));
        }
        if up {
            if self.primary == Some(id) {
                self.primary = None;
                self.primary_pos = None;
                return Some(TouchAct::Up(x, y));
            }
            let s = self.slots.iter().position(|s| *s == Some(id))?;
            self.slots[s] = None;
            self.slot_pos[s] = None;
            return Some(TouchAct::Slot(s, false, x, y));
        }
        if self.primary == Some(id) {
            self.primary_pos = Some((x, y));
            if self.pinch.is_some() {
                return None;
            }
            return Some(TouchAct::Move(x, y));
        }
        let s = self.slots.iter().position(|s| *s == Some(id))?;
        self.slot_pos[s] = Some((x, y));
        Some(TouchAct::Slot(s, true, x, y))
    }

    /// Forget every held contact. Returns `Some(had_primary)` if anything was active.
    pub fn drop_contacts(&mut self) -> Option<bool> {
        let primary = self.primary.is_some();
        if !primary && self.slots.iter().all(Option::is_none) && self.pinch.is_none() {
            return None;
        }
        self.primary = None;
        self.primary_pos = None;
        self.slots = [None; MT_SLOTS];
        self.slot_pos = [None; MT_SLOTS];
        self.pinch = None;
        Some(primary)
    }

    fn first_slot_pos(&self) -> Option<(f32, f32)> {
        (0..MT_SLOTS)
            .find(|&i| self.slots[i].is_some())
            .and_then(|i| self.slot_pos[i])
    }

    pub fn pinch_candidates(&self) -> Option<((f32, f32), (f32, f32))> {
        self.primary_pos.zip(self.first_slot_pos())
    }

    pub fn eval_pinch(&mut self, allowed: bool) -> Option<TouchAct> {
        let two = self.pinch_candidates();
        match (self.pinch, two) {
            (None, Some((p, s))) if allowed => {
                self.pinch = Some(PinchState {
                    initial_span: dist(p, s).max(1.0),
                });
                self.pinch_scale = 1.0;
                Some(TouchAct::PinchStart)
            }
            (Some(ps), Some((p, s))) => {
                let f = (dist(p, s) / ps.initial_span).clamp(PINCH_MIN_FACTOR, PINCH_MAX_FACTOR);
                self.pinch_scale = f;
                Some(TouchAct::PinchScale(f))
            }
            (Some(_), None) => {
                self.pinch = None;
                Some(TouchAct::PinchEnd(self.pinch_scale))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(st: &mut TouchState, id: u32, x: f32, y: f32) -> Option<TouchAct> {
        st.classify(id, true, false, x, y)
    }
    fn moved(st: &mut TouchState, id: u32, x: f32, y: f32) -> Option<TouchAct> {
        st.classify(id, false, false, x, y)
    }
    fn up(st: &mut TouchState, id: u32, x: f32, y: f32) -> Option<TouchAct> {
        st.classify(id, false, true, x, y)
    }

    #[test]
    fn dropping_contacts_forgets_every_finger_and_the_pinch() {
        let mut st = TouchState::default();
        assert_eq!(st.drop_contacts(), None);
        down(&mut st, 1, 0.0, 0.0);
        down(&mut st, 2, 50.0, 0.0);
        down(&mut st, 3, 90.0, 0.0);
        assert_eq!(st.eval_pinch(true), Some(TouchAct::PinchStart));
        assert_eq!(st.drop_contacts(), Some(true));
        assert!(st.primary.is_none() && st.primary_pos.is_none());
        assert!(st.slots.iter().all(Option::is_none));
        assert!(st.slot_pos.iter().all(Option::is_none));
        assert!(st.pinch.is_none());
        assert_eq!(up(&mut st, 2, 50.0, 0.0), None);
        assert_eq!(down(&mut st, 4, 5.0, 5.0), Some(TouchAct::Down(5.0, 5.0)));
    }

    #[test]
    fn dropping_only_extra_contacts_reports_no_primary() {
        let mut st = TouchState::default();
        down(&mut st, 1, 0.0, 0.0);
        down(&mut st, 2, 10.0, 0.0);
        up(&mut st, 1, 0.0, 0.0);
        assert_eq!(st.drop_contacts(), Some(false));
        assert_eq!(st.drop_contacts(), None);
    }

    #[test]
    fn first_contact_becomes_the_primary() {
        let mut st = TouchState::default();
        assert_eq!(
            down(&mut st, 7, 10.0, 20.0),
            Some(TouchAct::Down(10.0, 20.0))
        );
        assert_eq!(
            moved(&mut st, 7, 11.0, 20.0),
            Some(TouchAct::Move(11.0, 20.0))
        );
        assert_eq!(up(&mut st, 7, 11.0, 20.0), Some(TouchAct::Up(11.0, 20.0)));
        assert_eq!(st.primary, None);
        assert_eq!(down(&mut st, 8, 1.0, 2.0), Some(TouchAct::Down(1.0, 2.0)));
    }

    #[test]
    fn further_contacts_fill_slots_and_track() {
        let mut st = TouchState::default();
        down(&mut st, 1, 0.0, 0.0);
        assert_eq!(
            down(&mut st, 2, 50.0, 60.0),
            Some(TouchAct::Slot(0, true, 50.0, 60.0))
        );
        assert_eq!(
            down(&mut st, 3, 70.0, 80.0),
            Some(TouchAct::Slot(1, true, 70.0, 80.0))
        );
        assert_eq!(
            down(&mut st, 4, 90.0, 10.0),
            Some(TouchAct::Slot(2, true, 90.0, 10.0))
        );
        assert_eq!(down(&mut st, 5, 1.0, 1.0), None);
        assert_eq!(
            moved(&mut st, 3, 75.0, 82.0),
            Some(TouchAct::Slot(1, true, 75.0, 82.0))
        );
        assert_eq!(moved(&mut st, 5, 2.0, 2.0), None);
        assert_eq!(
            up(&mut st, 2, 50.0, 60.0),
            Some(TouchAct::Slot(0, false, 50.0, 60.0))
        );
        assert_eq!(
            down(&mut st, 6, 12.0, 13.0),
            Some(TouchAct::Slot(0, true, 12.0, 13.0))
        );
    }

    #[test]
    fn pinch_starts_tracks_and_ends_with_clamping() {
        let mut st = TouchState::default();
        down(&mut st, 1, 0.0, 0.0);
        assert_eq!(st.eval_pinch(true), None);
        down(&mut st, 2, 100.0, 0.0);
        assert_eq!(st.eval_pinch(false), None);
        assert_eq!(st.eval_pinch(true), Some(TouchAct::PinchStart));
        // Primary moves are suppressed during a pinch so tiles don't drag.
        assert_eq!(moved(&mut st, 1, 0.0, 0.0), None);
        moved(&mut st, 2, 200.0, 0.0);
        assert_eq!(st.eval_pinch(true), Some(TouchAct::PinchScale(2.0)));
        moved(&mut st, 2, 1000.0, 0.0);
        assert_eq!(
            st.eval_pinch(true),
            Some(TouchAct::PinchScale(PINCH_MAX_FACTOR))
        );
        up(&mut st, 2, 1000.0, 0.0);
        assert_eq!(
            st.eval_pinch(true),
            Some(TouchAct::PinchEnd(PINCH_MAX_FACTOR))
        );
        // Primary moves resume after pinch ends.
        assert_eq!(moved(&mut st, 1, 5.0, 0.0), Some(TouchAct::Move(5.0, 0.0)));
    }
}
