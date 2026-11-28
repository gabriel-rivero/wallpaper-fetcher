// Entry point: --install/--uninstall manage the logon startup entry; default/--run does one
// fetch-and-set pass (per-monitor wallpapers, accent color, optional Playnite background copy),
// acquiring the image from the first of several wallpaper providers that answers.
// --watch does an initial pass and then keeps running, re-running it whenever a monitor is
// connected/disconnected or the display layout changes; this is what the logon entry launches.
// [STAThread] is required: IDesktopWallpaper.GetMonitorRECT fails with E_FAIL from an MTA thread.
using System.Windows.Forms;
using WallpaperFetcher.Providers;

namespace WallpaperFetcher;

public static class Program
{
    private const string WatchMutexName = @"Local\WallpaperFetcher.Watch";

    // Set when a display change arrives while an update is already running, so the update loop
    // does one more pass after the current one instead of dropping the change.
    private static int _rerunRequested;

    [STAThread]
    public static int Main(string[] args) => RunAsync(args).GetAwaiter().GetResult();

    private static async Task<int> RunAsync(string[] args)
    {
        if (args.Contains("--install"))
        {
            StartupManager.Install();
            return 0;
        }

        if (args.Contains("--uninstall"))
        {
            StartupManager.Uninstall();
            return 0;
        }

        return args.Contains("--watch")
            ? await WatchAsync(args)
            : await ApplyOnceAsync(args);
    }

    private static Task<int> WatchAsync(string[] args)
    {
        // The logon entry and a manual launch must not fight over the wallpaper/COM state.
        using var singleInstance = new Mutex(initiallyOwned: false, WatchMutexName);
        if (!singleInstance.WaitOne(0))
        {
            Logger.Log("Another WallpaperFetcher watch process is already running; exiting.");
            return Task.FromResult(0);
        }

        Logger.Log("=== WallpaperFetcher watch mode started ===");

        using var watcher = new DisplayChangeWatcher();
        using var gate = new SemaphoreSlim(1, 1);
        watcher.DisplaysChanged += () => _ = UpdateWallpapersAsync(args, gate);

        // Start the first pass from inside the message loop: Application.Run installs the WinForms
        // synchronization context, so every await in the apply path resumes on this STA thread
        // (COM calls such as GetMonitorRECT fail when made from the thread pool's MTA threads).
        var firstPass = new System.Windows.Forms.Timer { Interval = 100 };
        firstPass.Tick += async (_, _) =>
        {
            firstPass.Stop();
            firstPass.Dispose();
            await UpdateWallpapersAsync(args, gate);
        };
        firstPass.Start();

        Logger.Log("Watching for monitor connect/disconnect and display changes...");
        Application.Run();
        Logger.Log("=== WallpaperFetcher watch mode stopped ===");
        return Task.FromResult(0);
    }

    private static async Task UpdateWallpapersAsync(string[] args, SemaphoreSlim gate)
    {
        if (!await gate.WaitAsync(0))
        {
            Interlocked.Exchange(ref _rerunRequested, 1);
            Logger.Log("A wallpaper update is already running; it will run once more when it finishes.");
            return;
        }

        try
        {
            do
            {
                Interlocked.Exchange(ref _rerunRequested, 0);
                await ApplyOnceAsync(args);
            }
            while (Interlocked.Exchange(ref _rerunRequested, 0) == 1);
        }
        catch (Exception ex)
        {
            Logger.Log($"Wallpaper update failed: {ex}");
        }
        finally
        {
            gate.Release();
        }
    }

    private static async Task<int> ApplyOnceAsync(string[] args)
    {
        var config = AppConfig.LoadOrCreate();

        var categoryOverride = GetArgValue(args, "--category");
        if (!string.IsNullOrWhiteSpace(categoryOverride))
            config.Category = categoryOverride;

        Logger.Log("=== WallpaperFetcher run started ===");

        using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(20) };
        http.DefaultRequestHeaders.UserAgent.ParseAdd("WallpaperFetcher/1.0");

        var providerChain = new WallpaperProviderChain(http, config);
        var wallpaperService = new WallpaperService();

        Logger.Log($"Wallpaper providers (in order): {string.Join(", ", providerChain.ProviderNames)}" +
            (config.HedgeProviders ? " [hedged]" : ""));

