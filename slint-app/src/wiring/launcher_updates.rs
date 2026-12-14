//! Optional notification only. Never fetch release assets or use a URL from a response.
use crate::{ui_model::toast, AppWindow, Prefs, ToastKind};
use slint::ComponentHandle;

const API: &str = "https://api.github.com/repos/OffbeatDX/MarqueeLauncher/releases/latest";
const RELEASES: &str = "https://github.com/OffbeatDX/MarqueeLauncher/releases/latest";

#[derive(Debug, PartialEq)]
enum Status {
    Current,
    Newer(String),
    Development(String),
}

fn compare(local: &str, body: &str) -> Result<Status, String> {
    let release: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    if release["draft"] != false || release["prerelease"] != false {
        return Err("Not a published stable release".into());
    }
    let version = release["tag_name"]
        .as_str()
        .and_then(|s| s.strip_prefix('v'))
        .ok_or("Missing release tag")?;
    let latest = marquee_build_version::parse(version)?;
    Ok(match marquee_build_version::parse(local) {
        Ok(current) if latest > current => Status::Newer(version.into()),
        Ok(_) => Status::Current,
        Err(_) => Status::Development(version.into()),
    })
}

fn check() -> Result<Status, String> {
    let mut response = marquee_core::http::agent(4, 8, 8)
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    let body = response
        .body_mut()
        .with_config()
        .limit(512 * 1024)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    compare(option_env!("APP_VERSION").unwrap_or("dev"), &body)
}

// Both backends complete on the UI thread. The production backend marshals
// worker results back to Slint, while headless tests complete synchronously.
type Request = fn(&AppWindow, bool);

fn request(app: &AppWindow, automatic: bool) {
    let weak = app.as_weak();
    if let Err(e) = std::thread::Builder::new()
        .name("release-check".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(check)
                .unwrap_or_else(|_| Err("Release check stopped unexpectedly".into()));
            let _ = weak.upgrade_in_event_loop(move |app| finish(&app, automatic, result));
        })
    {
        finish(app, automatic, Err(e.to_string()));
    }
}

fn start(app: &AppWindow, automatic: bool, request: Request) {
    let prefs = app.global::<Prefs>();
    if prefs.get_launcher_checking()
        || prefs.get_launcher_opening()
        || (automatic && (!prefs.get_launcher_updates() || !prefs.get_launcher_status().is_empty()))
    {
        return;
    }
    prefs.set_launcher_checking(true);
    prefs.set_launcher_newer(false);
    prefs.set_launcher_open_error(Default::default());
    prefs.set_launcher_status("Checking GitHub…".into());
    request(app, automatic);
}

fn finish(app: &AppWindow, automatic: bool, result: Result<Status, String>) {
    let prefs = app.global::<Prefs>();
    prefs.set_launcher_checking(false);
    if automatic && !prefs.get_launcher_updates() {
        prefs.set_launcher_status(Default::default());
        return;
    }
    let status = match result {
        Ok(Status::Newer(v)) => {
            prefs.set_launcher_newer(true);
            // Manual checks already have an inline result. Never queue a
            // startup notice behind a game, an overlay or attract mode.
            let attract = app.global::<crate::Attract>();
            if automatic
                && !crate::ui_model::attract_blocked(app)
                && !attract.get_on()
                && !attract.get_swallow()
                && crate::ui_model::toast_idle(app)
            {
                toast(
                    app,
                    ToastKind::Info,
                    format!("Marquee Launcher {v} is available. See Settings → General."),
                );
            }
            format!("Version {v} available")
        }
        Ok(Status::Current) => "Launcher is up to date".into(),
        Ok(Status::Development(v)) => format!("Latest stable version is {v}"),
        Err(e) => {
            log::warn!("Launcher release check failed: {e}");
            "Couldn’t check GitHub. Try again later.".into()
        }
    };
    prefs.set_launcher_status(status.into());
}

fn open_release(app: &AppWindow) {
    let weak = app.as_weak();
    crate::platform::open_path_with_result(std::path::Path::new(RELEASES), move |result| {
        let _ = weak.upgrade_in_event_loop(move |app| finish_open(&app, result));
    });
}

fn finish_open(app: &AppWindow, result: Result<(), String>) {
    let prefs = app.global::<Prefs>();
    prefs.set_launcher_opening(false);
    if result.is_err() && prefs.get_launcher_newer() {
        prefs.set_launcher_open_error(
            "Couldn’t open the release page. Check your default browser and try again.".into(),
        );
    }
}

pub(super) fn install(app: &AppWindow) {
    install_with(app, request, open_release);
}

pub(super) fn install_headless(app: &AppWindow) {
    install_with(
        app,
        |app, automatic| {
            let body = r#"{"tag_name":"v2099.1.1.1","draft":false,"prerelease":false}"#;
            finish(app, automatic, compare("2026.1.1.1", body));
        },
        |app| finish_open(app, Err("No browser in headless mode".into())),
    );
}

fn install_with(app: &AppWindow, request: Request, open: fn(&AppWindow)) {
    let prefs = app.global::<Prefs>();
    let weak = app.as_weak();
    prefs.on_check_launcher(move || {
        if let Some(app) = weak.upgrade() {
            start(&app, false, request);
        }
    });
    let weak = app.as_weak();
    prefs.on_view_launcher_release(move || {
        let Some(app) = weak.upgrade() else { return };
        let prefs = app.global::<Prefs>();
        if prefs.get_launcher_newer() && !prefs.get_launcher_opening() {
            prefs.set_launcher_opening(true);
            prefs.set_launcher_open_error(Default::default());
            open(&app);
        }
    });
    if prefs.get_launcher_updates() {
        after_splash(app.as_weak(), request);
    }
}

