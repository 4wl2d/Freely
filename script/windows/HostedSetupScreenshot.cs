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
                        bool printed;
                        using (Graphics graphics = Graphics.FromImage(image))
                        {
                            IntPtr dc = graphics.GetHdc();
                            try
                            {
                                printed = PrintWindow(window, dc, ClientOnly | RenderFullContent);
                            }
                            finally
                            {
                                graphics.ReleaseHdc(dc);
                            }
                        }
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
                int rowSize = Math.Abs(pixels.Stride);
                if (rowSize < image.Width * 4)
                {
                    return false;
                }
                var bytes = new byte[rowSize * image.Height];
                for (int y = 0; y < image.Height; y++)
                {
                    Marshal.Copy(IntPtr.Add(pixels.Scan0, y * pixels.Stride), bytes, y * rowSize, rowSize);
                }
                return HasInteriorContrast(bytes, image.Width, image.Height, rowSize);
            }
            finally
            {
                image.UnlockBits(pixels);
            }
        }

        private static bool HasInteriorContrast(byte[] pixels, int width, int height, int stride)
        {
            // Ignore the window perimeter and slowly changing backgrounds. Look for
            // high-contrast local detail on several interior rows.
            int rowsWithDetail = 0;
            for (int y = 8; y < height - 8; y += 2)
            {
                int edges = 0;
                for (int x = 8; x < width - 10; x += 2)
                {
                    int first = y * stride + x * 4;
                    int next = first + 8;
                    int difference = Math.Abs(pixels[first] - pixels[next]) +
                        Math.Abs(pixels[first + 1] - pixels[next + 1]) +
                        Math.Abs(pixels[first + 2] - pixels[next + 2]);
                    if (difference >= 72)
                    {
                        edges++;
                    }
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
