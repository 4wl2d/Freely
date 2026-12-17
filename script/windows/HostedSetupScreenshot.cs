using System;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;

namespace Freely.InstalledTests
{
    public sealed class HostedSetupScreenshot
    {
        private const uint ClientOnly = 0x1;
        private const uint RenderFullContent = 0x2;
        private const uint WmClose = 0x10;
        private const uint WaitTimeout = 0x102;
        private static readonly IntPtr PerMonitorAwareV2 = new IntPtr(-4);

        public int Width { get; }
        public int Height { get; }
        public byte[] Png { get; }

        private HostedSetupScreenshot(int width, int height, byte[] png)
        {
            Width = width;
            Height = height;
            Png = png;
        }

        public static HostedSetupScreenshot Capture(Process panel, IntPtr window)
        {
            SafeProcessHandle process = panel.SafeHandle;
            int pid = panel.Id;
            // PrintWindow asks the target to render synchronously. The worker never
            // publishes files, including if the caller times out and closes its Job.
            return Task.Run(() => CaptureClient(process, pid, window))
                .WaitAsync(TimeSpan.FromSeconds(7)).GetAwaiter().GetResult();
        }

        public static void PostClose(Process panel, IntPtr window)
        {
            VerifyWindow(panel.SafeHandle, panel.Id, window);
            // A fixture window is disabled to keep it read-only. CloseMainWindow rejects it.
            if (!PostMessageW(window, WmClose, UIntPtr.Zero, IntPtr.Zero))
            {
                throw new InvalidOperationException("Could not post Close to the exact Freely fixture window.");
            }
        }

        public sealed class PrivacySample
        {
            public uint? Affinity { get; internal set; }
            public string Desktop { get; internal set; } = "unavailable";
            public string PrintWindowClient { get; internal set; } = "unavailable";
            public int BackgroundMatches { get; internal set; }
            public int? ForegroundMatches { get; internal set; }
            public int? UnchangedWithForeground { get; internal set; }
            public int Samples { get; internal set; }
        }

        // Only used on the hosted unavailable-source meeting. Never return pixels from the desktop.
        public static PrivacySample MeasurePrivacy(Process panel, IntPtr window)
        {
            SafeProcessHandle process = panel.SafeHandle;
            int pid = panel.Id;
            return Task.Run(() =>
            {
                IntPtr oldDpi = SetThreadDpiAwarenessContext(PerMonitorAwareV2);
                if (oldDpi == IntPtr.Zero) throw new InvalidOperationException("Missing screenshot DPI context.");
                try
                {
                    VerifyWindow(process, pid, window);
                    Rectangle bounds = ClientBounds(window);
                    var sample = new PrivacySample();
                    // The readback API isn't available for every window style.
                    if (GetWindowDisplayAffinity(window, out uint affinity)) sample.Affinity = affinity;
                    MeasureDesktop(window, bounds, sample);
                    // PrintWindow asks Freely to render. Report this distinct path even when
                    // the compositor omits the window from desktop screenshots.
                    using (var image = new Bitmap(bounds.Width, bounds.Height, PixelFormat.Format32bppRgb))
                    {
                        if (PrintClient(window, image)) sample.PrintWindowClient = HasContent(image) ? "detail" : "noDetail";
                    }
                    VerifyWindow(process, pid, window);
                    return sample;
                }
                finally { SetThreadDpiAwarenessContext(oldDpi); }
            }).WaitAsync(TimeSpan.FromSeconds(7)).GetAwaiter().GetResult();
        }

