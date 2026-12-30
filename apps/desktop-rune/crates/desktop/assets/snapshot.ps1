# Use the same window handle for the bitmap and the optional UI Automation labels.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class WindowCapture {
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
'@
[void][WindowCapture]::SetProcessDPIAware()
$window = [IntPtr]::new([long]$env:T3_WINDOW)
$owner = [uint32]0
[void][WindowCapture]::GetWindowThreadProcessId($window, [ref]$owner)
$rect = New-Object WindowCapture+Rect
if ($owner -ne [uint32]$env:T3_OWNER -or [WindowCapture]::GetForegroundWindow() -ne $window -or
    ![WindowCapture]::GetWindowRect($window, [ref]$rect)) { exit 1 }
$width = $rect.Right - $rect.Left
$height = $rect.Bottom - $rect.Top
if ($width -le 0 -or $height -le 0 -or $width * $height -gt 50000000) { exit 1 }
$bitmap = [Drawing.Bitmap]::new($width, $height, [Drawing.Imaging.PixelFormat]::Format32bppRgb)
$graphics = [Drawing.Graphics]::FromImage($bitmap)
$dc = $graphics.GetHdc()
try {
    # PW_RENDERFULLCONTENT includes hardware-accelerated windows.
    if (![WindowCapture]::PrintWindow($window, $dc, 2)) { exit 1 }
} finally {
    $graphics.ReleaseHdc($dc)
    $graphics.Dispose()
}
$bitmap.Save($env:T3_PNG, [Drawing.Imaging.ImageFormat]::Png)
$bitmap.Dispose()
if ($env:T3_APP_TEXT -ne '1') { exit 0 }

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [Windows.Automation.AutomationElement]::FromHandle($window)
if ($root.Current.ProcessId -ne $owner) { exit 0 }
$walker = [Windows.Automation.TreeWalker]::ControlViewWalker
$labels = [Text.StringBuilder]::new()
$script:remaining = 300
function Read-Controls($parent, $depth) {
    if ($depth -gt 16) { return }
    $control = $walker.GetFirstChild($parent)
    while ($control -and $script:remaining -gt 0 -and $labels.Length -lt 32000) {
        $script:remaining--
        $info = $control.Current
        if (!$info.IsOffscreen -and !$info.IsPassword -and $info.ProcessId -eq $owner) {
            if ($info.Name) {
                [void]$labels.AppendLine("$($info.LocalizedControlType) $($info.Name)")
            }
            Read-Controls $control ($depth + 1)
        }
        $control = $walker.GetNextSibling($control)
    }
}
Read-Controls $root 0
if ([WindowCapture]::GetForegroundWindow() -eq $window) {
    [IO.File]::WriteAllText($env:T3_TEXT, $labels.ToString())
}
