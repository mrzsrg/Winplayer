param([switch]$TopMost, [string]$Color = 'White')

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DpiHelper2 {
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
}
"@
try { [DpiHelper2]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null } catch { }

$vs = [System.Windows.Forms.SystemInformation]::VirtualScreen
$f = New-Object System.Windows.Forms.Form
$f.FormBorderStyle = 'None'
$f.StartPosition = 'Manual'
$f.Bounds = New-Object System.Drawing.Rectangle($vs.X, $vs.Y, $vs.Width, $vs.Height)
$f.BackColor = [System.Drawing.ColorTranslator]::FromHtml($Color)
$f.TopMost = [bool]$TopMost
$f.ShowInTaskbar = $false
[System.Windows.Forms.Application]::Run($f)