        private static void MeasureDesktop(IntPtr window, Rectangle bounds, PrivacySample sample)
        {
            // A two-tone underlay distinguishes omission from a blank rectangle,
            // a failed read or a hidden window. Neither half can activate.
            const uint blackRect = 4, whiteRect = 6;
            // STATIC paints these styles using the current window frame and
            // background colors, which need not be pure black and white.
            Color dark = SystemColor(6), light = SystemColor(5);
            if (Near(dark, light)) { sample.Desktop = "indistinctMarker"; return; }
            int half = Math.Min(256, bounds.Width / 2 - 12);
            int height = Math.Min(160, bounds.Height - 24);
            var origin = new Point(bounds.Width / 2 - half, (bounds.Height - height) / 2);
            if (!ClientToScreen(window, ref origin)) throw new InvalidOperationException("No client origin.");
            var area = new Rectangle(origin.X, origin.Y, half * 2, height);
            IntPtr left = IntPtr.Zero, right = IntPtr.Zero;
            try
            {
                // Only the pinned test window on a disposable hosted desktop.
                // Bring it above other windows without changing focus or size.
                const uint noSizeMoveOrActivate = 0x13;
                if (!SetWindowPos(window, IntPtr.Zero, 0, 0, 0, 0, noSizeMoveOrActivate))
                {
                    sample.Desktop = "placementUnavailable";
                    return;
                }
                left = PlaceUnderlay(window, area.X, area.Y, half, height, blackRect);
                right = PlaceUnderlay(window, area.X + half, area.Y, half, height, whiteRect);
                Thread.Sleep(100);
                if (DwmFlush() < 0) { sample.Desktop = "noComposition"; return; }
                if (!Unobscured(window, area)) { sample.Desktop = "obscured"; return; }
                using (var image = ReadDesktop(area))
                {
                    if (image == null) return;
                    if (!Unobscured(window, area)) { sample.Desktop = "obscured"; return; }
                    sample.BackgroundMatches = CountMatches(image, dark, light, sample);
                    sample.Desktop = sample.BackgroundMatches == sample.Samples ? "underlay" :
                        (HasContent(image) ? "detail" : "noDetail");

                    // A disconnected desktop can return a detailed but static
                    // image. Reverse the marker and put it ABOVE the client
                    // to check that BitBlt actually sees these windows.
                    IntPtr topmost = new IntPtr(-1);
                    const uint noSizeOrActivate = 0x11;
                    var first = new Rectangle(area.X, area.Y, half, height);
                    var second = new Rectangle(area.X + half, area.Y, half, height);
                    if (!SetWindowPos(right, topmost, first.X, first.Y, 0, 0, noSizeOrActivate) ||
                        !SetWindowPos(left, topmost, second.X, second.Y, 0, 0, noSizeOrActivate)) return;
                    Thread.Sleep(100);
                    if (DwmFlush() < 0 || !Unobscured(right, first) || !Unobscured(left, second)) return;
                    using (var foreground = ReadDesktop(area))
                    {
                        if (foreground == null || !Unobscured(right, first) || !Unobscured(left, second)) return;
                        sample.ForegroundMatches = CountMatches(foreground, light, dark, sample, image);
                    }
                }
            }
            finally
            {
                if (right != IntPtr.Zero) DestroyWindow(right);
                if (left != IntPtr.Zero) DestroyWindow(left);
            }
        }

        private static int CountMatches(Bitmap image, Color left, Color right, PrivacySample sample,
            Bitmap previous = null)
        {
            int matches = 0, unchanged = 0, count = 0;
            for (int row = 1; row < 16; row += 2)
            {
                for (int column = 1; column < 32; column += 2)
                {
                    int x = image.Width * column / 32, y = image.Height * row / 16;
                    Color pixel = image.GetPixel(x, y);
                    count++;
                    if (Near(pixel, column < 16 ? left : right)) matches++;
                    if (previous != null && pixel == previous.GetPixel(x, y)) unchanged++;
                }
            }
            if (previous == null) sample.Samples = count;
            else sample.UnchangedWithForeground = unchanged;
            return matches;
        }

        private static Bitmap ReadDesktop(Rectangle area)
        {
            var image = new Bitmap(area.Width, area.Height, PixelFormat.Format32bppRgb);
            bool copied = false;
            try
            {
                using (Graphics graphics = Graphics.FromImage(image))
                {
                    IntPtr screen = GetDC(IntPtr.Zero);
                    if (screen == IntPtr.Zero) return null;
                    try
                    {
                        IntPtr dc = graphics.GetHdc();
                        try
                        {
                            const uint sourceCopy = 0x00CC0020, captureBlt = 0x40000000;
                            copied = BitBlt(dc, 0, 0, area.Width, area.Height, screen, area.X, area.Y,
                                sourceCopy | captureBlt);
                        }
                        finally { graphics.ReleaseHdc(dc); }
                    }
                    finally { ReleaseDC(IntPtr.Zero, screen); }
                }
                return copied ? image : null;
            }
            finally { if (!copied) image.Dispose(); }
        }

        private static Color SystemColor(int index)
        {
            uint color = GetSysColor(index);
            return Color.FromArgb((byte)color, (byte)(color >> 8), (byte)(color >> 16));
        }

        private static bool Near(Color a, Color b) => Math.Abs(a.R - b.R) <= 8 &&
            Math.Abs(a.G - b.G) <= 8 && Math.Abs(a.B - b.B) <= 8;

