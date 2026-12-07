//! Active game session lifecycle, playtime recap milestones, and crash
//! auto-relaunch policy.

use crate::config::GameStats;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Sessions shorter than this get no recap card.
pub const RECAP_MIN_SECS: u64 = 15;
/// Weeks of activity shown in heatmaps (Stats & Recap).
pub const HEAT_WEEKS: usize = 20;

const HOUR_MARKS: [u64; 9] = [1, 5, 10, 25, 50, 100, 250, 500, 1000];
const PLAY_MARKS: [u32; 7] = [10, 25, 50, 100, 250, 500, 1000];

#[derive(Clone, Debug)]
pub struct Running {
    pub pid: u32,
    pub image: Option<String>,
    pub game_id: Uuid,
    pub game_name: String,
    pub started: Instant,
    pub cancel_watch: Arc<AtomicBool>,
}

#[derive(Default, Clone, Debug)]
pub struct Relaunch {
    pub game_id: Option<Uuid>,
    pub attempts: u32,
    pub user_stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStage {
    /// Launch intro is still settling.
    Intro,
    /// Intro settled, but launcher still owns foreground while game initializes.
    Waiting,
    /// Launcher has minimized once (or moved past minimize stage).
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Settled,
    Tick,
}

/// Next session stage and whether to minimize the main window now.
pub fn advance_session(
    stage: SessionStage,
    event: SessionEvent,
    launcher_foreground: bool,
) -> (SessionStage, bool) {
    match (stage, event) {
        (SessionStage::Intro, SessionEvent::Settled)
        | (SessionStage::Waiting, SessionEvent::Tick) => {
            if launcher_foreground {
                (SessionStage::Waiting, false)
            } else {
                (SessionStage::Out, true)
            }
        }
        (stage, _) => (stage, false),
    }
}

/// Whole seconds into a session.
pub fn elapsed_secs(d: Duration) -> u32 {
    d.as_secs().min(u32::MAX as u64) as u32
}

pub fn humanize_duration(secs: u64) -> String {
    match secs {
        0..=59 => "<1m".to_string(),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

pub fn format_elapsed(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn hours_label(h: u64) -> String {
    if h == 1 {
        "1 hour".to_string()
    } else {
        format!("{h} hours")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapNotes {
    pub new_record: bool,
    pub milestone: String,
    pub next_milestone: String,
}

/// Compute achievement badges and next milestone from pre- and post-session stats.
pub fn recap_notes(before: &GameStats, after: &GameStats, secs: u64) -> RecapNotes {
    let new_record = before.longest_session > 0 && secs > before.longest_session;
    let crossed = HOUR_MARKS
        .iter()
        .rev()
        .find(|&&h| before.play_seconds < h * 3600 && after.play_seconds >= h * 3600);
    let milestone = match crossed {
        Some(&h) => format!("{} played", hours_label(h)),
        None if PLAY_MARKS.contains(&after.launch_count) => {
            format!("{} plays", after.launch_count)
        }
        None => String::new(),
    };
    let next_milestone = HOUR_MARKS
        .iter()
        .find(|&&h| h * 3600 > after.play_seconds)
        .map(|&h| {
            format!(
                "{} to {}",
                humanize_duration(h * 3600 - after.play_seconds),
                hours_label(h)
            )
        })
        .unwrap_or_else(|| "—".to_string());
    RecapNotes {
        new_record,
        milestone,
        next_milestone,
    }
}

/// Decide whether an exited game should auto-relaunch and after what delay.
pub fn should_relaunch(
    enabled: bool,
    user_stopped: bool,
    code: Option<i32>,
    secs: u64,
    via_image: bool,
    attempts: u32,
) -> Option<Duration> {
    if !enabled || user_stopped || via_image {
        return None;
    }
    if !code.is_some_and(|c| c != 0) {
        return None;
    }
    let effective = if secs > 300 { 0 } else { attempts };
    if effective >= 3 {
        return None;
    }
    Some(Duration::from_secs(2 * (effective as u64 + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_counts_whole_seconds() {
        assert_eq!(elapsed_secs(Duration::from_millis(999)), 0);
        assert_eq!(elapsed_secs(Duration::from_millis(61_004)), 61);
        assert_eq!(elapsed_secs(Duration::from_secs(u64::MAX)), u32::MAX);
    }

    #[test]
    fn session_stage_waits_for_background_before_minimizing_once() {
        assert_eq!(
            advance_session(SessionStage::Intro, SessionEvent::Settled, false),
            (SessionStage::Out, true)
        );
        assert_eq!(
            advance_session(SessionStage::Intro, SessionEvent::Settled, true),
            (SessionStage::Waiting, false)
        );
        assert_eq!(
            advance_session(SessionStage::Waiting, SessionEvent::Tick, true),
            (SessionStage::Waiting, false)
        );
        assert_eq!(
            advance_session(SessionStage::Waiting, SessionEvent::Tick, false),
            (SessionStage::Out, true)
        );
        assert_eq!(
            advance_session(SessionStage::Intro, SessionEvent::Tick, false),
            (SessionStage::Intro, false)
        );
        for fg in [false, true] {
            for ev in [SessionEvent::Settled, SessionEvent::Tick] {
                assert_eq!(
                    advance_session(SessionStage::Out, ev, fg),
                    (SessionStage::Out, false)
                );
            }
        }
    }

    #[test]
    fn humanize_buckets_match_ui_spec() {
        assert_eq!(humanize_duration(0), "<1m");
        assert_eq!(humanize_duration(59), "<1m");
        assert_eq!(humanize_duration(60), "1m");
        assert_eq!(humanize_duration(3599), "59m");
        assert_eq!(humanize_duration(3600), "1h 0m");
        assert_eq!(humanize_duration(3600 + 25 * 60), "1h 25m");
    }

    #[test]
    fn recap_highlights_records_and_hour_milestones() {
        let before = GameStats {
            launch_count: 10,
            play_seconds: 3500,
            longest_session: 400,
            ..Default::default()
        };
        let after = GameStats {
            launch_count: 10,
            play_seconds: 4100,
            longest_session: 600,
            ..Default::default()
        };
        let notes = recap_notes(&before, &after, 600);
        assert!(notes.new_record);
        assert_eq!(notes.milestone, "1 hour played");
        assert_eq!(notes.next_milestone, "3h 51m to 5 hours");
    }

    #[test]
    fn relaunch_caps_at_three_unless_session_was_long() {
        assert_eq!(
            should_relaunch(true, false, Some(1), 20, false, 0),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            should_relaunch(true, false, Some(1), 20, false, 2),
            Some(Duration::from_secs(6))
        );
        assert_eq!(should_relaunch(true, false, Some(1), 20, false, 3), None);
        assert_eq!(
            should_relaunch(true, false, Some(1), 400, false, 3),
            Some(Duration::from_secs(2))
        );
        assert_eq!(should_relaunch(true, true, Some(1), 20, false, 0), None);
        assert_eq!(should_relaunch(true, false, Some(0), 20, false, 0), None);
        assert_eq!(should_relaunch(true, false, None, 20, false, 0), None);
        assert_eq!(should_relaunch(true, false, Some(1), 20, true, 0), None);
    }
}
