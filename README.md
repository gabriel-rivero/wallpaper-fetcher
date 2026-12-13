# WallpaperFetcher

Fetches a random anime/video-game wallpaper from one of several wallpaper services (Wallhaven, with
Konachan / Yande.re / Picsum fallbacks), crops/resizes it to exactly match each connected display's
resolution, and sets it as the desktop wallpaper. Runs at logon and stays running, re-applying
wallpapers whenever a monitor is connected/disconnected or the display layout changes.

Two builds: a Windows one (`src/`, .NET 8) and a Linux one (`linux/`, Rust, KDE Plasma 6 on
Wayland) that share the same providers, config keys and behaviour. See
[linux/README.md](linux/README.md) for the Linux build, dependencies and platform differences.

## Build & publish (Windows)

```
dotnet publish src/WallpaperFetcher -c Release -r win-x64 --self-contained true ^
  -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true -o publish
```

Produces `publish/WallpaperFetcher.exe` — a single self-contained exe, no .NET runtime required on
the target machine.

## Usage

- `WallpaperFetcher.exe --run` — fetch + set wallpaper(s) once, then exit.
- `WallpaperFetcher.exe` (no args) — same as `--run`.
- `WallpaperFetcher.exe --watch` — fetch + set wallpaper(s) once, then keep running and repeat the
  whole pass whenever a monitor is connected/disconnected or the display layout changes. This is what
  runs at logon. Only one watch process can run at a time; a second launch exits immediately.
- `WallpaperFetcher.exe --category anime|games|random` — one-off override, not persisted.
- `WallpaperFetcher.exe --install` — register a per-user logon startup entry pointing at *this exe's
  current path* and launching it with `--watch`. Re-run `--install` if you move/republish the exe
  elsewhere (stop any running instance first, or it keeps the old exe loaded).
- `WallpaperFetcher.exe --uninstall` — remove the startup entry (does not stop a watcher that is
  already running).

## Config

`%LOCALAPPDATA%\WallpaperFetcher\config.json`, created with defaults on first run:

```jsonc
{
  "Category": "random",           // "anime" | "games" | "random" (random alternates per monitor)
  "PerMonitorWallpaper": true,    // distinct wallpaper per display vs. one image spanned to all
  "MaxRetries": 5,                // attempts before giving up on a no-internet/API-down run
  "BaseDelaySeconds": 5,          // exponential backoff base (5s, 10s, 20s, 40s, ...)
  "WallhavenApiKey": null,        // optional; raises Wallhaven's anonymous rate limit
  "ProviderOrder": ["wallhaven", "konachan", "yandere", "picsum"],
                                  // wallpaper backends, tried in order until one succeeds
  "HedgeProviders": false,        // true = query all providers at once, first to answer wins
  "AutoAccentColor": true,        // toggle Windows' "pick accent color from background"
  "PlayniteBackgroundPath": null, // optional, see Playnite section below
  "MatchWallpaperToTheme": true,  // bias fetches to match current Windows light/dark mode
  "DarkModeMaxBrightness": 95,    // 0-255 average luminance; at/below this counts as "dark"
  "LightModeMinBrightness": 150   // 0-255 average luminance; at/above this counts as "light"
}
```

Logs: `%LOCALAPPDATA%\WallpaperFetcher\logs\wallpaperfetcher.log` (there's no console window when
launched at logon, so this file is the only record of what happened).

## How it works