fn after_splash(weak: slint::Weak<AppWindow>, request: Request) {
    slint::Timer::single_shot(std::time::Duration::from_millis(500), move || {
        let Some(app) = weak.upgrade() else { return };
        if app.get_warming() {
            after_splash(weak, request);
        } else {
            start(&app, true, request);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attract, Toast};
    use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time};
    use std::time::Duration;

    #[test]
    fn manual_check_and_browser_failure_are_inline_and_retryable() {
        init_no_event_loop();
        let app = AppWindow::new().unwrap();
        app.set_warming(false);
        let prefs = app.global::<Prefs>();
        install_headless(&app);
        mock_elapsed_time(Duration::from_secs(1));
        assert!(prefs.get_launcher_status().is_empty());
        prefs.invoke_view_launcher_release();
        assert!(prefs.get_launcher_open_error().is_empty());

        prefs.invoke_check_launcher();
        assert!(prefs.get_launcher_newer());
        assert!(!prefs.get_launcher_updates());
        assert!(!prefs.get_launcher_checking());
        prefs.invoke_view_launcher_release();
        assert!(!prefs.get_launcher_opening());
        assert!(prefs.get_launcher_open_error().contains("browser"));
        assert!(prefs.get_launcher_status().contains("2099.1.1.1"));

        prefs.invoke_check_launcher();
        assert!(prefs.get_launcher_open_error().is_empty());
        assert!(prefs.get_launcher_newer());
        assert!(!app.global::<Toast>().get_shown());
    }

    #[test]
    fn browser_launch_is_single_flight_and_success_clears_the_error() {
        init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let prefs = app.global::<Prefs>();
        install_with(&app, |_, _| panic!("unexpected check"), |_| {});
        prefs.set_launcher_newer(true);
        prefs.set_launcher_open_error("previous failure".into());
        prefs.invoke_view_launcher_release();
        assert!(prefs.get_launcher_opening());
        prefs.invoke_check_launcher();
        finish_open(&app, Ok(()));
        assert!(!prefs.get_launcher_opening());
        assert!(prefs.get_launcher_open_error().is_empty());
        assert!(prefs.get_launcher_newer());
    }

    #[test]
    fn startup_waits_for_splash_and_shows_one_notice_when_idle() {
        init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let prefs = app.global::<Prefs>();
        prefs.set_launcher_updates(true);
        app.set_warming(true);
        install_headless(&app);
        mock_elapsed_time(Duration::from_millis(550));
        assert!(prefs.get_launcher_status().is_empty());
        app.set_warming(false);
        mock_elapsed_time(Duration::from_millis(550));
        assert!(prefs.get_launcher_newer());
        assert!(app.global::<Toast>().get_msg().contains("2099.1.1.1"));
        start(&app, true, |_, _| panic!("already checked"));
    }

    #[test]
    fn late_startup_result_respects_opt_out_games_and_attract_mode() {
        init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let prefs = app.global::<Prefs>();
        let attract = app.global::<Attract>();
        for state in ["opt out", "game", "attract", "waking", "settings"] {
            prefs.set_launcher_status(Default::default());
            prefs.set_launcher_updates(true);
            start(&app, true, |_, _| {});
            assert!(prefs.get_launcher_checking());
            start(&app, false, |_, _| panic!("duplicate request"));
            prefs.set_launcher_updates(state != "opt out");
            app.set_running(state == "game");
            attract.set_on(state == "attract");
            attract.set_swallow(state == "waking");
            app.set_settings_open(state == "settings");
            finish(&app, true, Ok(Status::Newer("2099.1.1.1".into())));
            assert!(!prefs.get_launcher_checking());
            assert_eq!(prefs.get_launcher_newer(), state != "opt out");
            assert_eq!(prefs.get_launcher_status().is_empty(), state == "opt out");
            assert!(!app.global::<Toast>().get_shown(), "{state}");
        }
    }

    #[test]
    fn failed_recheck_clears_the_previous_release_action() {
        init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let prefs = app.global::<Prefs>();
        prefs.set_launcher_newer(true);
        start(&app, false, |app, automatic| {
            finish(app, automatic, Err("offline".into()));
        });
        assert!(!prefs.get_launcher_checking());
        assert!(!prefs.get_launcher_newer());
        assert!(prefs.get_launcher_status().contains("Try again"));
    }

    #[test]
    fn existing_settings_do_not_opt_in() {
        let old: crate::config::Settings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert!(!old.launcher_updates);
    }

    #[test]
    fn only_a_newer_published_stable_tag_triggers_a_notice() {
        let body = r#"{"tag_name":"v2026.12.3.10","draft":false,"prerelease":false}"#;
        assert_eq!(
            compare("2026.12.3.9", body),
            Ok(Status::Newer("2026.12.3.10".into()))
        );
        for local in ["2026.12.3.10", "2027.1.1.1"] {
            assert_eq!(compare(local, body), Ok(Status::Current));
        }
        assert!(matches!(
            compare("2026.12.3-dev", body),
            Ok(Status::Development(_))
        ));
        for invalid in [
            body.replace("false", "true"),
            body.replace("v2026", "v2"),
            "{}".into(),
        ] {
            assert!(compare("2026.1.1.1", &invalid).is_err());
        }
    }
}
