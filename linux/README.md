# WallpaperFetcher for Linux (KDE Plasma 6)

The Linux port of the Windows app in this repository: fetches a random anime/video-game wallpaper
from one of several services, crops it to exactly each display's resolution, and sets it as the
Plasma wallpaper. Runs once, or stays in watch mode and repeats whenever the display layout changes.

Rust, one binary, no runtime to install: it links against the system glibc, so build with the
`x86_64-unknown-linux-musl` target if you need it fully static. This build targets **KDE Plasma 6 on
Wayland** (verified on Plasma 6.8); the wallpaper backend lives behind one module so another desktop
would be one adapter, not a rewrite.

## Build

```
cd linux
cargo build --release
```

Needs Rust 1.85 or newer (2024 edition) and a C toolchain plus cmake: the TLS stack (`aws-lc-rs`)
is built from source. Produces `linux/target/release/wallpaper-fetcher` (~7 MB). Copy it somewhere
on your `PATH`, for example `~/.local/bin/wallpaper-fetcher`, then install the login entry from that
path.

## Usage

- `wallpaper-fetcher --run` — fetch and set wallpaper(s) once, then exit.
- `wallpaper-fetcher` (no flags) — same as `--run`.
- `wallpaper-fetcher --watch` — apply once, then keep running and repeat the whole pass whenever a
  monitor is connected/disconnected or the display layout changes (rotation, resolution, enable or
  disable). Only one watch process runs at a time; a second launch exits immediately.
- `wallpaper-fetcher --category anime|games|random` — one-off override, not persisted.
- `wallpaper-fetcher --install` — write `~/.config/systemd/user/wallpaper-fetcher.service`, enable
  it and start it. The unit runs *this binary's path* with `--watch` and is tied to
  `graphical-session.target`, so it starts with the Plasma session and stops with it. Re-run
  `--install` after moving or rebuilding the binary.
- `wallpaper-fetcher --uninstall` — stop, disable and delete the unit.

Exit codes match the Windows build: `0` success, `1` error (no displays, plasmashell unreachable),
`2` no usable wallpaper after the configured retries, whichever step failed (provider query or the
image download).

## Config

`$XDG_CONFIG_HOME/wallpaper-fetcher/config.json` (default `~/.config/wallpaper-fetcher/config.json`),
created with defaults on first run. The keys are the same as the Windows app, so one file works on
both platforms:

```json
{
  "Category": "random",
  "PerMonitorWallpaper": true,
  "MaxRetries": 5,
  "BaseDelaySeconds": 5.0,
  "WallhavenApiKey": null,
  "ProviderOrder": ["wallhaven", "konachan", "yandere", "picsum"],
  "HedgeProviders": false,
  "AutoAccentColor": true,
  "MatchWallpaperToTheme": true,
  "DarkModeMaxBrightness": 95,
  "LightModeMinBrightness": 150
}
```

`PlayniteBackgroundPath` is Windows-only and ignored here.

- Config and cache: `~/.config/wallpaper-fetcher/`, `~/.cache/wallpaper-fetcher/wallpapers/`
- Log (`--watch` has no terminal, so this file is the record): `~/.local/state/wallpaper-fetcher/logs/wallpaperfetcher.log`

## How it works

- **Displays**: `kscreen-doctor -j` lists attached outputs with their current mode, so each
  wallpaper is fetched at the panel's native pixel size with rotation applied — a rotated 1920x1080
  panel gets a 1080x1920 image. A display's position among the enabled outputs is its Plasma screen
  number, which is what the wallpaper call takes.
- **Wallpaper**: a script sent to plasmashell over D-Bus (`org.kde.PlasmaShell.evaluateScript`)
  sets `Wallpaper/org.kde.image/General` → `Image` (a `file://` URL) and `FillMode` 2
  (preserve aspect, crop to fill) for that screen. Every write is read back and compared before the
  pass is counted as done, so a silently rejected update fails loudly.
- **Providers**: the same chain as the Windows build — `wallhaven` (keyless), `konachan` /
  `yandere` (Moebooru `rating:safe order:random`), `picsum` as the always-up fallback. Failed
  providers fall through to the next; `HedgeProviders: true` queries them in parallel (400 ms
  stagger, first usable answer wins). The whole chain retries with
  `BaseDelaySeconds * 2^(attempt-1)`, capped at 600 s, and only for failures that can recover: a
  malformed payload or an exhausted API-key quota is reported instead of retried. Provider metadata
  has an 8 s deadline so a dead API cannot stall a display-change update. A full-size download has
  no overall deadline, only a 20 s stall timeout, so a 30 MiB wallpaper on a slow link still lands;
  a candidate whose image cannot be fetched at all (404, over the 64 MiB body limit) is replaced by
  the next candidate instead of failing the run.
- **Theme matching**: reads `[Colors:Window] BackgroundNormal` from
  `$XDG_CONFIG_HOME/kdeglobals` (currently `32,35,38` → dark), biases the Wallhaven colour query,
  and checks up to six candidates' thumbnails for actual average luminance before downloading the
  full image. A candidate with no thumbnail is skipped for matching rather than measured at full
  size. If nothing matches exactly, the closest one is used rather than failing the run.
- **Accent colour**: turns on Plasma's own "accent colour from wallpaper" via
  `kwriteconfig6 … [General] AccentColorFromWallpaper true`, the closest equivalent of flipping the
  Windows `AutoColorization` registry value. Plasma recomputes the accent itself; no colour maths
  here.
- **Display changes**: udev's DRM subsystem is watched for hotplug, and `kscreen-doctor -j` is
  re-read every 5 s to catch layout changes that produce no device event. Events are debounced for
  2 s so a hotplug burst becomes one pass. A change that lands mid-pass simply triggers one more
  pass afterwards.
- **Single instance**: an advisory `flock` on `$XDG_RUNTIME_DIR/wallpaper-fetcher-watch.lock`, so a
  manual `--watch` and the systemd unit cannot fight over the wallpaper.

## Dependencies at runtime

`plasmashell` (D-Bus), `kscreen-doctor`, `udevadm`, `kwriteconfig6`/`kreadconfig6` and `systemctl`
— all part of a Plasma 6 desktop. Nothing else: image decoding, resizing and JPEG encoding are in the
binary.

## Differences from the Windows build

- Wallpapers are set per Plasma screen through plasmashell scripting instead of the
  `IDesktopWallpaper` COM interface; the crop-to-exact-resolution step is kept, so the fetch is
  sized and oriented for the panel rather than relying on the shell's fill mode alone.
- Login startup is a systemd user unit instead of an `HKCU\…\Run` value.
- The Playnite background copy has no Linux counterpart.
- Multi-monitor per-screen wallpapering is implemented (each screen gets its own fetch, sized for
  it) but was only exercised on a single-display setup. Displays are paired with Plasma's screen
  numbers by order, which is the order Qt reports for the same compositor list; a rearrangement
  or rotation is detected as a layout change and re-applied, and the primary display is taken from
  kscreen's `priority` marker rather than list position.