        private static bool Unobscured(IntPtr window, Rectangle area)
        {
            // A hosted desktop can have no input surface for WindowFromPoint.
            // Verify the entire sampled rectangle and the actual stacking order
            // before and after the read. Never record or return desktop pixels.
            if (!IsWindowVisible(window) || !GetWindowRect(window, out Rect target) ||
                !Rectangle.FromLTRB(target.Left, target.Top, target.Right, target.Bottom).Contains(area))
                return false;
            const uint previous = 3; // GW_HWNDPREV
            IntPtr above = window;
            for (int i = 0; i < 256; i++)
            {
                above = GetWindow(above, previous);
                if (above == IntPtr.Zero) return true;
                if (!IsWindowVisible(above)) continue;
                if (!GetWindowRect(above, out Rect frame) ||
                    Rectangle.FromLTRB(frame.Left, frame.Top, frame.Right, frame.Bottom).IntersectsWith(area))
                    return false;
            }
            return false;
        }

        private static IntPtr PlaceUnderlay(IntPtr window, int x, int y, int width, int height, uint style)
        {
            const uint noActivateTool = 0x08000080, disabledPopup = 0x88000000, showWithoutActivation = 0x50;
            IntPtr handle = CreateWindowExW(noActivateTool, "STATIC", null, disabledPopup | style,
                x, y, width, height, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
            if (handle == IntPtr.Zero || !SetWindowPos(handle, window, x, y, width, height, showWithoutActivation)
                || !UpdateWindow(handle))
            {
                if (handle != IntPtr.Zero) DestroyWindow(handle);
                throw new InvalidOperationException("Could not set up the capture test background.");
            }
            return handle;
        }

        private static bool PrintClient(IntPtr window, Bitmap image)
        {
            using (Graphics graphics = Graphics.FromImage(image))
            {
                IntPtr dc = graphics.GetHdc();
                try { return PrintWindow(window, dc, ClientOnly | RenderFullContent); }
                finally { graphics.ReleaseHdc(dc); }
            }
        }

        private static HostedSetupScreenshot CaptureClient(SafeProcessHandle process, int pid, IntPtr window)
        {
            IntPtr oldDpi = SetThreadDpiAwarenessContext(PerMonitorAwareV2);
            if (oldDpi == IntPtr.Zero)
            {
                throw new InvalidOperationException("Could not set the screenshot thread DPI context.");
            }
            try
            {
                var deadline = Stopwatch.StartNew();
                var bounds = Rectangle.Empty;
                int attempts = 0;
                int successfulPrints = 0;
                int stablePrints = 0;
                do
                {
                    VerifyWindow(process, pid, window);
                    bounds = ClientBounds(window);
                    using (var image = new Bitmap(bounds.Width, bounds.Height, PixelFormat.Format32bppRgb))
                    {
                        bool printed = PrintClient(window, image);
                        attempts++;
                        if (printed) successfulPrints++;
                        VerifyWindow(process, pid, window);
                        bool stable = printed && ClientBounds(window) == bounds;
                        if (stable) stablePrints++;
                        if (stable && HasContent(image))
                        {
                            using (var encoded = new MemoryStream())
                            {
                                image.Save(encoded, ImageFormat.Png);
                                VerifyWindow(process, pid, window);
                                return new HostedSetupScreenshot(bounds.Width, bounds.Height, encoded.ToArray());
                            }
                        }
                    }
                    Thread.Sleep(100);
                }
                while (deadline.Elapsed < TimeSpan.FromSeconds(5));
                throw new InvalidDataException(
                    $"The verified Freely client returned no rendered image " +
                    $"({successfulPrints}/{attempts} PrintWindow calls succeeded, " +
                    $"{stablePrints} kept their dimensions; last client {bounds.Width}x{bounds.Height}).");
            }
            finally
            {
                SetThreadDpiAwarenessContext(oldDpi);
            }
        }

        private static void VerifyWindow(SafeProcessHandle process, int pid, IntPtr window)
        {
            if (window == IntPtr.Zero || GetProcessId(process) != (uint)pid ||
                WaitForSingleObject(process, 0) != WaitTimeout ||
                GetWindowThreadProcessId(window, out uint owner) == 0 || owner != (uint)pid ||
                !IsWindowVisible(window))
            {
                throw new InvalidOperationException("The screenshot's exact visible Freely window was lost.");
            }
        }

        private static Rectangle ClientBounds(IntPtr window)
        {
            if (!GetClientRect(window, out Rect rect) || rect.Left != 0 || rect.Top != 0 ||
                rect.Right < 64 || rect.Bottom < 64 || rect.Right > 4096 || rect.Bottom > 4096)
            {
                throw new InvalidOperationException("The Freely client did not have valid screenshot dimensions.");
            }
            return new Rectangle(0, 0, rect.Right, rect.Bottom);
        }

        private static bool HasContent(Bitmap image)
        {
            var bounds = new Rectangle(0, 0, image.Width, image.Height);
            BitmapData pixels = image.LockBits(bounds, ImageLockMode.ReadOnly, PixelFormat.Format32bppRgb);
            try
            {
                return HasInteriorContrast(pixels.Scan0, image.Width, image.Height, pixels.Stride);
            }
            finally
            {
                image.UnlockBits(pixels);
            }
        }

        private static bool HasInteriorContrast(IntPtr scan0, int width, int height, int stride)
        {
            // Read only the sampled rows. Copying every pixel on each paint
            // retry would allocate up to 64 MiB per frame for this check alone.
            int rowSize = checked(width * 4);
            if (Math.Abs(stride) < rowSize) return false;
            var row = new byte[rowSize];
            // Ignore the window perimeter and slowly changing backgrounds. Look for
            // high-contrast local detail on several interior rows.
            int rowsWithDetail = 0;
            for (int y = 8; y < height - 8; y += 2)
            {
                Marshal.Copy(IntPtr.Add(scan0, y * stride), row, 0, rowSize);
                int edges = 0;
                for (int x = 8; x < width - 10; x += 2)
                {
                    int first = x * 4;
                    int next = first + 8;
                    int difference = Math.Abs(row[first] - row[next]) +
                        Math.Abs(row[first + 1] - row[next + 1]) +
                        Math.Abs(row[first + 2] - row[next + 2]);
                    if (difference >= 72 && ++edges >= 4) break;
                }
                if (edges >= 4 && ++rowsWithDetail >= 8)
                {
                    return true;
                }
            }
            return false;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct Rect
        {
            public int Left, Top, Right, Bottom;
        }

        [DllImport("user32.dll")]
        private static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll")]
        private static extern bool GetWindowDisplayAffinity(IntPtr window, out uint affinity);
        [DllImport("user32.dll")]
        private static extern bool ClientToScreen(IntPtr window, ref Point location);
        [DllImport("user32.dll")]
        private static extern IntPtr GetWindow(IntPtr window, uint command);
        [DllImport("user32.dll")]
        private static extern bool GetWindowRect(IntPtr window, out Rect bounds);
        [DllImport("user32.dll")]
        private static extern uint GetSysColor(int index);
        [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        private static extern IntPtr CreateWindowExW(uint extended, string type, string title, uint style,
            int x, int y, int width, int height, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr param);
        [DllImport("user32.dll")]
        private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
        [DllImport("user32.dll")]
        private static extern bool UpdateWindow(IntPtr window);
        [DllImport("user32.dll")]
        private static extern bool DestroyWindow(IntPtr window);
        [DllImport("user32.dll")]
        private static extern IntPtr GetDC(IntPtr window);
        [DllImport("user32.dll")]
        private static extern int ReleaseDC(IntPtr window, IntPtr dc);
        [DllImport("gdi32.dll")]
        private static extern bool BitBlt(IntPtr dest, int x, int y, int width, int height,
            IntPtr source, int sourceX, int sourceY, uint operation);
        [DllImport("dwmapi.dll")]
        private static extern int DwmFlush();
        [DllImport("user32.dll")]
        private static extern bool PrintWindow(IntPtr window, IntPtr target, uint flags);
        [DllImport("user32.dll")]
        private static extern bool GetClientRect(IntPtr window, out Rect rect);
        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
        [DllImport("user32.dll")]
        private static extern bool IsWindowVisible(IntPtr window);
        [DllImport("user32.dll", ExactSpelling = true)]
        private static extern bool PostMessageW(IntPtr window, uint message, UIntPtr wParam, IntPtr lParam);
        [DllImport("kernel32.dll")]
        private static extern uint GetProcessId(SafeProcessHandle process);
        [DllImport("kernel32.dll")]
        private static extern uint WaitForSingleObject(SafeProcessHandle handle, uint milliseconds);
    }
}
