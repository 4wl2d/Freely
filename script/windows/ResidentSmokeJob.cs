using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

namespace Freely.InstalledTests
{
    // Owns only processes created for this test. Attach each suspended process
    // before it can launch anything and keep the kill-on-close Job for cleanup.
    public sealed class ResidentSmokeJob : IDisposable
    {
        private const uint CreateSuspended = 0x00000004;
        private const uint KillOnJobClose = 0x00002000;
        private const int BasicProcessIdList = 3;
        private const int ExtendedLimitInformation = 9;
        private const int ProcessCapacity = 64;
        private const string HostedSurfaceArguments =
            "--exact windows_app::surface_fixture::hosted_surface_fixture --ignored --test-threads=1";
        private readonly SafeWaitHandle job;

        public ResidentSmokeJob()
        {
            job = CreateJobObjectW(IntPtr.Zero, null);
            if (job.IsInvalid)
            {
                throw LastError();
            }
            var limits = new ExtendedLimits();
            limits.Basic.LimitFlags = KillOnJobClose;
            if (!SetInformationJobObject(job, ExtendedLimitInformation, ref limits,
                (uint)Marshal.SizeOf<ExtendedLimits>()))
            {
                var error = LastError();
                job.Dispose();
                throw error;
            }
        }

        public Process StartHostedSurface(string executable, string directory)
        {
            return Start(executable, HostedSurfaceArguments, directory);
        }

        public Process Start(string executable, string argument, string directory)
        {
            // The caller has already pinned the installed or fixture executable.
            // These are fixed internal test commands.
            if (argument != "" && argument != "--resident-panel" &&
                argument != "--end-display-share" && argument != "--show" &&
                argument != HostedSurfaceArguments)
            {
                throw new ArgumentException("Unexpected resident smoke command.", nameof(argument));
            }
            return StartInJob(executable, argument, directory);
        }

        public Process StartHostedInstalledSmoke(string executable, string directory, string architecture)
        {
            if (!Path.IsPathFullyQualified(executable) ||
                !string.Equals(Path.GetFileName(executable), "pwsh.exe", StringComparison.OrdinalIgnoreCase) ||
                !Path.IsPathFullyQualified(directory) || directory.Contains("\"") ||
                (architecture != "x64" && architecture != "arm64"))
            {
                throw new ArgumentException("Invalid hosted installed smoke command.");
            }
            string script = Path.Combine(directory, "script", "windows", "Test-HostedInstalled.ps1");
            return StartInJob(executable,
                "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File \"" + script + "\" -Architecture " +
                architecture + " -Worker", directory);
        }

        private Process StartInJob(string executable, string argument, string directory)
        {
            var command = new StringBuilder("\"" + executable + "\"");
            if (argument.Length != 0)
            {
                command.Append(' ').Append(argument);
            }
            var startup = new StartupInfo();
            startup.Size = (uint)Marshal.SizeOf<StartupInfo>();
            ProcessInfo native;
            if (!CreateProcessW(executable, command, IntPtr.Zero, IntPtr.Zero, false,
                CreateSuspended, IntPtr.Zero, directory, ref startup, out native))
            {
                throw LastError();
            }

            Process process = null;
            try
            {
                if (!AssignProcessToJobObject(job, native.Process))
                {
                    throw LastError();
                }
                process = Process.GetProcessById(checked((int)native.ProcessId));
                // Pin the .NET Process to the original PID before resuming it.
                if (process.Handle == IntPtr.Zero)
                {
                    throw new InvalidOperationException("Missing handle for the suspended process.");
                }
                uint previousSuspendCount = ResumeThread(native.Thread);
                if (previousSuspendCount == uint.MaxValue)
                {
                    throw LastError();
                }
                if (previousSuspendCount != 1)
                {
                    throw new InvalidOperationException("Unexpected suspension state for the test process.");
                }
                return process;
            }
            catch
            {
                // Assignment might have failed. This handle is still the exact
                // suspended process created above, never a search by name.
                TerminateProcess(native.Process, 1);
                WaitForSingleObject(native.Process, 2000);
                if (process != null) process.Dispose();
                throw;
            }
            finally
            {
                CloseHandle(native.Thread);
                CloseHandle(native.Process);
            }
        }

        public int[] ProcessIds()
        {
            // JOBOBJECT_BASIC_PROCESS_ID_LIST has two DWORDs then ULONG_PTRs.
            int size = checked(8 + ProcessCapacity * IntPtr.Size);
            IntPtr list = Marshal.AllocHGlobal(size);
            try
            {
                if (!QueryInformationJobObject(job, BasicProcessIdList, list,
                    (uint)size, IntPtr.Zero))
                {
                    throw LastError();
                }
                int assigned = Marshal.ReadInt32(list, 0);
                int returned = Marshal.ReadInt32(list, 4);
                if (returned != assigned || returned < 0 || returned > ProcessCapacity)
                {
                    throw new InvalidOperationException("Incomplete resident smoke Job inventory.");
                }
                var ids = new int[returned];
                for (int i = 0; i < returned; i++)
                {
                    ids[i] = checked((int)Marshal.ReadIntPtr(list, 8 + i * IntPtr.Size).ToInt64());
                }
                return ids;
            }
            finally
            {
                Marshal.FreeHGlobal(list);
            }
        }

        public void Dispose()
        {
            job.Dispose();
        }

        public void Stop()
        {
            if (ProcessIds().Length == 0) return;
            if (!TerminateJobObject(job, 1))
            {
                throw LastError();
            }
            var deadline = Stopwatch.StartNew();
            while (ProcessIds().Length != 0)
            {
                if (deadline.Elapsed >= TimeSpan.FromSeconds(10))
                {
                    throw new TimeoutException("Resident smoke Job still contains a process.");
                }
                Thread.Sleep(20);
            }
        }

        private static Win32Exception LastError()
        {
            return new Win32Exception(Marshal.GetLastWin32Error());
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct BasicLimits
        {
            public long ProcessTime, JobTime;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSet, MaximumWorkingSet;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass, SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct IoCounters
        {
            public ulong ReadOperations, WriteOperations, OtherOperations;
            public ulong ReadBytes, WriteBytes, OtherBytes;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct ExtendedLimits
        {
            public BasicLimits Basic;
            public IoCounters Io;
            public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct StartupInfo
        {
            public uint Size;
            public IntPtr Reserved, Desktop, Title;
            public uint X, Y, Width, Height, XChars, YChars, Fill, Flags;
            public ushort ShowWindow, ReservedBytes;
            public IntPtr ReservedBuffer, StandardInput, StandardOutput, StandardError;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct ProcessInfo
        {
            public IntPtr Process, Thread;
            public uint ProcessId, ThreadId;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern SafeWaitHandle CreateJobObjectW(IntPtr security, string name);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool SetInformationJobObject(SafeWaitHandle job, int kind,
            ref ExtendedLimits value, uint length);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool QueryInformationJobObject(SafeWaitHandle job, int kind,
            IntPtr value, uint length, IntPtr returned);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern bool CreateProcessW(string executable, StringBuilder command,
            IntPtr processSecurity, IntPtr threadSecurity, bool inheritHandles, uint flags,
            IntPtr environment, string directory, ref StartupInfo startup, out ProcessInfo process);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool AssignProcessToJobObject(SafeWaitHandle job, IntPtr process);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool TerminateJobObject(SafeWaitHandle job, uint code);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern uint ResumeThread(IntPtr thread);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool TerminateProcess(IntPtr process, uint code);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr handle);
    }
}
