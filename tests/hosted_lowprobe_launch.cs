using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Security;
using System.Text;

public static class AstraHostedLowProbe
{
    private const uint CreateUniqueStation = 1;
    private const uint GenericAll = 0x10000000;
    private const uint LogonWithProfile = 1;
    private const uint CreateUnicodeEnvironment = 0x400;
    private const uint CreateNoWindow = 0x08000000;
    private const uint UseStandardHandles = 0x100;
    private const uint DuplicateSameAccess = 2;
    private const uint WaitSucceeded = 0;
    private const uint WaitTimeout = 258;

    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public int Size;
        public IntPtr Descriptor;
        [MarshalAs(UnmanagedType.Bool)] public bool Inherit;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct StartupInfo
    {
        public int Size;
        public string Reserved;
        public string Desktop;
        public string Title;
        public uint X, Y, XSize, YSize, XCountChars, YCountChars, FillAttribute, Flags;
        public ushort ShowWindow, ReservedSize;
        public IntPtr ReservedBytes, Input, Output, Error;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo
    {
        public IntPtr Process, Thread;
        public uint ProcessId, ThreadId;
    }

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string descriptor, uint revision, out IntPtr converted, IntPtr size);
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern bool CreateProcessWithLogonW(
        string user, string domain, IntPtr password, uint logonFlags, string application,
        StringBuilder command, uint creationFlags, IntPtr environment, string currentDirectory,
        ref StartupInfo startup, out ProcessInfo process);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr CreateWindowStationW(
        string name, uint flags, uint access, ref SecurityAttributes security);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr CreateDesktopW(
        string name, IntPtr device, IntPtr deviceMode, uint flags, uint access,
        ref SecurityAttributes security);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetProcessWindowStation();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetThreadDesktop(uint threadId);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetProcessWindowStation(IntPtr station);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseWindowStation(IntPtr station);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();
    [DllImport("kernel32.dll")]
    private static extern uint GetCurrentThreadId();
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool DuplicateHandle(IntPtr sourceProcess, IntPtr source, IntPtr targetProcess,
        out IntPtr target, uint access, bool inherit, uint options);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr CreateFileW(string path, uint desiredAccess, uint share, IntPtr security,
        uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr handle, uint timeoutMilliseconds);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(IntPtr process, out uint exitCode);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(IntPtr process, uint exitCode);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr allocation);

    private static void Require(bool succeeded, string stage)
    {
        if (!succeeded)
            throw new Win32Exception(Marshal.GetLastWin32Error(), stage);
    }

    private static IntPtr Inheritable(IntPtr source, string stage)
    {
        IntPtr target;
        IntPtr self = GetCurrentProcess();
        Require(DuplicateHandle(self, source, self, out target, 0, true, DuplicateSameAccess), stage);
        return target;
    }

    private static IntPtr CreatePrivateDesktop(IntPtr station, IntPtr originalStation,
        uint thread, IntPtr originalDesktop, ref SecurityAttributes security)
    {
        Require(SetProcessWindowStation(station), "select bootstrap window station");
        try
        {
            IntPtr desktop = CreateDesktopW("Bootstrap", IntPtr.Zero, IntPtr.Zero, 0, GenericAll, ref security);
            Require(desktop != IntPtr.Zero, "create bootstrap desktop");
            return desktop;
        }
        finally
        {
            Require(SetProcessWindowStation(originalStation), "restore original window station");
            if (GetThreadDesktop(thread) != originalDesktop)
                Require(SetThreadDesktop(originalDesktop), "restore original desktop");
        }
    }

    private static IntPtr MakeEnvironment(string syntheticHome)
    {
        string windows = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
        var values = new SortedDictionary<string, string>(StringComparer.OrdinalIgnoreCase)
        {
            ["APPDATA"] = Path.Combine(syntheticHome, "Roaming"),
            ["LOCALAPPDATA"] = Path.Combine(syntheticHome, "Local"),
            ["PATH"] = Path.Combine(windows, "System32") + ";" + windows,
            ["SystemDrive"] = Path.GetPathRoot(windows).TrimEnd('\\'),
            ["SystemRoot"] = windows,
            ["TEMP"] = Path.Combine(syntheticHome, "Temp"),
            ["TMP"] = Path.Combine(syntheticHome, "Temp"),
            ["USERPROFILE"] = syntheticHome,
            ["WINDIR"] = windows
        };
        var block = new StringBuilder();
        foreach (var entry in values)
            block.Append(entry.Key).Append('=').Append(entry.Value).Append('\0');
        block.Append('\0');
        return Marshal.StringToHGlobalUni(block.ToString());
    }

    public static uint Run(string user, string userSid, string runnerSid, SecureString password,
        string probe, string candidate, string scratch, string syntheticHome, string capture)
    {
        string stationName = "AstraBootstrap-" + Guid.NewGuid().ToString("N");
        // Access grants apply only to these newly created bootstrap objects.
        string sddl = "D:P(A;;GA;;;SY)(A;;GA;;;" + runnerSid + ")(A;;GA;;;" + userSid + ")S:(ML;;NW;;;ME)";
        IntPtr descriptor;
        Require(ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, 1, out descriptor, IntPtr.Zero),
            "prepare bootstrap user-object access");

        IntPtr station = IntPtr.Zero, desktop = IntPtr.Zero, environment = IntPtr.Zero;
        IntPtr nullInput = new IntPtr(-1), input = IntPtr.Zero, output = IntPtr.Zero;
        ProcessInfo child = default;
        bool childExited = false;
        try
        {
            var attributes = new SecurityAttributes
            {
                Size = Marshal.SizeOf<SecurityAttributes>(),
                Descriptor = descriptor
            };
            IntPtr originalStation = GetProcessWindowStation();
            Require(originalStation != IntPtr.Zero, "get original window station");
            uint thread = GetCurrentThreadId();
            IntPtr originalDesktop = GetThreadDesktop(thread);
            Require(originalDesktop != IntPtr.Zero, "get original desktop");
            station = CreateWindowStationW(stationName, CreateUniqueStation, GenericAll, ref attributes);
            Require(station != IntPtr.Zero, "create bootstrap window station");
            desktop = CreatePrivateDesktop(station, originalStation, thread, originalDesktop, ref attributes);
            environment = MakeEnvironment(syntheticHome);

            using (var evidence = new FileStream(capture, FileMode.CreateNew, FileAccess.Write, FileShare.Read))
            {
                const uint genericRead = 0x80000000;
                const uint shareReadWrite = 3;
                const uint openExisting = 3;
                nullInput = CreateFileW("NUL", genericRead, shareReadWrite, IntPtr.Zero, openExisting, 0, IntPtr.Zero);
                Require(nullInput != new IntPtr(-1), "open empty fixture input");
                input = Inheritable(nullInput, "prepare empty fixture input");
                output = Inheritable(evidence.SafeFileHandle.DangerousGetHandle(), "prepare fixture capture");
                var startup = new StartupInfo
                {
                    Size = Marshal.SizeOf<StartupInfo>(),
                    Desktop = stationName + "\\Bootstrap",
                    Flags = UseStandardHandles,
                    Input = input,
                    Output = output,
                    Error = output
                };
                var command = new StringBuilder("\"" + probe + "\" --disposable-fixture \"" +
                    candidate + "\" \"" + scratch + "\"");
                IntPtr clearPassword = Marshal.SecureStringToGlobalAllocUnicode(password);
                try
                {
                    Require(CreateProcessWithLogonW(user, Environment.MachineName, clearPassword,
                        LogonWithProfile, probe, command, CreateUnicodeEnvironment | CreateNoWindow,
                        environment, Path.GetDirectoryName(probe), ref startup, out child),
                        "start fixture with the temporary local account");
                }
                finally
                {
                    Marshal.ZeroFreeGlobalAllocUnicode(clearPassword);
                }

                uint waitStatus = WaitForSingleObject(child.Process, 105000);
                if (waitStatus == WaitTimeout)
                    throw new TimeoutException("the fixture exceeded its time limit");
                Require(waitStatus == WaitSucceeded, "wait for fixture exit");
                childExited = true;
                uint exitCode;
                Require(GetExitCodeProcess(child.Process, out exitCode), "read fixture exit code");
                return exitCode;
            }
        }
        finally
        {
            if (child.Process != IntPtr.Zero)
            {
                if (!childExited)
                {
                    // The probe owns a noninheritable kill-on-close job containing its descendants.
                    TerminateProcess(child.Process, WaitTimeout);
                    WaitForSingleObject(child.Process, 5000);
                }
                CloseHandle(child.Process);
            }
            if (child.Thread != IntPtr.Zero) CloseHandle(child.Thread);
            if (output != IntPtr.Zero) CloseHandle(output);
            if (input != IntPtr.Zero) CloseHandle(input);
            if (nullInput != new IntPtr(-1)) CloseHandle(nullInput);
            if (environment != IntPtr.Zero) Marshal.FreeHGlobal(environment);
            if (desktop != IntPtr.Zero) CloseDesktop(desktop);
            if (station != IntPtr.Zero) CloseWindowStation(station);
            LocalFree(descriptor);
        }
    }
}
