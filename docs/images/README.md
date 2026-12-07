# The README's pictures

The screenshots of the [README](../../README.md), and how to take them again.

```sh
cargo run -p marquee-slint --example readme_screenshots
cargo run -p marquee-slint --example readme_screenshots -- --out path/to/dir
```

Needs `ffmpeg` on `PATH` for WebP encoding. Runs completely headlessly on Slint's software
renderer against a temporary config folder, so it never touches your library or opens a window.

**What is made up.** Everything in the pictures is invented by
[`slint-app/examples/readme_screenshots.rs`](../../slint-app/examples/readme_screenshots.rs):
eight fictional games across all four launcher kinds (`spice2x`, `segatools`, Steam, and generic),
each with procedurally generated cover and hero banner art (no text, no photographs, no real game
assets), synthetic play histories and 20-week activity heatmaps, invented local server profiles,
generic audio device names (`USB Audio ASIO`, `CABLE Input`), and a fictional controller
(`Arcade Deck Controller`).

| File | What it shows |
| --- | --- |
| `carousel.webp` | Main carousel in the dark theme, with full-bleed hero art and live accent colours |
| `subscreen.webp` | Second-screen touchscreen Quick Launch grid with live Output / Loopback ASIO faders and keypad / keyboard drawers |
| `stats.webp` | Play stats panel: totals, 20-week activity heatmap, streak, most played and recently played |
| `controls.webp` | Controls panel with live controller input preview, relative-axis support and custom bindings |
| `settings.webp` | Settings panel: second-screen touch routing and Marquee ASIO audio configuration |
| `recap.webp` | Post-game session recap with personal record, milestone and activity heatmap |
| `carousel-light.webp` | Main carousel in the light theme |