        try
        {
            var monitors = wallpaperService.GetMonitors();
            if (monitors.Count == 0)
            {
                Logger.Log("No monitors detected via IDesktopWallpaper; aborting.");
                return 1;
            }

            Logger.Log($"Detected {monitors.Count} monitor(s): " +
                string.Join(", ", monitors.Select(m => $"[{m.Index}] {m.Width}x{m.Height}")));

            string? primaryImagePath;

            if (config.PerMonitorWallpaper && monitors.Count > 1)
            {
                primaryImagePath = null;
                foreach (var monitor in monitors)
                {
                    var imagePath = await FetchAndPrepareAsync(monitor.Width, monitor.Height, monitor.Index, config, providerChain, http);
                    wallpaperService.SetWallpaper(monitor.DeviceId, imagePath);
                    Logger.Log($"Set wallpaper for monitor {monitor.Index} ({monitor.Width}x{monitor.Height}).");
                    primaryImagePath ??= imagePath;
                }
            }
            else
            {
                var primary = monitors[0];
                var imagePath = await FetchAndPrepareAsync(primary.Width, primary.Height, 0, config, providerChain, http);
                wallpaperService.SetWallpaperForAll(imagePath);
                Logger.Log($"Set wallpaper for all {monitors.Count} monitor(s) using a {primary.Width}x{primary.Height} image.");
                primaryImagePath = imagePath;
            }

            if (config.AutoAccentColor)
                AccentColorManager.EnsureAutoAccentEnabled();

            if (primaryImagePath is not null)
                PlayniteIntegration.Apply(primaryImagePath, config.PlayniteBackgroundPath);

            Logger.Log("=== WallpaperFetcher run completed successfully ===");
            return 0;
        }
        catch (RetryExhaustedException ex)
        {
            Logger.Log($"Giving up: no wallpaper provider succeeded after retries ({ex.InnerException?.Message}).");
            return 2;
        }
        catch (Exception ex)
        {
            Logger.Log($"Unhandled error: {ex}");
            return 1;
        }
    }

    private static string? GetArgValue(string[] args, string name)
    {
        var idx = Array.IndexOf(args, name);
        return idx >= 0 && idx + 1 < args.Length ? args[idx + 1] : null;
    }

    private static async Task<string> FetchAndPrepareAsync(
        int width, int height, int monitorIndex, AppConfig config, WallpaperProviderChain chain, HttpClient http)
    {
        var category = config.ResolveCategory();
        if (category == WallpaperCategory.Random)
            category = Random.Shared.Next(2) == 0 ? WallpaperCategory.Anime : WallpaperCategory.Games;

        ThemeMode? themeMode = config.MatchWallpaperToTheme ? ThemeDetector.GetCurrentMode() : null;
        if (themeMode is not null)
            Logger.Log($"Windows theme is {themeMode}; biasing wallpaper search toward a matching image.");

        var orientation = width > height ? WallpaperOrientation.Landscape
            : height > width ? WallpaperOrientation.Portrait
            : WallpaperOrientation.Square;
        Logger.Log($"Fetching {category} wallpaper for monitor {monitorIndex} " +
            $"({width}x{height}, {orientation.ToString().ToLowerInvariant()}).");

        var query = new WallpaperQuery(category, width, height, themeMode, orientation);
        var candidate = await chain.GetWallpaperAsync(
            query, config.DarkModeMaxBrightness, config.LightModeMinBrightness, http,
            config.MaxRetries, TimeSpan.FromSeconds(config.BaseDelaySeconds), CancellationToken.None);

        var rawPath = Path.Combine(AppConfig.CacheDir, $"raw_{monitorIndex}{Path.GetExtension(candidate.ImageUrl)}");
        var bytes = await RetryPolicy.RunWithBackoffAsync(
            () => http.GetByteArrayAsync(candidate.ImageUrl),
            maxAttempts: config.MaxRetries,
            baseDelay: TimeSpan.FromSeconds(config.BaseDelaySeconds),
            onRetry: (attempt, ex, delay) => Logger.Log(
                $"Image download attempt {attempt}/{config.MaxRetries} failed ({ex.GetType().Name}: {ex.Message}). Retrying in {delay.TotalSeconds:0}s..."),
            ct: CancellationToken.None);
        await File.WriteAllBytesAsync(rawPath, bytes);

        var finalPath = Path.Combine(AppConfig.CacheDir, $"monitor_{monitorIndex}.jpg");
        ImageProcessor.CropResizeToFill(rawPath, finalPath, width, height);
        File.Delete(rawPath);

        Logger.Log($"Fetched {category} wallpaper (id={candidate.Id}, source={candidate.ProviderName}) for monitor {monitorIndex}.");
        return finalPath;
    }
}
