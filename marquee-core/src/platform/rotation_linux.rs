//! Temporary KDE display layout for games without a native Spice host.
use super::linux_command;
use serde::Deserialize;
use std::collections::BTreeMap;

pub(crate) fn available() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("KDE"))
    })
}

#[derive(Deserialize)]
struct Config {
    outputs: Vec<Output>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    name: String,
    enabled: bool,
    #[serde(default)]
    priority: u32,
    #[serde(default)]
    replication_source: u32,
    pos: Position,
    size: Size,
    scale: f64,
    rotation: u32,
}

#[derive(Deserialize)]
struct Position {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct Size {
    width: i32,
    height: i32,
}

#[derive(Clone, Debug, PartialEq)]
struct Screen {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    rotation: u32,
    scale: f64,
    priority: u32,
}

type Layout = BTreeMap<String, Screen>;

fn parse(data: &[u8]) -> Result<Layout, String> {
    let config: Config = serde_json::from_slice(data)
        .map_err(|e| format!("Cannot read the KDE display layout: {e}"))?;
    let mut layout = Layout::new();
    for output in config.outputs.into_iter().filter(|o| o.enabled) {
        if output.replication_source != 0 || output.scale <= 0.0 {
            return Err("Use extended displays for automatic rotation.".into());
        }
        // KScreen's size has already been rotated. Positions are logical pixels.
        layout.insert(
            output.name,
            Screen {
                x: output.pos.x,
                y: output.pos.y,
                width: (f64::from(output.size.width) / output.scale).ceil() as i32,
                height: (f64::from(output.size.height) / output.scale).ceil() as i32,
                rotation: output.rotation,
                scale: output.scale,
                priority: output.priority,
            },
        );
    }
    Ok(layout)
}

fn kscreen(args: &[String]) -> Result<Vec<u8>, String> {
    // Don't wait indefinitely for a desktop service while starting a game.
    let output = linux_command("timeout")
        .args(["-k", "1", "3", "kscreen-doctor"])
        .args(args)
        .output()
        .map_err(|e| format!("Cannot run KScreen: {e}"))?;
    if !output.status.success() {
        log::warn!(
            "KScreen {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        return Err(
            "Rotation failed. Check kscreen-doctor or select No change in Edit Game.".into(),
        );
    }
    Ok(output.stdout)
}

fn current() -> Result<Layout, String> {
    parse(&kscreen(&["-j".into()])?)
}

fn name(rotation: u32) -> Result<&'static str, String> {
    match rotation {
        1 => Ok("none"),
        2 => Ok("left"),
        4 => Ok("inverted"),
        8 => Ok("right"),
        _ => Err("Automatic rotation needs an unmirrored primary screen.".into()),
    }
}

fn rotated(before: &Layout, degrees: i32) -> Result<Layout, String> {
    let (primary, main) = before
        .iter()
        .find(|(_, o)| o.priority == 1)
        .or_else(|| {
            (before.len() == 1)
                .then(|| before.first_key_value())
                .flatten()
        })
        .ok_or("Select a primary display in KDE before launching.")?;
    name(main.rotation)?;
    let target = match degrees {
        0 => 1,
        90 => 2,
        180 => 4,
        270 => 8,
        _ => return Err("Invalid rotation. Choose an angle in Edit Game.".into()),
    };
    let swap = matches!(main.rotation, 2 | 8) != matches!(target, 2 | 8);
    let mut after = before.clone();
    for (id, o) in &mut after {
        if id == primary {
            o.rotation = target;
            if swap {
                std::mem::swap(&mut o.width, &mut o.height);
            }
        } else if swap {
            if o.x >= main.x + main.width {
                o.x += main.height - main.width;
            }
            if o.y >= main.y + main.height {
                o.y += main.width - main.height;
            }
        }
    }
    for (i, a) in after.values().enumerate() {
        if after.values().skip(i + 1).any(|b| {
            a.x < b.x + b.width
                && b.x < a.x + a.width
                && a.y < b.y + b.height
                && b.y < a.y + a.height
        }) {
            return Err("Rotation would overlap displays. Arrange them in KDE first.".into());
        }
    }
    Ok(after)
}

fn apply(from: &Layout, to: &Layout) -> Result<(), String> {
    let mut args = Vec::new();
    for (id, new) in to {
        let old = &from[id];
        if new.rotation != old.rotation {
            args.push(format!("output.{id}.rotation.{}", name(new.rotation)?));
        }
        if (old.x, old.y) != (new.x, new.y) {
            args.push(format!("output.{id}.position.{},{}", new.x, new.y));
        }
    }
    kscreen(&args)?;
    Ok(())
}

pub struct Rotation {
    before: Layout,
    after: Layout,
}

impl Rotation {
    pub fn begin(degrees: i32) -> Result<Option<Self>, String> {
        let before = current()?;
        let after = rotated(&before, degrees)?;
        if before == after {
            return Ok(None);
        }
        let guard = Self { before, after };
        apply(&guard.before, &guard.after)?;
        if current()? != guard.after {
            return Err("KDE did not apply the requested rotation.".into());
        }
        Ok(Some(guard))
    }

    fn restore(&self) -> Result<(), String> {
        let now = current()?;
        if now == self.after {
            apply(&self.after, &self.before)?;
        } else if now != self.before {
            log::info!("Display layout changed during play, preserving current settings");
        }
        Ok(())
    }
}

impl Drop for Rotation {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            log::warn!("Check the desktop layout in KDE Display Configuration: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn primary_and_scaled_touch_panel_follow_the_same_edge() {
        let before = parse(
            br#"{"outputs":[
            {"name":"A","enabled":true,"priority":2,"rotation":1,"scale":1.35,
             "pos":{"x":582,"y":1440},"size":{"width":1920,"height":1080}},
            {"name":"B","enabled":true,"priority":1,"rotation":1,"scale":1,
             "pos":{"x":0,"y":0},"size":{"width":2560,"height":1440}}
        ]}"#,
        )
        .unwrap();
        assert_eq!(before["A"].width, 1423);
        for (deg, code) in [(0, 1), (90, 2), (180, 4), (270, 8)] {
            let after = rotated(&before, deg).unwrap();
            assert_eq!(after["B"].rotation, code);
            assert_eq!(after["A"].rotation, 1);
            assert_eq!(after["A"].y, after["B"].height);
            assert_eq!(rotated(&after, 0).unwrap(), before);
        }
        assert!(rotated(&before, 42).is_err());
    }
}
