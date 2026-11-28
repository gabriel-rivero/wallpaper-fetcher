// Hidden message-only-ish window that raises DisplaysChanged when the display configuration changes:
// WM_DISPLAYCHANGE (resolution/monitor layout) and WM_DEVICECHANGE for the monitor device interface
// (physical connect/disconnect). Events are debounced because hotplug produces a burst of messages
// before Windows has finished reconfiguring the desktop and IDesktopWallpaper's monitor list.
// The debounce timer is a WinForms timer, so DisplaysChanged is raised on the UI (STA) thread.
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace WallpaperFetcher;

public sealed class DisplayChangeWatcher : NativeWindow, IDisposable
{
    private const int WM_DISPLAYCHANGE = 0x007E;
    private const int WM_DEVICECHANGE = 0x0219;

    private const int DBT_DEVICEARRIVAL = 0x8000;
    private const int DBT_DEVICEREMOVECOMPLETE = 0x8004;
    private const int DBT_DEVTYP_DEVICEINTERFACE = 5;

    // GUID_DEVINTERFACE_MONITOR: lets us ignore unrelated device-interface arrivals (USB sticks, HID, ...).
    private static readonly Guid MonitorInterfaceClass = new("E6F07B5F-EE97-4A90-B076-33F57BF4EAA7");

    private readonly System.Windows.Forms.Timer _debounceTimer;
    private bool _updatePending;

    public event Action? DisplaysChanged;

    public DisplayChangeWatcher(int debounceMilliseconds = 2000)
    {
        _debounceTimer = new System.Windows.Forms.Timer { Interval = debounceMilliseconds };
        _debounceTimer.Tick += (_, _) =>
        {
            _debounceTimer.Stop();
            _updatePending = false;
            DisplaysChanged?.Invoke();
        };

        CreateHandle(new CreateParams
        {
            Caption = "WallpaperFetcherDisplayListener",
            Style = 0,
            ExStyle = 0,
            Parent = IntPtr.Zero,
        });
    }

    protected override void WndProc(ref Message m)
    {
        switch (m.Msg)
        {
            case WM_DISPLAYCHANGE:
                ScheduleUpdate("display change");
                break;

            case WM_DEVICECHANGE when IsMonitorDeviceEvent(m.WParam, m.LParam):
                ScheduleUpdate("monitor connected/disconnected");
                break;
        }

        base.WndProc(ref m);
    }

    private void ScheduleUpdate(string reason)
    {
        if (!_updatePending)
        {
            _updatePending = true;
            Logger.Log($"Detected {reason}; updating wallpapers in {_debounceTimer.Interval} ms (waiting for the display layout to settle).");
        }

        // Restart the countdown so the burst of hotplug messages coalesces into one update.
        _debounceTimer.Stop();
        _debounceTimer.Start();
    }

    private static bool IsMonitorDeviceEvent(IntPtr wParam, IntPtr lParam)
    {
        var eventType = wParam.ToInt32();
        if (eventType is not (DBT_DEVICEARRIVAL or DBT_DEVICEREMOVECOMPLETE) || lParam == IntPtr.Zero)
            return false;

        var header = Marshal.PtrToStructure<DevBroadcastHeader>(lParam);
        if (header.DeviceType != DBT_DEVTYP_DEVICEINTERFACE)
            return false;

        var iface = Marshal.PtrToStructure<DevBroadcastDeviceInterface>(lParam);
        return iface.ClassGuid == MonitorInterfaceClass;
    }

    public void Dispose()
    {
        _debounceTimer.Stop();
        _debounceTimer.Dispose();
        DestroyHandle();
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct DevBroadcastHeader
    {
        public int Size;
        public int DeviceType;
        public int Reserved;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct DevBroadcastDeviceInterface
    {
        public int Size;
        public int DeviceType;
        public int Reserved;
        public Guid ClassGuid;
    }
}