- **Wallpaper source**: a chain of providers, tried in `ProviderOrder` until one returns a usable
  image — so a single service being down no longer breaks a run:
  - `wallhaven` — [Wallhaven](https://wallhaven.cc)'s public search API, keyless by default (45
    req/min anonymous limit). `"anime"` uses its dedicated anime category; `"games"` has no dedicated
    category, so it searches the general category against a rotating list of game franchises.
  - `konachan` / `yandere` — the Moebooru boorus (keyless `post.json`, `rating:safe`, `order:random`),
    the anime/game fallbacks you want behind Wallhaven.
  - `picsum` — [Lorem Picsum](https://picsum.photos), keyless generic photos. Not anime/game art, but
    always up, so the run still changes the wallpaper when every niche service is down.

  By default the chain is a strict fallback (`HedgeProviders: false`); set it to `true` to fire all
  providers at once and take the first to answer (each provider starts 400 ms after the previous one,
  so a higher-priority provider still wins when it's healthy). All providers are SFW-only. If *every*
  provider fails, the whole chain is retried with the backoff below. Provider metadata calls time out
  after 8 seconds instead of the download timeout, so a backlog of dead providers can't stall a
  display-change update for minutes.
- **Multi-monitor**: uses the shell's `IDesktopWallpaper` COM interface to enumerate monitors and set
  a wallpaper per monitor ID, each fetched/cropped to that monitor's exact native resolution. The
  provider query also carries the monitor's orientation: Wallhaven gets `ratios=portrait|landscape`,
  and Moebooru posts are filtered to portrait/landscape art (falling back to any sized post if none
  match), so a rotated display gets artwork composed for it rather than a heavy crop. Set
  `PerMonitorWallpaper: false` to instead fetch one image sized to the first monitor and apply it to
  all displays.
- **Light/dark theme matching**: reads Windows' own theme setting
  (`HKCU\...\Themes\Personalize\SystemUsesLightTheme`) and, when enabled, biases the Wallhaven query
  toward matching dominant colors and checks up to 6 candidates' thumbnails for actual average
  brightness before downloading the full-res image, picking the first one within the configured
  threshold (or the closest one seen, if none qualify — it never fails a run over this). Providers
  without a color query (Konachan/Yande.re/Picsum) are matched by thumbnail brightness only.
- **Accent color**: Windows has a built-in "Automatically pick an accent color from my background"
  setting (Settings > Personalization > Colors). We just flip that registry switch on
  (`HKCU\...\Themes\Personalize\AutoColorization`) — Windows recomputes the accent color itself every
  time the wallpaper changes, so there's no color-extraction code here. This is a single system-wide
  color, not per-monitor.
- **Display changes**: in `--watch` mode the process hosts a hidden window that listens for
  `WM_DISPLAYCHANGE` and for monitor-device `WM_DEVICECHANGE` events. Hotplug arrives as a burst of
  messages, so a 2-second debounce coalesces them into one update; the full fetch/crop/set pass then
  runs again against the new monitor set (so a newly connected display gets a wallpaper sized and
  oriented for it, and the remaining displays get fresh images too). If the layout changes again
  while an update is still running, the watcher compares nothing — it simply runs one more pass, so
  a rotation or arrangement change that lands mid-fetch still ends with the right images.
  Display-change updates run on the STA UI thread, matching the one-shot path, because
  `IDesktopWallpaper.GetMonitorRECT` fails from MTA threads.
- **Startup**: a `HKCU\...\CurrentVersion\Run` entry, not a Task Scheduler task. Task Scheduler's
  per-user `ONLOGON` task creation is blocked by policy on some machines (confirmed on this one:
  `schtasks /Create` returns Access Denied even for a non-elevated, `/RL LIMITED` task); the registry
  Run key only touches `HKCU` and always works. The entry launches `--watch`, so the listener is
  alive for the whole session. No artificial startup delay is needed — the retry/backoff below
  already covers "network isn't up yet right after logon", and if the first pass still fails the
  watcher stays alive and tries again on the next display change.
- **No internet**: transient failures (DNS/connect/timeout) trigger exponential backoff
  (`BaseDelaySeconds * 2^attempt`, so 5s/10s/20s/40s/80s by default) up to `MaxRetries` attempts, then
  the process exits with a non-zero code and logs why. It does not retry forever.

## Playnite

Playnite doesn't read the OS desktop wallpaper — it has no built-in "use my wallpaper" toggle. Some
fullscreen themes (Darkbird, Stardust, and similar) do support pointing at a static custom background
image file in their own theme settings. If you set `PlayniteBackgroundPath` in the config to that
theme's expected file path, WallpaperFetcher will overwrite it with the same image it used for your
primary monitor after every run. This is best-effort and depends entirely on which theme you have
installed — check your theme's settings/docs for whether (and where) it accepts a custom background.
