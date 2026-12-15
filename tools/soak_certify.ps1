#Requires -Version 5.1
<#
.SYNOPSIS
    OpenMix v1.0.0 Continuous Broadcast Soak Certification Harness (SPEC-14 Section 5).

.DESCRIPTION
    Drives an authentic multi-load headless OpenMix broadcast session via the frozen
    API v1 surface (/api/v1/*), samples live diagnostics and OS process/storage
    telemetry, performs clean shutdown, audits every recorded Program and ISO media
    file with ffprobe and ffmpeg -v error -xerror, evaluates all 6 SPEC-14 Section 5.2
    certification gates, and emits soak-metrics.csv, soak-report.json, and soak-summary.md.

    Strictly compatible with Windows PowerShell 5.1.
#>
[CmdletBinding()]
param(
    [string]$OpenMixExe = 'I:\OpenMix\openmix\target\release\openmix.exe',

    [string]$CallServerExe = '',

    [ValidateRange(15, 604800)]
    [int]$DurationSeconds = 14400,

    [ValidateRange(2, 3600)]
    [int]$SampleIntervalSeconds = 30,

    [ValidateRange(3, 600)]
    [int]$SwitchIntervalSeconds = 12,

    [ValidateSet('1920x1080', '3840x2160')]
    [string]$Resolution = '1920x1080',

    [ValidateRange(24, 120)]
    [int]$Fps = 60,

    [ValidateRange(1024, 65535)]
    [int]$HttpPort = 18088,

    [ValidateRange(1024, 65535)]
    [int]$TcpPort = 18099,

    [ValidateRange(1024, 65535)]
    [int]$CallPort = 18910,

    [ValidateRange(1024, 65534)]
    [int]$SrtPort = 19001,

    [string]$SrtUrl = '',

    [string]$OutputDir = '',

    [switch]$SkipIso,
    [switch]$SkipReplay,
    [switch]$SkipSrt,
    [switch]$SkipCall,
    [switch]$SkipVcam
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Auto-clamp sample interval to 10s for short smoke runs unless caller explicitly set it.
if (-not $PSBoundParameters.ContainsKey('SampleIntervalSeconds') -and $DurationSeconds -le 180) {
    $SampleIntervalSeconds = 10
}

$Invariant = [System.Globalization.CultureInfo]::InvariantCulture
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# ============================================================================
# Native Win32 Helper (hidden console CreateProcessW + isolated CTRL_C_EVENT)
# ============================================================================
$NativeHelperCode = @'
using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class OpenMixSoakNative
{
    private const uint GENERIC_WRITE = 0x40000000;
    private const uint FILE_SHARE_READ = 0x00000001;
    private const uint FILE_SHARE_WRITE = 0x00000002;
    private const uint CREATE_ALWAYS = 2;
    private const uint FILE_ATTRIBUTE_NORMAL = 0x00000080;

    private const uint STARTF_USESHOWWINDOW = 0x00000001;
    private const uint STARTF_USESTDHANDLES = 0x00000100;
    private const short SW_HIDE = 0;

    private const uint CREATE_NEW_CONSOLE = 0x00000010;
    private const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;

    [StructLayout(LayoutKind.Sequential)]
    private struct SECURITY_ATTRIBUTES
    {
        public int nLength;
        public IntPtr lpSecurityDescriptor;
        [MarshalAs(UnmanagedType.Bool)]
        public bool bInheritHandle;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public uint dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern SafeFileHandle CreateFileW(
        string lpFileName,
        uint dwDesiredAccess,
        uint dwShareMode,
        ref SECURITY_ATTRIBUTES lpSecurityAttributes,
        uint dwCreationDisposition,
        uint dwFlagsAndAttributes,
        IntPtr hTemplateFile);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CreateProcessW(
        string lpApplicationName,
        StringBuilder lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        [MarshalAs(UnmanagedType.Bool)] bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFO lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(IntPtr hObject);

    public static int StartWithHiddenConsole(
        string executablePath,
        string arguments,
        string workingDirectory,
        string stdoutPath,
        string stderrPath,
        Hashtable extraEnv)
    {
        SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
        sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
        sa.lpSecurityDescriptor = IntPtr.Zero;
        sa.bInheritHandle = true;

        SafeFileHandle hOut = CreateFileW(
            stdoutPath, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
            ref sa, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
        if (hOut.IsInvalid)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Failed to open stdout log: " + stdoutPath);
        }

        SafeFileHandle hErr = CreateFileW(
            stderrPath, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
            ref sa, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
        if (hErr.IsInvalid)
        {
            hOut.Dispose();
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Failed to open stderr log: " + stderrPath);
        }

        IntPtr envPtr = IntPtr.Zero;
        try
        {
            SortedDictionary<string, string> envMap = new SortedDictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            foreach (DictionaryEntry entry in Environment.GetEnvironmentVariables())
            {
                string k = entry.Key as string;
                string v = entry.Value as string;
                if (!string.IsNullOrEmpty(k) && v != null)
                {
                    envMap[k] = v;
                }
            }
            if (extraEnv != null)
            {
                foreach (DictionaryEntry entry in extraEnv)
                {
                    string k = entry.Key as string;
                    if (!string.IsNullOrEmpty(k))
                    {
                        if (entry.Value == null)
                        {
                            envMap.Remove(k);
                        }
                        else
                        {
                            envMap[k] = entry.Value.ToString();
                        }
                    }
                }
            }

            StringBuilder envBuilder = new StringBuilder();
            foreach (KeyValuePair<string, string> kv in envMap)
            {
                envBuilder.Append(kv.Key).Append('=').Append(kv.Value).Append('\0');
            }
            envBuilder.Append('\0');
            byte[] envBytes = Encoding.Unicode.GetBytes(envBuilder.ToString());
            envPtr = Marshal.AllocHGlobal(envBytes.Length);
            Marshal.Copy(envBytes, 0, envPtr, envBytes.Length);

            STARTUPINFO si = new STARTUPINFO();
            si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
            si.dwFlags = STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES;
            si.wShowWindow = SW_HIDE;
            si.hStdInput = IntPtr.Zero;
            si.hStdOutput = hOut.DangerousGetHandle();
            si.hStdError = hErr.DangerousGetHandle();

            string cmdText = "\"" + executablePath + "\"";
            if (!string.IsNullOrEmpty(arguments))
            {
                cmdText = cmdText + " " + arguments;
            }
            StringBuilder cmdLine = new StringBuilder(cmdText);

            PROCESS_INFORMATION pi;
            uint flags = CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT;
            bool ok = CreateProcessW(
                executablePath,
                cmdLine,
                IntPtr.Zero,
                IntPtr.Zero,
                true,
                flags,
                envPtr,
                workingDirectory,
                ref si,
                out pi);

            if (!ok)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcessW failed for " + executablePath);
            }

            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            return pi.dwProcessId;
        }
        finally
        {
            if (envPtr != IntPtr.Zero)
            {
                Marshal.FreeHGlobal(envPtr);
            }
            hOut.Dispose();
            hErr.Dispose();
        }
    }
}
'@

if (-not ('OpenMixSoakNative' -as [type])) {
    Add-Type -TypeDefinition $NativeHelperCode -Language CSharp
}

# ============================================================================
# Utility Helpers (Locale-Invariant, Secret-Safe, PS 5.1 Compatible)
# ============================================================================
function Format-Inv {
    param(
        [string]$Pattern,
        [object[]]$Values
    )
    return [string]::Format($Invariant, $Pattern, $Values)
}

function Write-Log {
    param(
        [string]$Level,
        [string]$Message
    )
    $ts = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ', $Invariant)
    Write-Host ("[{0}] [{1}] {2}" -f $ts, $Level, $Message)
}

function New-EphemeralSecret {
    param([int]$ByteLength = 27)
    $bytes = New-Object byte[] $ByteLength
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
    } finally {
        $rng.Dispose()
    }
    # URL-safe ASCII graphic token (no whitespace, >= 36 chars at 27 bytes).
    $b64 = [Convert]::ToBase64String($bytes)
    return $b64.Replace('+', '-').Replace('/', '_').Replace('=', '')
}

function Write-Utf8Atomic {
    param(
        [string]$TargetPath,
        [string]$Content
    )
    $tmpPath = $TargetPath + '.tmp.' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    [System.IO.File]::WriteAllText($tmpPath, $Content, $Utf8NoBom)
    if (Test-Path -LiteralPath $TargetPath) {
        try {
            [System.IO.File]::Replace($tmpPath, $TargetPath, $null, $true)
        } catch {
            Move-Item -LiteralPath $tmpPath -Destination $TargetPath -Force
        }
    } else {
        Move-Item -LiteralPath $tmpPath -Destination $TargetPath -Force
    }
}

function Get-HeaderValueCI {
    param(
        $Headers,
        [string]$Name
    )
    if ($null -eq $Headers) { return $null }
    foreach ($key in $Headers.Keys) {
        if ([string]::Equals([string]$key, $Name, [System.StringComparison]::OrdinalIgnoreCase)) {
            $val = $Headers[$key]
            if ($val -is [System.Array]) {
                return ($val -join ',')
            }
            return [string]$val
        }
    }
    return $null
}

function Has-Property {
    param(
        $Object,
        [string]$Name
    )
    if ($null -eq $Object) { return $false }
    return ($null -ne $Object.PSObject.Properties[$Name])
}

function Invoke-OpenMixApi {
    param(
        [string]$Method,
        [string]$BaseUrl,
        [string]$Path,
        [string]$Token,
        $Body = $null,
        [int]$TimeoutSec = 10,
        [switch]$AllowError
    )
    $uri = $BaseUrl.TrimEnd('/') + $Path
    $headers = @{
        'Authorization' = ('Bearer ' + $Token)
    }
    $params = @{
        Uri             = $uri
        Method          = $Method
        Headers         = $headers
        UseBasicParsing = $true
        TimeoutSec      = $TimeoutSec
    }
    if ($null -ne $Body) {
        $json = if ($Body -is [string]) { $Body } else { ConvertTo-Json -InputObject $Body -Depth 12 -Compress }
        $params['ContentType'] = 'application/json; charset=utf-8'
        $params['Body'] = $Utf8NoBom.GetBytes($json)
    }
    try {
        $resp = Invoke-WebRequest @params
        $parsed = $null
        if (-not [string]::IsNullOrWhiteSpace($resp.Content)) {
            try {
                $parsed = $resp.Content | ConvertFrom-Json
            } catch {
                $parsed = $null
            }
        }
        return [PSCustomObject]@{
            Ok         = $true
            StatusCode = [int]$resp.StatusCode
            ApiVersion = Get-HeaderValueCI -Headers $resp.Headers -Name 'X-OpenMix-Api-Version'
            Raw        = [string]$resp.Content
            Json       = $parsed
            ErrorText  = $null
        }
    } catch {
        $statusCode = 0
        $rawBody = ''
        $apiVer = $null
        $webResp = $null
        if ($null -ne $_.Exception -and (Has-Property -Object $_.Exception -Name 'Response')) {
            $webResp = $_.Exception.Response
        }
        if ($null -ne $webResp) {
            try { $statusCode = [int]$webResp.StatusCode } catch { $statusCode = 0 }
            try {
                foreach ($hk in $webResp.Headers.AllKeys) {
                    if ([string]::Equals($hk, 'X-OpenMix-Api-Version', [System.StringComparison]::OrdinalIgnoreCase)) {
                        $apiVer = $webResp.Headers[$hk]
                    }
                }
            } catch {}
            try {
                $stream = $webResp.GetResponseStream()
                if ($null -ne $stream) {
                    $reader = New-Object System.IO.StreamReader($stream, $Utf8NoBom)
                    $rawBody = $reader.ReadToEnd()
                    $reader.Dispose()
                }
            } catch {}
        }
        $errMsg = $_.Exception.Message
        if (-not [string]::IsNullOrWhiteSpace($rawBody)) {
            $errMsg = $errMsg + ' | body=' + $rawBody
        }
        if (-not $AllowError) {
            throw ("API {0} {1} failed (HTTP {2}): {3}" -f $Method, $Path, $statusCode, $errMsg)
        }
        return [PSCustomObject]@{
            Ok         = $false
            StatusCode = $statusCode
            ApiVersion = $apiVer
            Raw        = $rawBody
            Json       = $null
            ErrorText  = $errMsg
        }
    }
}

function Invoke-CoreCommand {
    param(
        [string]$BaseUrl,
        [string]$Token,
        [hashtable]$Command,
        [switch]$AllowError
    )
    $payload = @{
        kind    = 'core'
        command = $Command
    }
    return Invoke-OpenMixApi -Method 'POST' -BaseUrl $BaseUrl -Path '/api/v1/command' -Token $Token -Body $payload -AllowError:$AllowError
}

function Send-IsolatedCtrlC {
    param([int]$TargetPid)
    # Run AttachConsole + GenerateConsoleCtrlEvent in a separate helper process so
    # the soak harness never detaches from or signals its own console.
    $helperTemplate = @'
$targetPid = {0}
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class CtrlCHelper {{
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool AttachConsole(uint dwProcessId);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool SetConsoleCtrlHandler(IntPtr HandlerRoutine, bool Add);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool GenerateConsoleCtrlEvent(uint dwCtrlEvent, uint dwProcessGroupId);
}}
"@
[void][CtrlCHelper]::FreeConsole()
if ([CtrlCHelper]::AttachConsole([uint32]$targetPid)) {{
    [void][CtrlCHelper]::SetConsoleCtrlHandler([IntPtr]::Zero, $true)
    [void][CtrlCHelper]::GenerateConsoleCtrlEvent(0, 0)
    Start-Sleep -Milliseconds 300
    [void][CtrlCHelper]::FreeConsole()
    exit 0
}}
exit 1
'@
    $helperScript = [string]::Format($Invariant, $helperTemplate, $TargetPid)
    $encoded = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($helperScript))
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = 'powershell.exe'
    $psi.Arguments = "-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand $encoded"
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    if ($null -ne $p) {
        [void]$p.WaitForExit(5000)
        $code = $p.ExitCode
        $p.Dispose()
        return ($code -eq 0)
    }
    return $false
}

function Stop-ProcessGracefully {
    param(
        [System.Diagnostics.Process]$Process,
        [string]$Label,
        [int]$WaitSeconds = 15
    )
    $result = [PSCustomObject]@{
        CleanExit = $false
        ExitCode  = $null
        Method    = 'none'
    }
    if ($null -eq $Process) {
        return $result
    }
    try {
        $Process.Refresh()
    } catch {}
    if ($Process.HasExited) {
        $result.ExitCode = $Process.ExitCode
        $result.CleanExit = ($Process.ExitCode -eq 0)
        $result.Method = 'already_exited'
        return $result
    }

    Write-Log 'INFO' ("Sending CTRL_C_EVENT to {0} (PID {1})..." -f $Label, $Process.Id)
    $sent = $false
    try {
        $sent = Send-IsolatedCtrlC -TargetPid $Process.Id
    } catch {
        $sent = $false
    }

    if ($sent) {
        $exited = $Process.WaitForExit($WaitSeconds * 1000)
        if ($exited) {
            $Process.Refresh()
            $result.ExitCode = $Process.ExitCode
            $result.CleanExit = ($Process.ExitCode -eq 0)
            $result.Method = 'ctrl_c'
            return $result
        }
    }

    Write-Log 'WARN' ("{0} (PID {1}) did not exit cleanly within {2}s; terminating forcefully." -f $Label, $Process.Id, $WaitSeconds)
    try {
        $Process.Kill()
        [void]$Process.WaitForExit(5000)
        $Process.Refresh()
        $result.ExitCode = $Process.ExitCode
    } catch {}
    $result.CleanExit = $false
    $result.Method = 'kill'
    return $result
}

function Get-ChildFfmpegStats {
    param([int]$ParentPid)
    $procs = @()
    try {
        $procs = @(Get-CimInstance -ClassName Win32_Process -Filter ("Name='ffmpeg.exe' AND ParentProcessId={0}" -f $ParentPid) -ErrorAction SilentlyContinue)
    } catch {
        $procs = @()
    }
    $totalBytes = [double]0.0
    foreach ($p in $procs) {
        if ($null -ne $p.WorkingSetSize) {
            $totalBytes += [double]$p.WorkingSetSize
        }
    }
    return [PSCustomObject]@{
        Count    = $procs.Count
        RssMiB   = $totalBytes / 1048576.0
        Pids     = @($procs | ForEach-Object { [int]$_.ProcessId })
    }
}

function Get-OmxrStats {
    param([string]$Directory)
    if (-not (Test-Path -LiteralPath $Directory)) {
        return [PSCustomObject]@{
            Count    = 0
            TotalMiB = 0.0
        }
    }
    $files = @(Get-ChildItem -LiteralPath $Directory -Filter '*.omxr' -File -ErrorAction SilentlyContinue)
    $bytes = [double]0.0
    foreach ($f in $files) {
        $bytes += [double]$f.Length
    }
    return [PSCustomObject]@{
        Count    = $files.Count
        TotalMiB = $bytes / 1048576.0
    }
}

function Measure-LinearSlope {
    param(
        [double[]]$Xs,
        [double[]]$Ys
    )
    if ($null -eq $Xs -or $null -eq $Ys -or $Xs.Count -lt 2 -or $Xs.Count -ne $Ys.Count) {
        return 0.0
    }
    $n = [double]$Xs.Count
    $sumX = 0.0
    $sumY = 0.0
    for ($i = 0; $i -lt $Xs.Count; $i++) {
        $sumX += $Xs[$i]
        $sumY += $Ys[$i]
    }
    $meanX = $sumX / $n
    $meanY = $sumY / $n
    $num = 0.0
    $den = 0.0
    for ($i = 0; $i -lt $Xs.Count; $i++) {
        $dx = $Xs[$i] - $meanX
        $dy = $Ys[$i] - $meanY
        $num += ($dx * $dy)
        $den += ($dx * $dx)
    }
    if ([Math]::Abs($den) -lt 1e-12) {
        return 0.0
    }
    return ($num / $den)
}

function Parse-RationalFps {
    param([string]$Raw)
    if ([string]::IsNullOrWhiteSpace($Raw)) { return $null }
    $parts = $Raw.Split('/')
    if ($parts.Count -eq 2) {
        $n = 0.0
        $d = 0.0
        if ([double]::TryParse($parts[0], [System.Globalization.NumberStyles]::Float, $Invariant, [ref]$n) -and
            [double]::TryParse($parts[1], [System.Globalization.NumberStyles]::Float, $Invariant, [ref]$d) -and
            $d -gt 0.0) {
            return ($n / $d)
        }
    }
    $v = 0.0
    if ([double]::TryParse($Raw, [System.Globalization.NumberStyles]::Float, $Invariant, [ref]$v)) {
        return $v
    }
    return $null
}

function Parse-StreamDurationSeconds {
    param(
        $Stream,
        $Format
    )
    if ($null -ne $Stream) {
        if ((Has-Property -Object $Stream -Name 'duration') -and -not [string]::IsNullOrWhiteSpace([string]$Stream.duration)) {
            $d = 0.0
            if ([double]::TryParse([string]$Stream.duration, [System.Globalization.NumberStyles]::Float, $Invariant, [ref]$d)) {
                return $d
            }
        }
        if ((Has-Property -Object $Stream -Name 'tags') -and $null -ne $Stream.tags) {
            foreach ($prop in $Stream.tags.PSObject.Properties) {
                if ($prop.Name -match '^DURATION(\-.+)?$') {
                    $rawTag = [string]$prop.Value
                    # Matroska duration tag format: HH:MM:SS.nnnnnnnnn
                    if ($rawTag -match '^(\d+):(\d{2}):(\d{2}(?:\.\d+)?)$') {
                        $h = [double]::Parse($Matches[1], $Invariant)
                        $m = [double]::Parse($Matches[2], $Invariant)
                        $s = [double]::Parse($Matches[3], $Invariant)
                        return ($h * 3600.0 + $m * 60.0 + $s)
                    }
                }
            }
        }
    }
    if ($null -ne $Format -and (Has-Property -Object $Format -Name 'duration') -and -not [string]::IsNullOrWhiteSpace([string]$Format.duration)) {
        $fd = 0.0
        if ([double]::TryParse([string]$Format.duration, [System.Globalization.NumberStyles]::Float, $Invariant, [ref]$fd)) {
            return $fd
        }
    }
    return $null
}

function Invoke-MediaAudit {
    param(
        [string]$FilePath,
        [string]$Role,
        [string]$FfprobePath,
        [string]$FfmpegPath,
        [int]$TargetFps
    )
    $fileInfo = Get-Item -LiteralPath $FilePath
    $audit = [ordered]@{
        role                 = $Role
        path                 = $FilePath
        name                 = $fileInfo.Name
        size_bytes           = [int64]$fileInfo.Length
        size_mib             = [Math]::Round(([double]$fileInfo.Length / 1048576.0), 3)
        ffprobe_ok           = $false
        decode_ok            = $false
        decode_error_count   = 0
        decode_error_sample  = $null
        format_name          = $null
        format_duration_sec  = $null
        video_codec          = $null
        width                = $null
        height               = $null
        video_fps            = $null
        fps_error_pct        = $null
        video_duration_sec   = $null
        has_audio            = $false
        audio_codec          = $null
        audio_sample_rate    = $null
        audio_channels       = $null
        audio_duration_sec   = $null
        av_delta_ms          = $null
    }

    # 1. ffprobe JSON inspection
    $probePsi = New-Object System.Diagnostics.ProcessStartInfo
    $probePsi.FileName = $FfprobePath
    $probePsi.Arguments = ('-v error -show_format -show_streams -of json "{0}"' -f $FilePath)
    $probePsi.UseShellExecute = $false
    $probePsi.CreateNoWindow = $true
    $probePsi.RedirectStandardOutput = $true
    $probePsi.RedirectStandardError = $true
    $probeProc = [System.Diagnostics.Process]::Start($probePsi)
    $probeErrTask = $probeProc.StandardError.ReadToEndAsync()
    $probeStdOut = $probeProc.StandardOutput.ReadToEnd()
    $probeProc.WaitForExit()
    $probeStdErr = $probeErrTask.GetAwaiter().GetResult()
    $probeExit = $probeProc.ExitCode
    $probeProc.Dispose()

    if ($probeExit -eq 0 -and -not [string]::IsNullOrWhiteSpace($probeStdOut)) {
        try {
            $probeJson = $probeStdOut | ConvertFrom-Json
            $audit['ffprobe_ok'] = $true
            $fmt = if (Has-Property -Object $probeJson -Name 'format') { $probeJson.format } else { $null }
            if ($null -ne $fmt) {
                if (Has-Property -Object $fmt -Name 'format_name') { $audit['format_name'] = [string]$fmt.format_name }
                if (Has-Property -Object $fmt -Name 'duration') {
                    $fd = 0.0
                    if ([double]::TryParse([string]$fmt.duration, [System.Globalization.NumberStyles]::Float, $Invariant, [ref]$fd)) {
                        $audit['format_duration_sec'] = [Math]::Round($fd, 4)
                    }
                }
            }
            $streams = @()
            if ((Has-Property -Object $probeJson -Name 'streams') -and $null -ne $probeJson.streams) {
                $streams = @($probeJson.streams)
            }
            $vStream = $null
            $aStream = $null
            foreach ($s in $streams) {
                if ($null -eq $vStream -and $s.codec_type -eq 'video') { $vStream = $s }
                if ($null -eq $aStream -and $s.codec_type -eq 'audio') { $aStream = $s }
            }
            if ($null -ne $vStream) {
                if (Has-Property -Object $vStream -Name 'codec_name') { $audit['video_codec'] = [string]$vStream.codec_name }
                if (Has-Property -Object $vStream -Name 'width') { $audit['width'] = [int]$vStream.width }
                if (Has-Property -Object $vStream -Name 'height') { $audit['height'] = [int]$vStream.height }
                $fpsVal = $null
                if (Has-Property -Object $vStream -Name 'avg_frame_rate') {
                    $fpsVal = Parse-RationalFps -Raw ([string]$vStream.avg_frame_rate)
                }
                if (($null -eq $fpsVal -or $fpsVal -le 0.0) -and (Has-Property -Object $vStream -Name 'r_frame_rate')) {
                    $fpsVal = Parse-RationalFps -Raw ([string]$vStream.r_frame_rate)
                }
                if ($null -ne $fpsVal -and $fpsVal -gt 0.0) {
                    $audit['video_fps'] = [Math]::Round($fpsVal, 4)
                    $audit['fps_error_pct'] = [Math]::Round(([Math]::Abs($fpsVal - [double]$TargetFps) / [double]$TargetFps) * 100.0, 4)
                }
                $vDur = Parse-StreamDurationSeconds -Stream $vStream -Format $fmt
                if ($null -ne $vDur) {
                    $audit['video_duration_sec'] = [Math]::Round($vDur, 4)
                }
            }
            if ($null -ne $aStream) {
                $audit['has_audio'] = $true
                if (Has-Property -Object $aStream -Name 'codec_name') { $audit['audio_codec'] = [string]$aStream.codec_name }
                if (Has-Property -Object $aStream -Name 'sample_rate') { $audit['audio_sample_rate'] = [string]$aStream.sample_rate }
                if (Has-Property -Object $aStream -Name 'channels') { $audit['audio_channels'] = [int]$aStream.channels }
                $aDur = Parse-StreamDurationSeconds -Stream $aStream -Format $fmt
                if ($null -ne $aDur) {
                    $audit['audio_duration_sec'] = [Math]::Round($aDur, 4)
                }
            }
            if ($null -ne $audit['video_duration_sec'] -and $null -ne $audit['audio_duration_sec']) {
                $deltaMs = [Math]::Abs([double]$audit['video_duration_sec'] - [double]$audit['audio_duration_sec']) * 1000.0
                $audit['av_delta_ms'] = [Math]::Round($deltaMs, 2)
            }
        } catch {
            $audit['ffprobe_ok'] = $false
            $audit['decode_error_sample'] = 'ffprobe JSON parse error: ' + $_.Exception.Message
        }
    } elseif (-not [string]::IsNullOrWhiteSpace($probeStdErr)) {
        $audit['decode_error_sample'] = $probeStdErr.Trim()
    }

    # 2. Full decode integrity check: ffmpeg -v error -xerror -i <file> -f null -
    $decPsi = New-Object System.Diagnostics.ProcessStartInfo
    $decPsi.FileName = $FfmpegPath
    $decPsi.Arguments = ('-hide_banner -nostdin -v error -xerror -i "{0}" -f null -' -f $FilePath)
    $decPsi.UseShellExecute = $false
    $decPsi.CreateNoWindow = $true
    $decPsi.RedirectStandardOutput = $true
    $decPsi.RedirectStandardError = $true
    $decProc = [System.Diagnostics.Process]::Start($decPsi)
    $decErrTask = $decProc.StandardError.ReadToEndAsync()
    $null = $decProc.StandardOutput.ReadToEnd()
    $decProc.WaitForExit()
    $decStdErr = $decErrTask.GetAwaiter().GetResult()
    $decExit = $decProc.ExitCode
    $decProc.Dispose()

    $errLines = @()
    if (-not [string]::IsNullOrWhiteSpace($decStdErr)) {
        $errLines = @($decStdErr -split "`r?`n" | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    }
    $audit['decode_error_count'] = $errLines.Count
    $audit['decode_ok'] = ($decExit -eq 0 -and $errLines.Count -eq 0)
    if ($errLines.Count -gt 0) {
        $audit['decode_error_sample'] = ($errLines | Select-Object -First 5) -join ' ; '
    }

    return [PSCustomObject]$audit
}

function Start-LocalFfmpegSrtListener {
    param(
        [string]$FfmpegPath,
        [int]$Port,
        [string]$LogsDir,
        [string]$Tag
    )
    $listenUrl = Format-Inv 'srt://127.0.0.1:{0}?mode=listener&latency=200000' @($Port)
    $args = ('-hide_banner -nostdin -loglevel warning -i "{0}" -f null -' -f $listenUrl)
    $outLog = Join-Path $LogsDir ("srt-listener-{0}.stdout.log" -f $Tag)
    $errLog = Join-Path $LogsDir ("srt-listener-{0}.stderr.log" -f $Tag)
    $childPid = [OpenMixSoakNative]::StartWithHiddenConsole($FfmpegPath, $args, $LogsDir, $outLog, $errLog, $null)
    return [System.Diagnostics.Process]::GetProcessById($childPid)
}

function Start-LocalFfmpegSrtFeeder {
    param(
        [string]$FfmpegPath,
        [int]$Port,
        [string]$LogsDir,
        [string]$Tag
    )
    # Generates a lightweight 720p30 MPEG-TS SRT listener stream that OpenMix ingests as a live NetworkStream.
    $feedUrl = Format-Inv 'srt://127.0.0.1:{0}?mode=listener&latency=200000' @($Port)
    $args = ('-hide_banner -nostdin -loglevel warning -re -f lavfi -i "testsrc2=size=1280x720:rate=30" -f lavfi -i "sine=frequency=440:sample_rate=48000" -c:v libx264 -preset ultrafast -tune zerolatency -g 30 -b:v 2000k -pix_fmt yuv420p -c:a aac -b:a 128k -f mpegts "{0}"' -f $feedUrl)
    $outLog = Join-Path $LogsDir ("srt-feeder-{0}.stdout.log" -f $Tag)
    $errLog = Join-Path $LogsDir ("srt-feeder-{0}.stderr.log" -f $Tag)
    $childPid = [OpenMixSoakNative]::StartWithHiddenConsole($FfmpegPath, $args, $LogsDir, $outLog, $errLog, $null)
    return [System.Diagnostics.Process]::GetProcessById($childPid)
}

function Stop-HelperProcess {
    param([System.Diagnostics.Process]$Process)
    if ($null -eq $Process) { return }
    try {
        if (-not $Process.HasExited) {
            $Process.Kill()
            [void]$Process.WaitForExit(3000)
        }
    } catch {}
    try { $Process.Dispose() } catch {}
}

# ============================================================================
# Preflight Validation & Output Directory Setup
# ============================================================================
if (-not (Test-Path -LiteralPath $OpenMixExe)) {
    throw ("OpenMix executable not found: {0}" -f $OpenMixExe)
}
$OpenMixExe = (Resolve-Path -LiteralPath $OpenMixExe).Path

if ([string]::IsNullOrWhiteSpace($CallServerExe)) {
    $siblingCall = Join-Path (Split-Path -Parent $OpenMixExe) 'openmix-call-server.exe'
    if (Test-Path -LiteralPath $siblingCall) {
        $CallServerExe = $siblingCall
    }
} elseif (-not (Test-Path -LiteralPath $CallServerExe)) {
    throw ("OpenMix Call Server executable not found: {0}" -f $CallServerExe)
}

$ffmpegCmd = Get-Command -Name 'ffmpeg' -ErrorAction SilentlyContinue
if ($null -eq $ffmpegCmd) {
    throw 'ffmpeg was not found on PATH. Install FFmpeg before running soak certification.'
}
$ffprobeCmd = Get-Command -Name 'ffprobe' -ErrorAction SilentlyContinue
if ($null -eq $ffprobeCmd) {
    throw 'ffprobe was not found on PATH. Install FFmpeg/FFprobe before running soak certification.'
}
$FfmpegPath = $ffmpegCmd.Source
$FfprobePath = $ffprobeCmd.Source

$ffmpegVersionLine = ''
try {
    $ffmpegVersionLine = (& $FfmpegPath -version 2>$null | Select-Object -First 1)
} catch {}

$ffmpegSupportsSrt = $false
if (-not $SkipSrt) {
    try {
        $protoLines = & $FfmpegPath -hide_banner -protocols 2>$null
        foreach ($line in $protoLines) {
            if ($line -match '^\s*srt\s*$') {
                $ffmpegSupportsSrt = $true
                break
            }
        }
    } catch {
        $ffmpegSupportsSrt = $false
    }
}

$resParts = $Resolution.Split('x')
$ProdWidth = [int]$resParts[0]
$ProdHeight = [int]$resParts[1]

if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $stamp = [DateTime]::Now.ToString('yyyyMMdd-HHmmss', $Invariant)
    $OutputDir = Join-Path (Get-Location).Path ("soak-run-{0}" -f $stamp)
} elseif (-not [System.IO.Path]::IsPathRooted($OutputDir)) {
    $OutputDir = Join-Path (Get-Location).Path $OutputDir
}

$RecordingsDir = Join-Path $OutputDir 'recordings'
$ReplayDir = Join-Path $OutputDir 'replay-store'
$LogsDir = Join-Path $OutputDir 'logs'
$ScoreJsonPath = Join-Path $OutputDir 'live-score.json'
$MetricsCsvPath = Join-Path $OutputDir 'soak-metrics.csv'
$ReportJsonPath = Join-Path $OutputDir 'soak-report.json'
$SummaryMdPath = Join-Path $OutputDir 'soak-summary.md'

foreach ($dir in @($OutputDir, $RecordingsDir, $ReplayDir, $LogsDir)) {
    if (-not (Test-Path -LiteralPath $dir)) {
        [void](New-Item -ItemType Directory -Path $dir -Force)
    }
}

$ApiBaseUrl = Format-Inv 'http://127.0.0.1:{0}' @($HttpPort)
$CallBaseUrl = Format-Inv 'http://127.0.0.1:{0}' @($CallPort)
$SrtIngestPort = $SrtPort + 1

# Ephemeral secrets (never hardcoded, never logged, never persisted to report files).
$EphemeralApiToken = New-EphemeralSecret -ByteLength 27
$EphemeralCallHostKey = New-EphemeralSecret -ByteLength 30

# Collect host hardware metadata for certification report.
$cpuName = 'Unknown CPU'
$logicalCores = [Environment]::ProcessorCount
try {
    $cpuObj = Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -ne $cpuObj) {
        $cpuName = ([string]$cpuObj.Name).Trim()
    }
} catch {}

$ramGiB = 0.0
try {
    $csObj = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -ne $csObj -and $null -ne $csObj.TotalPhysicalMemory) {
        $ramGiB = [Math]::Round(([double]$csObj.TotalPhysicalMemory / 1073741824.0), 2)
    }
} catch {}

$gpuNames = @()
try {
    $gpus = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue)
    foreach ($g in $gpus) {
        if (-not [string]::IsNullOrWhiteSpace([string]$g.Name)) {
            $gpuNames += ([string]$g.Name).Trim()
        }
    }
} catch {}

$gitSha = 'unknown'
try {
    $gitCmd = Get-Command -Name 'git' -ErrorAction SilentlyContinue
    if ($null -ne $gitCmd) {
        $shaOut = (& git rev-parse HEAD 2>$null)
        if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($shaOut)) {
            $gitSha = $shaOut.Trim()
        }
    }
} catch {}

Write-Log 'INFO' ("Starting OpenMix Broadcast Soak Certification | Duration={0}s | Canvas={1}@{2}fps | OutputDir={3}" -f $DurationSeconds, $Resolution, $Fps, $OutputDir)
Write-Log 'INFO' ("Ports: HTTP={0}, TCP={1}, Call={2}, SRT={3} | SampleInterval={4}s | SwitchInterval={5}s" -f $HttpPort, $TcpPort, $CallPort, $SrtPort, $SampleIntervalSeconds, $SwitchIntervalSeconds)

# Managed child process handles
$callServerProc = $null
$openmixProc = $null
$srtListenerProc = $null
$srtFeederProc = $null

# Runtime state & counters
$openmixPid = 0
$openmixVersionInfo = $null
$apiHeaderVerified = $false
$callActive = $false
$callInputId = $null
$callRotateCount = 0
$vcamActive = $false
$replayActive = $false
$replayMarkCount = 0
$replayBankCount = 0
$isoActive = $false
$recordingActive = $false
$srtListenerActive = $false
$srtFeederActive = $false
$srtIngestInputId = $null
$srtEgressStatus = 'skipped'
$srtRestartPerformed = $false
$srtRecoveredAfterRestart = $false
$srtSawDisconnectOrRestart = $false
$scoreboardInputId = $null
$dataSourceId = $null
$switchInputIds = @()
$switchCycleCount = 0
$scoreUpdateCount = 0
$overlay1OnAir = $false
$prematureExit = $false
$prematureExitCode = $null
$shutdownResult = $null
$healthOk = 0
$healthFail = 0
$diagOk = 0
$diagFail = 0
$samples = New-Object 'System.Collections.Generic.List[object]'
$runStartUtc = [DateTime]::UtcNow
$runStopwatch = [System.Diagnostics.Stopwatch]::StartNew()

# Write CSV header immediately
$csvHeader = 'timestamp_utc,elapsed_sec,pid,health_http,diag_http,revision,clock_us,input_count,recording_active,iso_active,streaming_active_channels,vcam_active,replay_recording,replay_playing,working_set_mib,private_mib,handle_count,thread_count,cpu_total_sec,cpu_interval_pct,cpu_system_pct,ffmpeg_child_count,ffmpeg_child_rss_mib,omxr_file_count,omxr_total_mib'
[System.IO.File]::WriteAllText($MetricsCsvPath, ($csvHeader + "`r`n"), $Utf8NoBom)

$prevCpuSec = $null
$prevSampleWallSec = $null

function Collect-TelemetrySample {
    param(
        [System.Diagnostics.Process]$TargetProc,
        [int]$TargetPid,
        [double]$ElapsedSec
    )
    $tsUtc = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ', $Invariant)

    $hResp = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/health' -Token $EphemeralApiToken -TimeoutSec 5 -AllowError
    if ($hResp.Ok -and $hResp.StatusCode -eq 200 -and $hResp.ApiVersion -eq '1') {
        $script:healthOk++
    } else {
        $script:healthFail++
        Write-Log 'WARN' ("Health poll failed (HTTP {0}, apiVer={1}): {2}" -f $hResp.StatusCode, $hResp.ApiVersion, $hResp.ErrorText)
    }

    $dResp = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/diagnostics' -Token $EphemeralApiToken -TimeoutSec 5 -AllowError
    if ($dResp.Ok -and $dResp.StatusCode -eq 200 -and $dResp.ApiVersion -eq '1' -and $null -ne $dResp.Json) {
        $script:diagOk++
    } else {
        $script:diagFail++
        Write-Log 'WARN' ("Diagnostics poll failed (HTTP {0}, apiVer={1}): {2}" -f $dResp.StatusCode, $dResp.ApiVersion, $dResp.ErrorText)
    }

    $wsMiB = 0.0
    $privMiB = 0.0
    $handles = 0
    $threads = 0
    $cpuSec = 0.0
    $cpuIntervalPct = 0.0
    $cpuSystemPct = 0.0

    try {
        $p = Get-Process -Id $TargetPid -ErrorAction Stop
        $wsMiB = [double]$p.WorkingSet64 / 1048576.0
        $privMiB = [double]$p.PrivateMemorySize64 / 1048576.0
        $handles = [int]$p.HandleCount
        $threads = [int]$p.Threads.Count
        $cpuSec = [double]$p.TotalProcessorTime.TotalSeconds
        if ($null -ne $script:prevCpuSec -and $null -ne $script:prevSampleWallSec) {
            $dtWall = $ElapsedSec - [double]$script:prevSampleWallSec
            if ($dtWall -gt 0.05) {
                $dtCpu = [Math]::Max(0.0, ($cpuSec - [double]$script:prevCpuSec))
                $cpuIntervalPct = ($dtCpu / $dtWall) * 100.0
                $cpuSystemPct = $cpuIntervalPct / [double]$logicalCores
            }
        }
        $script:prevCpuSec = $cpuSec
        $script:prevSampleWallSec = $ElapsedSec
    } catch {
        Write-Log 'WARN' ("Could not read OS process metrics for PID {0}: {1}" -f $TargetPid, $_.Exception.Message)
    }

    $ffStats = Get-ChildFfmpegStats -ParentPid $TargetPid
    $omxrStats = Get-OmxrStats -Directory $ReplayDir

    $rev = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'revision')) { [int64]$dResp.Json.revision } else { -1 }
    $clk = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'clock_us')) { [int64]$dResp.Json.clock_us } else { -1 }
    $inpCnt = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'input_count')) { [int]$dResp.Json.input_count } else { -1 }
    $recAct = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'recording_active')) { [bool]$dResp.Json.recording_active } else { $false }
    $isoAct = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'iso_active')) { [bool]$dResp.Json.iso_active } else { $false }
    $strCh = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'streaming_active_channels')) { [int]$dResp.Json.streaming_active_channels } else { 0 }
    $vcAct = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'virtual_camera_active')) { [bool]$dResp.Json.virtual_camera_active } else { $false }
    $repRec = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'replay_recording')) { [bool]$dResp.Json.replay_recording } else { $false }
    $repPlay = if ($null -ne $dResp.Json -and (Has-Property -Object $dResp.Json -Name 'replay_playing')) { [bool]$dResp.Json.replay_playing } else { $false }

    $rowObj = [PSCustomObject]@{
        timestamp_utc             = $tsUtc
        elapsed_sec               = $ElapsedSec
        pid                       = $TargetPid
        health_http               = $hResp.StatusCode
        diag_http                 = $dResp.StatusCode
        revision                  = $rev
        clock_us                  = $clk
        input_count               = $inpCnt
        recording_active          = $recAct
        iso_active                = $isoAct
        streaming_active_channels = $strCh
        vcam_active               = $vcAct
        replay_recording          = $repRec
        replay_playing            = $repPlay
        working_set_mib           = $wsMiB
        private_mib               = $privMiB
        handle_count              = $handles
        thread_count              = $threads
        cpu_total_sec             = $cpuSec
        cpu_interval_pct          = $cpuIntervalPct
        cpu_system_pct            = $cpuSystemPct
        ffmpeg_child_count        = $ffStats.Count
        ffmpeg_child_rss_mib      = $ffStats.RssMiB
        omxr_file_count           = $omxrStats.Count
        omxr_total_mib            = $omxrStats.TotalMiB
    }
    [void]$script:samples.Add($rowObj)

    $csvLine = Format-Inv '{0},{1:F2},{2},{3},{4},{5},{6},{7},{8},{9},{10},{11},{12},{13},{14:F2},{15:F2},{16},{17},{18:F2},{19:F2},{20:F2},{21},{22:F2},{23},{24:F2}' @(
        $tsUtc, $ElapsedSec, $TargetPid, $hResp.StatusCode, $dResp.StatusCode,
        $rev, $clk, $inpCnt, $recAct, $isoAct, $strCh, $vcAct, $repRec, $repPlay,
        $wsMiB, $privMiB, $handles, $threads, $cpuSec, $cpuIntervalPct, $cpuSystemPct,
        $ffStats.Count, $ffStats.RssMiB, $omxrStats.Count, $omxrStats.TotalMiB
    )
    [System.IO.File]::AppendAllText($MetricsCsvPath, ($csvLine + "`r`n"), $Utf8NoBom)

    Write-Log 'SAMPLE' (Format-Inv 't={0:F0}s/{1}s | RSS={2:F1}MiB Priv={3:F1}MiB | H={4} T={5} | CPU={6:F1}% | ff={7}({8:F0}MiB) | omxr={9}({10:F1}MiB) | rec={11} iso={12} vcam={13} rep={14}' @(
        $ElapsedSec, $DurationSeconds, $wsMiB, $privMiB, $handles, $threads, $cpuSystemPct,
        $ffStats.Count, $ffStats.RssMiB, $omxrStats.Count, $omxrStats.TotalMiB,
        $recAct, $isoAct, $vcAct, $repRec
    ))
    return $rowObj
}

try {
    # ========================================================================
    # 1. Start Local OpenMix Call Signaling Server (optional)
    # ========================================================================
    if (-not $SkipCall -and -not [string]::IsNullOrWhiteSpace($CallServerExe) -and (Test-Path -LiteralPath $CallServerExe)) {
        $roomTtl = [Math]::Max(14400, $DurationSeconds + 3600)
        $callEnv = @{
            'CALL_BIND_ADDR'     = (Format-Inv '127.0.0.1:{0}' @($CallPort))
            'CALL_PUBLIC_URL'    = $CallBaseUrl
            'HOST_API_KEY'       = $EphemeralCallHostKey
            'ROOM_IDLE_TTL_SECS' = [string]$roomTtl
        }
        Write-Log 'INFO' ("Starting openmix-call-server on {0}..." -f $CallBaseUrl)
        $callPid = [OpenMixSoakNative]::StartWithHiddenConsole(
            $CallServerExe,
            '',
            $OutputDir,
            (Join-Path $LogsDir 'call-server.stdout.log'),
            (Join-Path $LogsDir 'call-server.stderr.log'),
            $callEnv
        )
        $callServerProc = [System.Diagnostics.Process]::GetProcessById($callPid)

        $callReady = $false
        for ($attempt = 0; $attempt -lt 30; $attempt++) {
            Start-Sleep -Milliseconds 300
            if ($callServerProc.HasExited) {
                throw ("openmix-call-server exited prematurely with code {0}" -f $callServerProc.ExitCode)
            }
            try {
                $cz = Invoke-WebRequest -Uri ($CallBaseUrl + '/healthz') -UseBasicParsing -TimeoutSec 2
                if ([int]$cz.StatusCode -eq 200) {
                    $callReady = $true
                    break
                }
            } catch {}
        }
        if (-not $callReady) {
            throw ("Timed out waiting for openmix-call-server at {0}/healthz" -f $CallBaseUrl)
        }
        $callActive = $true
        Write-Log 'INFO' ("openmix-call-server ready (PID {0})." -f $callServerProc.Id)
    } elseif (-not $SkipCall) {
        Write-Log 'WARN' 'openmix-call-server.exe not found; skipping OpenMix Call workload.'
    }

    # ========================================================================
    # 2. Start Local FFmpeg SRT Listener & Loopback Feeder (unless -SkipSrt)
    # ========================================================================
    if (-not $SkipSrt) {
        if ([string]::IsNullOrWhiteSpace($SrtUrl)) {
            if ($ffmpegSupportsSrt) {
                Write-Log 'INFO' ("Starting local FFmpeg SRT egress listener on 127.0.0.1:{0} and SRT loopback feeder on 127.0.0.1:{1}..." -f $SrtPort, $SrtIngestPort)
                $srtListenerProc = Start-LocalFfmpegSrtListener -FfmpegPath $FfmpegPath -Port $SrtPort -LogsDir $LogsDir -Tag 'run1'
                $srtFeederProc = Start-LocalFfmpegSrtFeeder -FfmpegPath $FfmpegPath -Port $SrtIngestPort -LogsDir $LogsDir -Tag 'run1'
                $srtListenerActive = $true
                $srtFeederActive = $true
                Start-Sleep -Milliseconds 500
            } else {
                Write-Log 'WARN' 'Local ffmpeg build does not list the srt protocol; skipping local SRT listener/feeder.'
            }
        } else {
            Write-Log 'INFO' ("Using external SRT URL supplied via -SrtUrl.")
        }
    }

    # ========================================================================
    # 3. Start OpenMix Headless Studio
    # ========================================================================
    $openmixArgs = Format-Inv '--headless --http-bind 127.0.0.1:{0} --tcp-bind 127.0.0.1:{1} --audio-null' @($HttpPort, $TcpPort)
    $openmixEnv = @{
        'OPENMIX_API_TOKEN' = $EphemeralApiToken
    }
    if ($callActive) {
        $openmixArgs = $openmixArgs + (' --call-server-url ' + $CallBaseUrl)
        $openmixEnv['OPENMIX_CALL_API_KEY'] = $EphemeralCallHostKey
    }

    Write-Log 'INFO' ("Launching openmix.exe headless (WorkingDir={0})..." -f $RecordingsDir)
    $openmixPid = [OpenMixSoakNative]::StartWithHiddenConsole(
        $OpenMixExe,
        $openmixArgs,
        $RecordingsDir,
        (Join-Path $LogsDir 'openmix.stdout.log'),
        (Join-Path $LogsDir 'openmix.stderr.log'),
        $openmixEnv
    )
    $openmixProc = [System.Diagnostics.Process]::GetProcessById($openmixPid)
    Write-Log 'INFO' ("openmix.exe started (PID {0}). Waiting for /api/v1/health..." -f $openmixPid)

    $ready = $false
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        Start-Sleep -Milliseconds 500
        $openmixProc.Refresh()
        if ($openmixProc.HasExited) {
            throw ("openmix.exe exited during startup with code {0}. Inspect {1}" -f $openmixProc.ExitCode, (Join-Path $LogsDir 'openmix.stderr.log'))
        }
        $hr = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/health' -Token $EphemeralApiToken -TimeoutSec 2 -AllowError
        if ($hr.Ok -and $hr.StatusCode -eq 200 -and $null -ne $hr.Json -and $hr.Json.status -eq 'ok') {
            if ($hr.ApiVersion -ne '1') {
                throw ("Expected X-OpenMix-Api-Version: 1 on /api/v1/health, got '{0}'" -f $hr.ApiVersion)
            }
            $ready = $true
            break
        }
    }
    if (-not $ready) {
        throw ("Timed out waiting for OpenMix API at {0}/api/v1/health" -f $ApiBaseUrl)
    }

    $verResp = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/version' -Token $EphemeralApiToken
    if ($verResp.ApiVersion -ne '1' -or $null -eq $verResp.Json -or [int]$verResp.Json.api_major -ne 1) {
        throw 'Failed API v1 version contract check on GET /api/v1/version.'
    }
    $openmixVersionInfo = $verResp.Json
    $apiHeaderVerified = $true
    Write-Log 'INFO' ("OpenMix API v{0} ready (app={1}, preset_schema={2}, X-OpenMix-Api-Version=1)." -f $openmixVersionInfo.api_version, $openmixVersionInfo.app_version, $openmixVersionInfo.preset_schema_version)

    # ========================================================================
    # 4. Configure Full Broadcast Studio Workload via Frozen API v1
    # ========================================================================
    Write-Log 'INFO' ("Configuring production canvas {0}x{1} @ {2}/1 fps, 48000 Hz..." -f $ProdWidth, $ProdHeight, $Fps)
    [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
        SetProductionSettings = @{
            width                 = $ProdWidth
            height                = $ProdHeight
            frame_rate            = @{ num = $Fps; den = 1 }
            sample_rate_hz        = 48000
            tally_includes_layers = $true
        }
    })

    # Inspect default studio inputs (Slot 1 = SMPTE Color Bars, Slot 2 = Moving Test Pattern + audio clapper).
    $stateResp = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/state' -Token $EphemeralApiToken
    $initialInputs = @()
    if ($null -ne $stateResp.Json -and (Has-Property -Object $stateResp.Json -Name 'inputs') -and $null -ne $stateResp.Json.inputs) {
        $initialInputs = @($stateResp.Json.inputs)
    }
    foreach ($inp in $initialInputs) {
        $switchInputIds += [string]$inp.id
    }

    # Add synthetic animated test patterns so we have 4 primary switching cameras.
    $extraPatterns = @(
        @{ Title = 'Soak Camera 3 (Checkerboard)'; Short = 'Cam 3'; Cat = 'Blue';  Pattern = 'Checkerboard' },
        @{ Title = 'Soak Camera 4 (Motion Grid)';  Short = 'Cam 4'; Cat = 'Green'; Pattern = 'Grid' }
    )
    foreach ($pat in $extraPatterns) {
        $newId = [Guid]::NewGuid().ToString()
        [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
            AddInput = @{
                id              = $newId
                title           = $pat.Title
                short_title     = $pat.Short
                category        = $pat.Cat
                source          = @{
                    kind     = 'test_pattern'
                    pattern  = $pat.Pattern
                    animated = $true
                }
                insert_at       = $null
                auto_assign_bus = $true
            }
        })
        $switchInputIds += $newId
    }

    # Ensure at least 4 camera inputs even if default inputs were disabled.
    while ($switchInputIds.Count -lt 4) {
        $padId = [Guid]::NewGuid().ToString()
        [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
            AddInput = @{
                id              = $padId
                title           = ('Soak Camera ' + ($switchInputIds.Count + 1))
                short_title     = ('Cam ' + ($switchInputIds.Count + 1))
                category        = 'Cyan'
                source          = @{
                    kind     = 'test_pattern'
                    pattern  = 'MovingSweep'
                    animated = $true
                }
                insert_at       = $null
                auto_assign_bus = $true
            }
        })
        $switchInputIds += $padId
    }

    # Add Animated Scoreboard Title input + Live JSON Data Source + Bindings
    $scoreboardInputId = [Guid]::NewGuid().ToString()
    [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
        AddInput = @{
            id              = $scoreboardInputId
            title           = 'Soak Live Scoreboard'
            short_title     = 'Scoreboard'
            category        = 'Yellow'
            source          = @{
                kind          = 'title'
                template_path = 'builtin://scoreboard'
            }
            insert_at       = $null
            auto_assign_bus = $true
        }
    })

    $initialScoreObj = [ordered]@{
        home     = [ordered]@{ team = 'OPENMIX'; score = '0' }
        away     = [ordered]@{ team = 'SOAK';    score = '0' }
        clock    = '00:00:00'
        headline = 'V1.0.0 SOAK CERTIFICATION'
    }
    Write-Utf8Atomic -TargetPath $ScoreJsonPath -Content (ConvertTo-Json -InputObject $initialScoreObj -Depth 6)

    $dsResp = Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/data-sources' -Token $EphemeralApiToken -Body @{
        name         = 'Soak Live Score Feed'
        enabled      = $true
        kind         = @{
            kind             = 'json_file'
            path             = $ScoreJsonPath
            poll_interval_ms = 500
        }
        selected_row = 0
    }
    $dataSourceId = [string]$dsResp.Json.id
    $bindings = @(
        @{ field_name = 'home_team';  selector = 'home.team';  fallback = 'OPENMIX' },
        @{ field_name = 'home_score'; selector = 'home.score'; fallback = '0' },
        @{ field_name = 'away_team';  selector = 'away.team';  fallback = 'SOAK' },
        @{ field_name = 'away_score'; selector = 'away.score'; fallback = '0' },
        @{ field_name = 'clock';      selector = 'clock';      fallback = '00:00:00' },
        @{ field_name = 'headline';   selector = 'headline';   fallback = 'SOAK' }
    )
    foreach ($b in $bindings) {
        [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/data-bindings' -Token $EphemeralApiToken -Body @{
            input_id        = $scoreboardInputId
            field_name      = $b.field_name
            target_kind     = 'Text'
            source_id       = $dataSourceId
            selector        = $b.selector
            format_template = ''
            fallback        = $b.fallback
        })
    }
    Write-Log 'INFO' ("Bound live JSON data source {0} to Scoreboard title {1}." -f $dataSourceId, $scoreboardInputId)

    # Add Replay A input & start Disk (.omxr) 4-camera rolling buffer (unless -SkipReplay)
    if (-not $SkipReplay) {
        $replayInputId = [Guid]::NewGuid().ToString()
        [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
            AddInput = @{
                id              = $replayInputId
                title           = 'Instant Replay A'
                short_title     = 'Replay A'
                category        = 'Orange'
                source          = @{
                    kind    = 'replay'
                    channel = 'a'
                }
                insert_at       = $null
                auto_assign_bus = $true
            }
        })

        $camMap = @{
            '1' = $switchInputIds[0]
            '2' = $switchInputIds[1]
            '3' = $switchInputIds[2]
            '4' = $switchInputIds[3]
        }
        [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/config' -Token $EphemeralApiToken -Body @{
            camera_inputs         = $camMap
            storage_mode          = 'disk'
            storage_directory     = $ReplayDir
            buffer_seconds        = 60
            max_memory_mb         = 512
            min_free_disk_mb      = 512
            capture_profile       = 'p720'
            jpeg_quality          = 82
            slow_mo_mode          = 'blend'
            audio_mode            = 'mute_in_slow_mo'
            default_speed         = 0.5
            default_clip_seconds  = 5
            transition_in         = 'Fade'
            transition_in_ms      = 500
            transition_out        = 'Fade'
            transition_out_ms     = 500
            auto_return_to_live   = $true
            playlist_crossfade_ms = 250
        })
        [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/recording' -Token $EphemeralApiToken -Body @{
            active = $true
        })
        $replayActive = $true
        Write-Log 'INFO' ("Instant Replay Disk (.omxr) rolling 60s store started in {0}." -f $ReplayDir)
    }

    # Add SRT NetworkStream loopback input (if local feeder or external -SrtUrl provided)
    if (-not $SkipSrt) {
        $srtPullUrl = $null
        if ($srtFeederActive) {
            $srtPullUrl = Format-Inv 'srt://127.0.0.1:{0}?mode=caller&latency=200000' @($SrtIngestPort)
        } elseif (-not [string]::IsNullOrWhiteSpace($SrtUrl)) {
            $srtPullUrl = $SrtUrl
        }
        if (-not [string]::IsNullOrWhiteSpace($srtPullUrl)) {
            $srtIngestInputId = [Guid]::NewGuid().ToString()
            [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
                AddInput = @{
                    id              = $srtIngestInputId
                    title           = 'Soak SRT Feed'
                    short_title     = 'SRT'
                    category        = 'Purple'
                    source          = @{
                        kind       = 'network_stream'
                        protocol   = 'Srt'
                        url        = $srtPullUrl
                        latency_ms = 200
                    }
                    insert_at       = $null
                    auto_assign_bus = $true
                }
            })
            Write-Log 'INFO' ("Added live SRT NetworkStream input {0}." -f $srtIngestInputId)
        }
    }

    # Configure OpenMix Call room/slot (if local call server active)
    if ($callActive) {
        [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/calls/server' -Token $EphemeralApiToken -Body @{
            server_url   = $CallBaseUrl
            host_api_key = $EphemeralCallHostKey
        })
        $createCallResp = Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/calls' -Token $EphemeralApiToken -Body @{
            label               = 'Soak Guest 1'
            server_url          = $CallBaseUrl
            title               = 'OpenMix Call Guest 1'
            return_video        = 'Program'
            return_audio        = @{ mode = 'mix_minus'; bus = 'Master' }
            return_video_preset = 'high720p30'
            relay_only          = $false
        }
        $callInputId = [string]$createCallResp.Json.input_id
        Write-Log 'INFO' ("Created OpenMix Call input {0} connected to {1}." -f $callInputId, $CallBaseUrl)
    }

    # Enable Virtual Camera (unless -SkipVcam)
    if (-not $SkipVcam) {
        $vcResp = Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/outputs/virtual-camera' -Token $EphemeralApiToken -Body @{
            active       = $true
            source       = 'Program'
            name         = 'OpenMix Soak Virtual Camera'
            pixel_format = 'NV12'
        }
        if ($null -ne $vcResp.Json -and (Has-Property -Object $vcResp.Json -Name 'active')) {
            $vcamActive = [bool]$vcResp.Json.active
            Write-Log 'INFO' ("Virtual Camera active={0} backend='{1}'." -f $vcamActive, $vcResp.Json.backend)
        }
    }

    # Start ISO Recorder on first 2 inputs (unless -SkipIso)
    if (-not $SkipIso) {
        $isoInputs = @($switchInputIds[0], $switchInputIds[1])
        [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
            SetIsoRecorderInputs = @{
                inputs = $isoInputs
            }
        })
        [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
            SetIsoRecorder = @{
                active = $true
            }
        })
        $isoActive = $true
        Write-Log 'INFO' ("ISO Recorder started for 2 inputs into {0}." -f $RecordingsDir)
    }

    # Start Main Program MKV Recording
    [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
        SetRecording = @{
            active = $true
        }
    })
    $recordingActive = $true
    Write-Log 'INFO' ("Main Program MKV recording started in {0}." -f $RecordingsDir)

    # Trigger SRT Stream Channel 1 (unless -SkipSrt). Note: in headless mode without
    # a pre-populated StreamOutputProfile, core accepts SetStreaming and reports channel status.
    if (-not $SkipSrt) {
        $stCmd = Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
            SetStreaming = @{
                channel = 1
                active  = $true
            }
        } -AllowError
        if ($stCmd.Ok) {
            Start-Sleep -Milliseconds 600
            $stSnap = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/state' -Token $EphemeralApiToken -AllowError
            if ($stSnap.Ok -and $null -ne $stSnap.Json -and (Has-Property -Object $stSnap.Json -Name 'outputs')) {
                $ch1 = $stSnap.Json.outputs.streaming.channels[0]
                $srtEgressStatus = ConvertTo-Json -InputObject $ch1.status -Depth 4 -Compress
                Write-Log 'INFO' ("Stream Channel 1 status after start: {0}" -f $srtEgressStatus)
            }
        } else {
            $srtEgressStatus = 'command_error'
            Write-Log 'WARN' ("SetStreaming channel 1 returned error: {0}" -f $stCmd.ErrorText)
        }
    }

    # Put Scoreboard on Overlay 1 initially and trigger intro animation
    [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
        OverlayIn = @{
            channel = 'Channel1'
            input   = $scoreboardInputId
        }
    })
    $overlay1OnAir = $true
    [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path ("/api/v1/titles/{0}/animation" -f $scoreboardInputId) -Token $EphemeralApiToken -Body @{
        action = 'intro'
    } -AllowError)

    # ========================================================================
    # 5. Main Continuous Broadcast Soak Loop
    # ========================================================================
    $runStopwatch.Restart()
    $nextSampleAt = 0.0
    $nextSwitchAt = [double]$SwitchIntervalSeconds
    $replayCycleInterval = [double][Math]::Max(20, ($SwitchIntervalSeconds * 3))
    $nextReplayAt = [double][Math]::Min([Math]::Max(15.0, ($DurationSeconds * 0.25)), $replayCycleInterval)
    $replayReturnAt = $null
    $nextCallCheckAt = [double][Math]::Min(120.0, [Math]::Max(20.0, ($DurationSeconds * 0.35)))
    $srtRestartAt = if (($srtListenerActive -or $srtFeederActive) -and $DurationSeconds -ge 60) { [double]$DurationSeconds * 0.5 } else { [double]::PositiveInfinity }
    $transitions = @('Cut', 'Fade', 'Wipe', 'Slide')
    $homeScore = 0
    $awayScore = 0

    Write-Log 'INFO' ("Entering main broadcast soak loop for {0}s..." -f $DurationSeconds)

    while ($true) {
        $elapsed = $runStopwatch.Elapsed.TotalSeconds
        if ($elapsed -ge [double]$DurationSeconds) {
            break
        }

        $openmixProc.Refresh()
        if ($openmixProc.HasExited) {
            $prematureExit = $true
            $prematureExitCode = $openmixProc.ExitCode
            Write-Log 'ERROR' ("openmix.exe exited prematurely at t={0:F1}s with exit code {1}!" -f $elapsed, $prematureExitCode)
            break
        }

        # (a) Periodic Telemetry Sample
        if ($elapsed -ge $nextSampleAt) {
            [void](Collect-TelemetrySample -TargetProc $openmixProc -TargetPid $openmixPid -ElapsedSec $elapsed)
            $nextSampleAt = $elapsed + [double]$SampleIntervalSeconds

            # Check SRT source recovery if mid-soak restart already happened
            if ($srtRestartPerformed -and -not $srtRecoveredAfterRestart -and -not [string]::IsNullOrWhiteSpace($srtIngestInputId)) {
                $sCheck = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/state' -Token $EphemeralApiToken -TimeoutSec 5 -AllowError
                if ($sCheck.Ok -and $null -ne $sCheck.Json) {
                    foreach ($inp in @($sCheck.Json.inputs)) {
                        if ([string]$inp.id -eq $srtIngestInputId) {
                            $hStr = [string]$inp.health
                            if ($hStr -eq 'Ready') {
                                $srtRecoveredAfterRestart = $true
                                Write-Log 'INFO' ("SRT ingest input recovered to Ready after mid-soak listener restart (t={0:F1}s)." -f $elapsed)
                            }
                        }
                    }
                }
            }
        }

        # (b) Complete pending Replay return-to-live
        if ($null -ne $replayReturnAt -and $elapsed -ge [double]$replayReturnAt) {
            [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/channel/a/transport' -Token $EphemeralApiToken -Body @{
                action         = 'stop'
                return_to_live = $true
            } -AllowError)
            $replayReturnAt = $null
        }

        # (c) Periodic Switching, Overlay Toggle & Atomic Live JSON Score Update
        if ($elapsed -ge $nextSwitchAt) {
            $switchCycleCount++
            $targetIdx = $switchCycleCount % $switchInputIds.Count
            $targetInputId = $switchInputIds[$targetIdx]
            $txKind = $transitions[$switchCycleCount % $transitions.Count]

            if ($txKind -eq 'Cut') {
                [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
                    SetPreview = @{ mix = 'Main'; input = $targetInputId }
                } -AllowError)
                [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
                    Cut = @{ mix = 'Main' }
                } -AllowError)
            } else {
                [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
                    StartTransition = @{
                        mix          = 'Main'
                        kind         = $txKind
                        duration_ms  = 500
                        target_input = $targetInputId
                    }
                } -AllowError)
            }

            # Toggle Overlay 1 every 2nd switch cycle
            if (($switchCycleCount % 2) -eq 0) {
                [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{
                    OverlayToggle = @{
                        channel = 'Channel1'
                        input   = $scoreboardInputId
                    }
                } -AllowError)
                $overlay1OnAir = -not $overlay1OnAir
                $animAction = if ($overlay1OnAir) { 'intro' } else { 'outro' }
                [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path ("/api/v1/titles/{0}/animation" -f $scoreboardInputId) -Token $EphemeralApiToken -Body @{
                    action = $animAction
                } -AllowError)
            }

            # Atomic live-score.json update
            if (($switchCycleCount % 2) -eq 1) { $homeScore++ } else { $awayScore++ }
            $tsSpan = [TimeSpan]::FromSeconds([Math]::Floor($elapsed))
            $clockStr = Format-Inv '{0:00}:{1:00}:{2:00}' @([int]$tsSpan.TotalHours, $tsSpan.Minutes, $tsSpan.Seconds)
            $scorePayload = [ordered]@{
                home     = [ordered]@{ team = 'OPENMIX'; score = [string]$homeScore }
                away     = [ordered]@{ team = 'SOAK';    score = [string]$awayScore }
                clock    = $clockStr
                headline = (Format-Inv 'SOAK CYCLE #{0} ({1})' @($switchCycleCount, $txKind))
            }
            Write-Utf8Atomic -TargetPath $ScoreJsonPath -Content (ConvertTo-Json -InputObject $scorePayload -Depth 6)
            $scoreUpdateCount++
            if (($scoreUpdateCount % 5) -eq 0 -and -not [string]::IsNullOrWhiteSpace($dataSourceId)) {
                [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path ("/api/v1/data-sources/{0}/refresh" -f $dataSourceId) -Token $EphemeralApiToken -AllowError)
            }

            $nextSwitchAt = $elapsed + [double]$SwitchIntervalSeconds
        }

        # (d) Periodic Replay Quick-Mark (-5s) & Brief Playback (with Bank 1 rolling cleanup)
        if ($replayActive -and $null -eq $replayReturnAt -and $elapsed -ge $nextReplayAt -and ($DurationSeconds - $elapsed) -ge 10.0) {
            # Unpin older highlights so rolling .omxr disk store stays strictly bounded over 4+ hours.
            if ($replayBankCount -ge 2) {
                [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/banks/1/clear' -Token $EphemeralApiToken -AllowError)
                $replayBankCount = 0
            }
            $markResp = Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/mark' -Token $EphemeralApiToken -Body @{
                action  = 'last_seconds'
                seconds = 5
                name    = (Format-Inv 'Soak Highlight #{0}' @(($replayMarkCount + 1)))
                bank    = 1
                camera  = 1
                speed   = 0.5
            } -AllowError
            if ($markResp.Ok) {
                $replayMarkCount++
                $replayBankCount++
                $playResp = Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/channel/a/transport' -Token $EphemeralApiToken -Body @{
                    action = 'play_last'
                    camera = 1
                    speed  = 0.5
                    to_air = $true
                } -AllowError
                if ($playResp.Ok) {
                    $replayReturnAt = $elapsed + 3.0
                }
            }
            $nextReplayAt = $elapsed + $replayCycleInterval
        }

        # (e) Periodic OpenMix Call Status & Invite Rotation Check
        if ($callActive -and -not [string]::IsNullOrWhiteSpace($callInputId) -and $elapsed -ge $nextCallCheckAt) {
            $callsList = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/calls' -Token $EphemeralApiToken -AllowError
            if ($callsList.Ok) {
                $rotResp = Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path ("/api/v1/calls/{0}/rotate" -f $callInputId) -Token $EphemeralApiToken -AllowError
                if ($rotResp.Ok) {
                    $callRotateCount++
                }
            }
            $nextCallCheckAt = $elapsed + 120.0
        }

        # (f) Mid-Soak Local SRT Listener Restart (~50% duration) for Reconnect Resilience
        if (-not $srtRestartPerformed -and $elapsed -ge $srtRestartAt) {
            Write-Log 'INFO' ("Mid-soak SRT resilience test at t={0:F1}s: restarting local FFmpeg SRT listener/feeder for 2s..." -f $elapsed)
            $srtSawDisconnectOrRestart = $true
            if ($srtListenerActive) {
                Stop-HelperProcess -Process $srtListenerProc
                $srtListenerProc = $null
            }
            if ($srtFeederActive) {
                Stop-HelperProcess -Process $srtFeederProc
                $srtFeederProc = $null
            }
            Start-Sleep -Seconds 2
            if ($srtListenerActive) {
                $srtListenerProc = Start-LocalFfmpegSrtListener -FfmpegPath $FfmpegPath -Port $SrtPort -LogsDir $LogsDir -Tag 'run2'
            }
            if ($srtFeederActive) {
                $srtFeederProc = Start-LocalFfmpegSrtFeeder -FfmpegPath $FfmpegPath -Port $SrtIngestPort -LogsDir $LogsDir -Tag 'run2'
            }
            $srtRestartPerformed = $true
            Write-Log 'INFO' 'Local FFmpeg SRT listener/feeder restarted; monitoring reconnect recovery.'
        }

        Start-Sleep -Milliseconds 500
    }

    $actualElapsedSec = $runStopwatch.Elapsed.TotalSeconds

    # Final pre-shutdown telemetry sample (if still alive)
    $openmixProc.Refresh()
    if (-not $openmixProc.HasExited) {
        [void](Collect-TelemetrySample -TargetProc $openmixProc -TargetPid $openmixPid -ElapsedSec $actualElapsedSec)

        # ====================================================================
        # 6. Clean Output Stop & Graceful Studio Shutdown
        # ====================================================================
        Write-Log 'INFO' 'Stopping active outputs cleanly via API v1...'
        if ($null -ne $replayReturnAt) {
            [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/channel/a/transport' -Token $EphemeralApiToken -Body @{
                action         = 'stop'
                return_to_live = $true
            } -AllowError)
        }
        [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{ SetRecording = @{ active = $false } } -AllowError)
        if ($isoActive) {
            [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{ SetIsoRecorder = @{ active = $false } } -AllowError)
        }
        if (-not $SkipSrt) {
            [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{ SetStreaming = @{ channel = $null; active = $false } } -AllowError)
            if (-not [string]::IsNullOrWhiteSpace($srtIngestInputId)) {
                [void](Invoke-CoreCommand -BaseUrl $ApiBaseUrl -Token $EphemeralApiToken -Command @{ RemoveInput = @{ id = $srtIngestInputId } } -AllowError)
            }
        }
        if (-not $SkipVcam) {
            [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/outputs/virtual-camera' -Token $EphemeralApiToken -Body @{ active = $false } -AllowError)
        }
        if ($replayActive) {
            [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/banks/1/clear' -Token $EphemeralApiToken -AllowError)
            [void](Invoke-OpenMixApi -Method 'POST' -BaseUrl $ApiBaseUrl -Path '/api/v1/replay/recording' -Token $EphemeralApiToken -Body @{ active = $false } -AllowError)
        }

        # Wait up to 20s for recording/ISO FFmpeg writers to flush and close containers cleanly.
        Write-Log 'INFO' 'Waiting for recording/ISO writers to flush and finalize MKV containers...'
        for ($w = 0; $w -lt 40; $w++) {
            Start-Sleep -Milliseconds 500
            $dFinal = Invoke-OpenMixApi -Method 'GET' -BaseUrl $ApiBaseUrl -Path '/api/v1/diagnostics' -Token $EphemeralApiToken -TimeoutSec 3 -AllowError
            $ffNow = Get-ChildFfmpegStats -ParentPid $openmixPid
            if ($dFinal.Ok -and $null -ne $dFinal.Json -and (-not [bool]$dFinal.Json.recording_active) -and (-not [bool]$dFinal.Json.iso_active) -and $ffNow.Count -eq 0) {
                break
            }
        }

        $shutdownResult = Stop-ProcessGracefully -Process $openmixProc -Label 'openmix.exe' -WaitSeconds 15
    } else {
        $shutdownResult = [PSCustomObject]@{
            CleanExit = $false
            ExitCode  = $prematureExitCode
            Method    = 'premature_exit'
        }
    }
} finally {
    # Always clean up harness-owned helper processes so nothing leaks on abort or error.
    Stop-HelperProcess -Process $srtListenerProc
    Stop-HelperProcess -Process $srtFeederProc
    Stop-HelperProcess -Process $callServerProc
    if ($null -ne $openmixProc) {
        try {
            $openmixProc.Refresh()
            if (-not $openmixProc.HasExited) {
                $openmixProc.Kill()
                [void]$openmixProc.WaitForExit(3000)
            }
        } catch {}
        try { $openmixProc.Dispose() } catch {}
    }
}

# Wait 3 seconds after clean shutdown and assert zero orphaned children & zero leftover .omxr files.
Start-Sleep -Seconds 3
$orphanedFfmpeg = if ($openmixPid -gt 0) { Get-ChildFfmpegStats -ParentPid $openmixPid } else { [PSCustomObject]@{ Count = 0; RssMiB = 0.0; Pids = @() } }
$leftoverOmxr = Get-OmxrStats -Directory $ReplayDir

Write-Log 'INFO' ("Post-shutdown cleanup check: orphaned_ffmpeg={0}, leftover_omxr={1}." -f $orphanedFfmpeg.Count, $leftoverOmxr.Count)

# ============================================================================
# 7. Media Integrity Audit (ffprobe + ffmpeg -v error -xerror)
# ============================================================================
Write-Log 'INFO' ("Auditing recorded media in {0}..." -f $RecordingsDir)
$allMediaFiles = @(Get-ChildItem -LiteralPath $RecordingsDir -File -ErrorAction SilentlyContinue | Where-Object {
    $_.Extension -match '^\.(mkv|mp4|mov)$'
} | Sort-Object Name)

$programAudits = New-Object 'System.Collections.Generic.List[object]'
$isoAudits = New-Object 'System.Collections.Generic.List[object]'

foreach ($mf in $allMediaFiles) {
    $isIso = ($mf.Name -match '_ISO_Slot\d+_')
    $role = if ($isIso) { 'iso' } else { 'program' }
    Write-Log 'INFO' ("Auditing {0} file: {1} ({2:F2} MiB)..." -f $role, $mf.Name, ([double]$mf.Length / 1048576.0))
    $auditObj = Invoke-MediaAudit -FilePath $mf.FullName -Role $role -FfprobePath $FfprobePath -FfmpegPath $FfmpegPath -TargetFps $Fps
    if ($isIso) {
        [void]$isoAudits.Add($auditObj)
    } else {
        [void]$programAudits.Add($auditObj)
    }
}

# ============================================================================
# 8. Statistical Analysis & SPEC-14 Section 5.2 Certification Gate Evaluation
# ============================================================================
$warmupSeconds = [Math]::Min(900.0, ([double]$DurationSeconds * 0.25))
$sampleArray = @($samples.ToArray())
$postWarmup = @($sampleArray | Where-Object { [double]$_.elapsed_sec -ge $warmupSeconds })
if ($postWarmup.Count -lt 2) {
    $postWarmup = $sampleArray
}

$tHours = New-Object 'System.Collections.Generic.List[double]'
$privList = New-Object 'System.Collections.Generic.List[double]'
$handleList = New-Object 'System.Collections.Generic.List[double]'
$omxrMibList = New-Object 'System.Collections.Generic.List[double]'

foreach ($s in $postWarmup) {
    [void]$tHours.Add([double]$s.elapsed_sec / 3600.0)
    [void]$privList.Add([double]$s.private_mib)
    [void]$handleList.Add([double]$s.handle_count)
    [void]$omxrMibList.Add([double]$s.omxr_total_mib)
}

$memSlopeMiBPerHr = Measure-LinearSlope -Xs $tHours.ToArray() -Ys $privList.ToArray()
$handleSlopePerHr = Measure-LinearSlope -Xs $tHours.ToArray() -Ys $handleList.ToArray()
$omxrSlopeMiBPerHr = Measure-LinearSlope -Xs $tHours.ToArray() -Ys $omxrMibList.ToArray()

$peakRssMiB = 0.0
$peakPrivMiB = 0.0
$peakHandles = 0
$peakThreads = 0
$maxOmxrFiles = 0
$maxOmxrMiB = 0.0
$avgCpuSystemPct = 0.0
$cpuSamplesCount = 0

foreach ($s in $sampleArray) {
    if ([double]$s.working_set_mib -gt $peakRssMiB) { $peakRssMiB = [double]$s.working_set_mib }
    if ([double]$s.private_mib -gt $peakPrivMiB) { $peakPrivMiB = [double]$s.private_mib }
    if ([int]$s.handle_count -gt $peakHandles) { $peakHandles = [int]$s.handle_count }
    if ([int]$s.thread_count -gt $peakThreads) { $peakThreads = [int]$s.thread_count }
    if ([int]$s.omxr_file_count -gt $maxOmxrFiles) { $maxOmxrFiles = [int]$s.omxr_file_count }
    if ([double]$s.omxr_total_mib -gt $maxOmxrMiB) { $maxOmxrMiB = [double]$s.omxr_total_mib }
    if ([double]$s.elapsed_sec -gt 0.0) {
        $avgCpuSystemPct += [double]$s.cpu_system_pct
        $cpuSamplesCount++
    }
}
if ($cpuSamplesCount -gt 0) {
    $avgCpuSystemPct = $avgCpuSystemPct / [double]$cpuSamplesCount
}

$postWarmupHandleStart = if ($postWarmup.Count -gt 0) { [int]$postWarmup[0].handle_count } else { 0 }
$postWarmupHandleEnd = if ($postWarmup.Count -gt 0) { [int]$postWarmup[$postWarmup.Count - 1].handle_count } else { 0 }
$postWarmupHandleDelta = $postWarmupHandleEnd - $postWarmupHandleStart

$postWarmupThreadStart = if ($postWarmup.Count -gt 0) { [int]$postWarmup[0].thread_count } else { 0 }
$postWarmupThreadEnd = if ($postWarmup.Count -gt 0) { [int]$postWarmup[$postWarmup.Count - 1].thread_count } else { 0 }
$postWarmupThreadDelta = $postWarmupThreadEnd - $postWarmupThreadStart

$finalElapsedSec = $runStopwatch.Elapsed.TotalSeconds

# --- Gate 1: Zero Crashes / Zero Restarts & Clean Exit ---
$g1Reasons = New-Object 'System.Collections.Generic.List[string]'
if ($prematureExit) { [void]$g1Reasons.Add("openmix.exe exited prematurely (code $prematureExitCode)") }
if ($finalElapsedSec -lt ([double]$DurationSeconds - 1.0)) { [void]$g1Reasons.Add((Format-Inv 'elapsed {0:F1}s < target {1}s' @($finalElapsedSec, $DurationSeconds))) }
if ($null -eq $shutdownResult -or -not $shutdownResult.CleanExit) {
    $ec = if ($null -ne $shutdownResult) { [string]$shutdownResult.ExitCode } else { 'null' }
    $meth = if ($null -ne $shutdownResult) { [string]$shutdownResult.Method } else { 'none' }
    [void]$g1Reasons.Add("non-clean exit (exit_code=$ec, method=$meth)")
}
if ($orphanedFfmpeg.Count -gt 0) { [void]$g1Reasons.Add("orphaned ffmpeg.exe count=$($orphanedFfmpeg.Count)") }
if ($leftoverOmxr.Count -gt 0) { [void]$g1Reasons.Add("leftover .omxr files=$($leftoverOmxr.Count)") }
$gate1Pass = ($g1Reasons.Count -eq 0)

# --- Gate 2: Memory Stability (Zero Leak) ---
$g2Reasons = New-Object 'System.Collections.Generic.List[string]'
if ($sampleArray.Count -lt 2) { [void]$g2Reasons.Add('insufficient telemetry samples') }
if ($memSlopeMiBPerHr -gt 10.0) { [void]$g2Reasons.Add((Format-Inv 'private memory slope {0:F2} MiB/hr > 10.0 MiB/hr' @($memSlopeMiBPerHr))) }
if ($peakRssMiB -ge 2048.0) { [void]$g2Reasons.Add((Format-Inv 'peak RSS {0:F1} MiB >= 2048.0 MiB' @($peakRssMiB))) }
$gate2Pass = ($g2Reasons.Count -eq 0)

# --- Gate 3: Handle & Thread Stability ---
$g3Reasons = New-Object 'System.Collections.Generic.List[string]'
if ($postWarmupHandleDelta -gt 250) { [void]$g3Reasons.Add("post-warmup handle delta $postWarmupHandleDelta > 250") }
if ($DurationSeconds -ge 300 -and $handleSlopePerHr -gt 50.0) { [void]$g3Reasons.Add((Format-Inv 'handle slope {0:F1}/hr > 50/hr' @($handleSlopePerHr))) }
if ($postWarmupThreadDelta -gt 25) { [void]$g3Reasons.Add("post-warmup thread delta $postWarmupThreadDelta > 25") }
$gate3Pass = ($g3Reasons.Count -eq 0)

# --- Gate 4: Media Integrity & Sync ---
$g4Reasons = New-Object 'System.Collections.Generic.List[string]'
if ($programAudits.Count -lt 1) {
    [void]$g4Reasons.Add('no Program MKV recording found')
} else {
    foreach ($pa in $programAudits) {
        if (-not $pa.ffprobe_ok) { [void]$g4Reasons.Add("program $($pa.name): ffprobe failed") }
        if (-not $pa.decode_ok) { [void]$g4Reasons.Add("program $($pa.name): ffmpeg decode errors=$($pa.decode_error_count)") }
        if ($null -eq $pa.video_fps) {
            [void]$g4Reasons.Add("program $($pa.name): missing video fps")
        } elseif ([double]$pa.fps_error_pct -gt 0.5) {
            [void]$g4Reasons.Add((Format-Inv 'program {0}: fps={1:F3} ({2:F2}% off {3} fps, limit 0.5%)' @($pa.name, $pa.video_fps, $pa.fps_error_pct, $Fps)))
        }
        if (-not $pa.has_audio) {
            [void]$g4Reasons.Add("program $($pa.name): missing audio stream")
        } elseif ($null -eq $pa.av_delta_ms) {
            [void]$g4Reasons.Add("program $($pa.name): could not compute A/V duration delta")
        } elseif ([double]$pa.av_delta_ms -gt 250.0) {
            [void]$g4Reasons.Add((Format-Inv 'program {0}: A/V delta {1:F1}ms > 250ms' @($pa.name, $pa.av_delta_ms)))
        }
    }
}
if (-not $SkipIso) {
    if ($isoAudits.Count -lt 2) {
        [void]$g4Reasons.Add("expected >= 2 ISO recordings, found $($isoAudits.Count)")
    }
    foreach ($ia in $isoAudits) {
        if (-not $ia.ffprobe_ok) { [void]$g4Reasons.Add("iso $($ia.name): ffprobe failed") }
        if (-not $ia.decode_ok) { [void]$g4Reasons.Add("iso $($ia.name): ffmpeg decode errors=$($ia.decode_error_count)") }
        if ($null -ne $ia.video_fps -and [double]$ia.fps_error_pct -gt 0.5) {
            [void]$g4Reasons.Add((Format-Inv 'iso {0}: fps={1:F3} ({2:F2}% off {3} fps, limit 0.5%)' @($ia.name, $ia.video_fps, $ia.fps_error_pct, $Fps)))
        }
        if ($ia.has_audio -and $null -ne $ia.av_delta_ms -and [double]$ia.av_delta_ms -gt 250.0) {
            [void]$g4Reasons.Add((Format-Inv 'iso {0}: A/V delta {1:F1}ms > 250ms' @($ia.name, $ia.av_delta_ms)))
        }
    }
}
$gate4Pass = ($g4Reasons.Count -eq 0)

# --- Gate 5: Bounded Replay Disk Store ---
$g5Reasons = New-Object 'System.Collections.Generic.List[string]'
if (-not $SkipReplay) {
    if ($maxOmxrFiles -le 0) { [void]$g5Reasons.Add('no .omxr replay segments observed during run') }
    if ($maxOmxrMiB -gt 4096.0) { [void]$g5Reasons.Add((Format-Inv 'peak .omxr disk usage {0:F1} MiB > 4096 MiB' @($maxOmxrMiB))) }
    if ($DurationSeconds -ge 300 -and $omxrSlopeMiBPerHr -gt 100.0) { [void]$g5Reasons.Add((Format-Inv 'post-warmup .omxr slope {0:F1} MiB/hr > 100 MiB/hr' @($omxrSlopeMiBPerHr))) }
    if ($leftoverOmxr.Count -gt 0) { [void]$g5Reasons.Add("leftover .omxr files after shutdown=$($leftoverOmxr.Count)") }
}
$gate5Pass = ($g5Reasons.Count -eq 0)

# --- Gate 6: API Responsiveness ---
$g6Reasons = New-Object 'System.Collections.Generic.List[string]'
if (-not $apiHeaderVerified) { [void]$g6Reasons.Add('X-OpenMix-Api-Version: 1 header not verified') }
if ($healthOk -lt 1 -or $healthFail -gt 0) { [void]$g6Reasons.Add("health polls ok=$healthOk fail=$healthFail") }
if ($diagOk -lt 1 -or $diagFail -gt 0) { [void]$g6Reasons.Add("diagnostics polls ok=$diagOk fail=$diagFail") }
$gate6Pass = ($g6Reasons.Count -eq 0)

$allGatesPass = ($gate1Pass -and $gate2Pass -and $gate3Pass -and $gate4Pass -and $gate5Pass -and $gate6Pass)

$gates = @(
    [ordered]@{
        id      = 1
        name    = 'Zero Crashes / Zero Restarts & Clean Exit'
        passed  = $gate1Pass
        details = if ($gate1Pass) { Format-Inv 'PID {0} ran continuously for {1:F1}s, clean exit 0, 0 orphaned ffmpeg, 0 leftover .omxr' @($openmixPid, $finalElapsedSec) } else { ($g1Reasons.ToArray() -join '; ') }
    },
    [ordered]@{
        id      = 2
        name    = 'Memory Stability (Zero Leak)'
        passed  = $gate2Pass
        details = if ($gate2Pass) { Format-Inv 'Post-warmup private slope={0:F2} MiB/hr (<= 10.0), peak RSS={1:F1} MiB (< 2048)' @($memSlopeMiBPerHr, $peakRssMiB) } else { ($g2Reasons.ToArray() -join '; ') }
    },
    [ordered]@{
        id      = 3
        name    = 'Handle & Thread Stability'
        passed  = $gate3Pass
        details = if ($gate3Pass) { Format-Inv 'Post-warmup handle delta={0} (slope={1:F1}/hr), thread delta={2}, peak H={3} T={4}' @($postWarmupHandleDelta, $handleSlopePerHr, $postWarmupThreadDelta, $peakHandles, $peakThreads) } else { ($g3Reasons.ToArray() -join '; ') }
    },
    [ordered]@{
        id      = 4
        name    = 'Media Integrity & A/V Sync'
        passed  = $gate4Pass
        details = if ($gate4Pass) { Format-Inv 'Program files={0}, ISO files={1}, 0 decode errors, fps within +/-0.5%, A/V delta <= 250ms' @($programAudits.Count, $isoAudits.Count) } else { ($g4Reasons.ToArray() -join '; ') }
    },
    [ordered]@{
        id      = 5
        name    = 'Bounded Replay Disk Store'
        passed  = $gate5Pass
        details = if ($SkipReplay) { 'Skipped (-SkipReplay)' } elseif ($gate5Pass) { Format-Inv 'Peak .omxr={0} files ({1:F1} MiB), post-warmup slope={2:F2} MiB/hr, 0 leftovers' @($maxOmxrFiles, $maxOmxrMiB, $omxrSlopeMiBPerHr) } else { ($g5Reasons.ToArray() -join '; ') }
    },
    [ordered]@{
        id      = 6
        name    = 'API Responsiveness (100% 200 OK)'
        passed  = $gate6Pass
        details = if ($gate6Pass) { Format-Inv 'Health {0}/{0} (100%), Diagnostics {1}/{1} (100%), X-OpenMix-Api-Version: 1 verified' @($healthOk, $diagOk) } else { ($g6Reasons.ToArray() -join '; ') }
    }
)

# ============================================================================
# 9. Emit soak-report.json and soak-summary.md
# ============================================================================
$reportObj = [ordered]@{
    schema          = 'openmix-soak-report-v1'
    overall_result  = if ($allGatesPass) { 'PASS' } else { 'FAIL' }
    started_utc     = $runStartUtc.ToString('yyyy-MM-ddTHH:mm:ssZ', $Invariant)
    finished_utc    = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ', $Invariant)
    git_commit      = $gitSha
    openmix_version = if ($null -ne $openmixVersionInfo) { [string]$openmixVersionInfo.app_version } else { 'unknown' }
    api_version     = if ($null -ne $openmixVersionInfo) { [string]$openmixVersionInfo.api_version } else { 'unknown' }
    host            = [ordered]@{
        os            = [System.Environment]::OSVersion.VersionString
        powershell    = $PSVersionTable.PSVersion.ToString()
        cpu           = $cpuName
        logical_cores = $logicalCores
        ram_gib       = $ramGiB
        gpus          = $gpuNames
        ffmpeg        = $ffmpegVersionLine
    }
    parameters      = [ordered]@{
        openmix_exe             = $OpenMixExe
        duration_seconds        = $DurationSeconds
        actual_elapsed_seconds  = [Math]::Round($finalElapsedSec, 2)
        warmup_seconds          = [Math]::Round($warmupSeconds, 2)
        sample_interval_seconds = $SampleIntervalSeconds
        switch_interval_seconds = $SwitchIntervalSeconds
        resolution              = $Resolution
        fps                     = $Fps
        http_port               = $HttpPort
        tcp_port                = $TcpPort
        call_port               = $CallPort
        srt_port                = $SrtPort
        skip_iso                = [bool]$SkipIso
        skip_replay             = [bool]$SkipReplay
        skip_srt                = [bool]$SkipSrt
        skip_call               = [bool]$SkipCall
        skip_vcam               = [bool]$SkipVcam
    }
    workload        = [ordered]@{
        switch_cycles               = $switchCycleCount
        live_score_updates          = $scoreUpdateCount
        replay_marks                = $replayMarkCount
        call_active                 = $callActive
        call_invite_rotations       = $callRotateCount
        vcam_active                 = $vcamActive
        srt_listener_active         = $srtListenerActive
        srt_feeder_active           = $srtFeederActive
        srt_egress_channel1_status  = $srtEgressStatus
        srt_midsoak_restart         = $srtRestartPerformed
        srt_recovered_after_restart = $srtRecoveredAfterRestart
    }
    telemetry       = [ordered]@{
        openmix_pid              = $openmixPid
        sample_count             = $sampleArray.Count
        post_warmup_sample_count = $postWarmup.Count
        health_ok                = $healthOk
        health_fail              = $healthFail
        diagnostics_ok           = $diagOk
        diagnostics_fail         = $diagFail
        peak_working_set_mib     = [Math]::Round($peakRssMiB, 2)
        peak_private_mib         = [Math]::Round($peakPrivMiB, 2)
        private_slope_mib_per_hr = [Math]::Round($memSlopeMiBPerHr, 4)
        peak_handles             = $peakHandles
        post_warmup_handle_delta = $postWarmupHandleDelta
        handle_slope_per_hr      = [Math]::Round($handleSlopePerHr, 2)
        peak_threads             = $peakThreads
        post_warmup_thread_delta = $postWarmupThreadDelta
        avg_cpu_system_pct       = [Math]::Round($avgCpuSystemPct, 2)
        max_omxr_files           = $maxOmxrFiles
        max_omxr_mib             = [Math]::Round($maxOmxrMiB, 2)
        omxr_slope_mib_per_hr    = [Math]::Round($omxrSlopeMiBPerHr, 2)
        clean_exit               = if ($null -ne $shutdownResult) { [bool]$shutdownResult.CleanExit } else { $false }
        exit_code                = if ($null -ne $shutdownResult) { $shutdownResult.ExitCode } else { $null }
        shutdown_method          = if ($null -ne $shutdownResult) { [string]$shutdownResult.Method } else { 'none' }
        orphaned_ffmpeg_count    = $orphanedFfmpeg.Count
        leftover_omxr_count      = $leftoverOmxr.Count
    }
    media_audit     = [ordered]@{
        program = @($programAudits.ToArray())
        iso     = @($isoAudits.ToArray())
    }
    gates           = $gates
}

$reportJson = ConvertTo-Json -InputObject $reportObj -Depth 12
[System.IO.File]::WriteAllText($ReportJsonPath, ($reportJson + "`r`n"), $Utf8NoBom)

# Build Markdown summary ready to embed in docs/SOAK_CERTIFICATION_v1.0.0.md
$md = New-Object System.Text.StringBuilder
[void]$md.AppendLine('# OpenMix v1.0.0 Broadcast Soak Certification Summary')
[void]$md.AppendLine('')
[void]$md.AppendLine((Format-Inv '- **Overall Result:** `{0}`' @($reportObj['overall_result'])))
[void]$md.AppendLine((Format-Inv '- **Commit SHA:** `{0}`' @($gitSha)))
[void]$md.AppendLine((Format-Inv '- **OpenMix Version:** `{0}` (API `v{1}`)' @($reportObj['openmix_version'], $reportObj['api_version'])))
[void]$md.AppendLine((Format-Inv '- **Window:** `{0}` -> `{1}` (`{2:F1}s` elapsed / `{3}s` target)' @($reportObj['started_utc'], $reportObj['finished_utc'], $finalElapsedSec, $DurationSeconds)))
[void]$md.AppendLine((Format-Inv '- **Canvas:** `{0}` @ `{1} fps` | **Hardware:** `{2}` ({3} logical cores, `{4:F1} GiB` RAM) | **GPU:** `{5}`' @($Resolution, $Fps, $cpuName, $logicalCores, $ramGiB, ($gpuNames -join '; '))))
[void]$md.AppendLine('')
[void]$md.AppendLine('## Certification Gates (SPEC-14 Section 5.2)')
[void]$md.AppendLine('')
[void]$md.AppendLine('| # | Gate | Result | Details |')
[void]$md.AppendLine('|---|---|---|---|')
foreach ($g in $gates) {
    $badge = if ($g['passed']) { 'PASS' } else { 'FAIL' }
    [void]$md.AppendLine((Format-Inv '| {0} | {1} | **{2}** | {3} |' @($g['id'], $g['name'], $badge, $g['details'])))
}
[void]$md.AppendLine('')
[void]$md.AppendLine('## Telemetry & Workload Summary')
[void]$md.AppendLine('')
[void]$md.AppendLine((Format-Inv '- **PID / Exit:** PID `{0}`, exit code `{1}` (`{2}`), orphaned `ffmpeg.exe`: `{3}`, leftover `.omxr`: `{4}`' @($openmixPid, $reportObj['telemetry']['exit_code'], $reportObj['telemetry']['shutdown_method'], $orphanedFfmpeg.Count, $leftoverOmxr.Count)))
[void]$md.AppendLine((Format-Inv '- **Memory:** Peak RSS `{0:F1} MiB`, Peak Private `{1:F1} MiB`, Post-Warmup Private Slope `{2:F2} MiB/hr` (warmup `{3:F0}s`)' @($peakRssMiB, $peakPrivMiB, $memSlopeMiBPerHr, $warmupSeconds)))
[void]$md.AppendLine((Format-Inv '- **Handles & Threads:** Peak Handles `{0}` (post-warmup delta `{1}`), Peak Threads `{2}` (post-warmup delta `{3}`), Avg System CPU `{4:F1}%`' @($peakHandles, $postWarmupHandleDelta, $peakThreads, $postWarmupThreadDelta, $avgCpuSystemPct)))
[void]$md.AppendLine((Format-Inv '- **Workload Counters:** Switches `{0}`, Score Updates `{1}`, Replay Marks `{2}`, Call Rotations `{3}`, SRT Restart `{4}` (Recovered: `{5}`)' @($switchCycleCount, $scoreUpdateCount, $replayMarkCount, $callRotateCount, $srtRestartPerformed, $srtRecoveredAfterRestart)))
[void]$md.AppendLine('')
[void]$md.AppendLine('## Media Integrity Audit (`ffprobe` + `ffmpeg -v error -xerror`)')
[void]$md.AppendLine('')
[void]$md.AppendLine('| Role | File | Size (MiB) | Video | FPS | Dur (s) | Audio | A/V Delta (ms) | Decode Errors |')
[void]$md.AppendLine('|---|---|---|---|---|---|---|---|---|')
foreach ($ma in (@($programAudits.ToArray()) + @($isoAudits.ToArray()))) {
    $vidDesc = if ($null -ne $ma.video_codec) { Format-Inv '{0} {1}x{2}' @($ma.video_codec, $ma.width, $ma.height) } else { 'n/a' }
    $fpsDesc = if ($null -ne $ma.video_fps) { Format-Inv '{0:F3}' @($ma.video_fps) } else { 'n/a' }
    $durDesc = if ($null -ne $ma.video_duration_sec) { Format-Inv '{0:F2}' @($ma.video_duration_sec) } else { 'n/a' }
    $audDesc = if ($ma.has_audio) { Format-Inv '{0} {1}Hz {2}ch' @($ma.audio_codec, $ma.audio_sample_rate, $ma.audio_channels) } else { 'none' }
    $avDesc = if ($null -ne $ma.av_delta_ms) { Format-Inv '{0:F1}' @($ma.av_delta_ms) } else { 'n/a' }
    [void]$md.AppendLine((Format-Inv '| {0} | `{1}` | {2:F2} | {3} | {4} | {5} | {6} | {7} | {8} |' @($ma.role, $ma.name, $ma.size_mib, $vidDesc, $fpsDesc, $durDesc, $audDesc, $avDesc, $ma.decode_error_count)))
}
[void]$md.AppendLine('')
[void]$md.AppendLine('## Artifacts')
[void]$md.AppendLine('')
[void]$md.AppendLine('- Telemetry CSV: `soak-metrics.csv`')
[void]$md.AppendLine('- Machine-Readable Report: `soak-report.json`')
[void]$md.AppendLine('- Recordings Directory: `recordings/`')
[void]$md.AppendLine('- Process Logs: `logs/`')

[System.IO.File]::WriteAllText($SummaryMdPath, $md.ToString(), $Utf8NoBom)

Write-Log 'INFO' ("Soak certification complete: OVERALL={0}" -f $reportObj['overall_result'])
Write-Log 'INFO' ("Report:  {0}" -f $ReportJsonPath)
Write-Log 'INFO' ("Summary: {0}" -f $SummaryMdPath)
Write-Log 'INFO' ("Metrics: {0}" -f $MetricsCsvPath)

foreach ($g in $gates) {
    $lvl = if ($g['passed']) { 'PASS' } else { 'FAIL' }
    Write-Log $lvl ("Gate {0} - {1}: {2}" -f $g['id'], $g['name'], $g['details'])
}

if ($allGatesPass) {
    exit 0
} else {
    exit 1
}
