//! Pure quick-bind wizard state transitions and helpers for unconfigured
//! arcade controllers.

/// Flow steps: `(action_id, display_label, is_optional)`.
pub const STEPS: &[(&str, &str, bool)] = &[
    ("nav-left", "Browse left", false),
    ("nav-right", "Browse right", false),
    ("launch", "Launch / select", false),
    ("back", "Back / close", false),
    ("nav-up", "Menu up", true),
    ("nav-down", "Menu down", true),
];

/// Number of mandatory leading steps.
pub const ESSENTIAL: usize = 4;

#[derive(Clone, Debug)]
pub struct Flow {
    pub id: String,
    pub name: String,
    /// True if quick-bind created the controller profile (so cancelling early removes it).
    pub added: bool,
    pub step: usize,
    /// `(step_index, captured_input)` pairs recorded so far.
    pub got: Vec<(usize, String)>,
    /// Answer to the turntable/relative-axis question once asked.
    pub spins: Option<bool>,
}

/// What a captured input does to the flow.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Bind it to the current step's action.
    Bind,
    /// Already bound to `step_label`; reject and ask again.
    Taken(&'static str),
    /// The Back input on an optional step: finish without the remaining steps.
    Finish,
}

pub fn judge(got: &[(usize, String)], step: usize, input: &str) -> Outcome {
    let Some(&(_, _, optional)) = STEPS.get(step) else {
        return Outcome::Finish;
    };
    if let Some(&(s, _)) = got.iter().find(|(_, i)| i == input) {
        if optional && STEPS[s].0 == "back" {
            return Outcome::Finish;
        }
        return Outcome::Taken(STEPS[s].1);
    }
    Outcome::Bind
}

/// Input captured for `action` so far, if any.
pub fn bound<'a>(got: &'a [(usize, String)], action: &str) -> Option<&'a str> {
    got.iter()
        .find(|(s, _)| STEPS[*s].0 == action)
        .map(|(_, i)| i.as_str())
}

/// The axis `nav-left` was bound to if it is an axis (`a0-`), rather than a button.
pub fn spin_axis(got: &[(usize, String)]) -> Option<&str> {
    bound(got, "nav-left").filter(|i| i.starts_with('a'))
}

/// Whether the flow is currently asking whether `nav-left`'s axis spins freely.
pub fn asks(got: &[(usize, String)], step: usize, spins: Option<bool>) -> bool {
    step >= ESSENTIAL && spins.is_none() && spin_axis(got).is_some()
}

/// Interpret Launch (`Some(true)`) or Back (`Some(false)`) as the answer to `asks`.
pub fn answer(got: &[(usize, String)], input: &str) -> Option<bool> {
    if bound(got, "launch") == Some(input) {
        Some(true)
    } else if bound(got, "back") == Some(input) {
        Some(false)
    } else {
        None
    }
}

/// Human label for an axis capture (`a0-` -> `"Axis 0"`).
pub fn axis_name(input: &str) -> String {
    let idx = input
        .strip_prefix('a')
        .map(|r| r.trim_end_matches(['+', '-']))
        .unwrap_or(input);
    format!("Axis {idx}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_input_is_rejected_until_optional_back_finishes() {
        let got = vec![
            (0, "a0-".into()),
            (1, "a0+".into()),
            (2, "b0".into()),
            (3, "b1".into()),
        ];
        assert_eq!(judge(&got, 4, "b0"), Outcome::Taken("Launch / select"));
        assert_eq!(judge(&got, 4, "b1"), Outcome::Finish);
        assert_eq!(judge(&got, 4, "b2"), Outcome::Bind);
        assert_eq!(judge(&got, 6, "b9"), Outcome::Finish);
    }

    #[test]
    fn spin_question_gates_on_axis_and_essentials() {
        let btn_left = vec![
            (0, "b2".into()),
            (1, "b3".into()),
            (2, "b0".into()),
            (3, "b1".into()),
        ];
        assert!(!asks(&btn_left, 4, None));

        let axis_left = vec![
            (0, "a0-".into()),
            (1, "a0+".into()),
            (2, "b0".into()),
            (3, "b1".into()),
        ];
        assert!(!asks(&axis_left, 3, None));
        assert!(asks(&axis_left, 4, None));
        assert!(!asks(&axis_left, 4, Some(true)));
        assert_eq!(spin_axis(&axis_left), Some("a0-"));
        assert_eq!(axis_name("a0-"), "Axis 0");
        assert_eq!(answer(&axis_left, "b0"), Some(true));
        assert_eq!(answer(&axis_left, "b1"), Some(false));
        assert_eq!(answer(&axis_left, "b9"), None);
    }
}
