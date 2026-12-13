# UI capture helper for the Molviflow visual audit.
# Works against the running molvi-desktop instance: finds windows by title,
# can show/hide them and capture their pixels to PNG (PrintWindow first,
# desktop BitBlt as fallback for DirectComposition surfaces).
param(
    [Parameter(Mandatory = $true)][ValidateSet('capture', 'show', 'hide', 'list', 'click', 'altkey', 'state', 'clickwin', 'drag', 'move', 'clickshot')]
    [string]$Action,
    [string]$Title,
    [int]$Hwnd = 0,
    [string]$Out,
    [int]$X = -1,
    [int]$Y = -1,
    [string]$Key = '',
    [int]$ToX = -1,
    [int]$ToY = -1,
    [int]$Steps = 14,
    [int]$WaitMs = 180
)

Add-Type -AssemblyName System.Drawing

Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public class Win32Api
{
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lp);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);
    [DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr h, IntPtr dc);
    [DllImport("gdi32.dll")] public static extern bool BitBlt(IntPtr dst, int x, int y, int w, int h, IntPtr src, int sx, int sy, uint rop);

    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }

    public static IntPtr FindByTitle(string title)
    {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) =>
        {
            var sb = new StringBuilder(512);
            GetWindowTextW(h, sb, sb.Capacity);
            if (sb.ToString() == title) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static string[] List()
    {
        var list = new System.Collections.Generic.List<string>();
        EnumWindows((h, l) =>
        {
            var sb = new StringBuilder(512);
            GetWindowTextW(h, sb, sb.Capacity);
            var cls = new StringBuilder(256);
            GetClassNameW(h, cls, cls.Capacity);
            if (sb.Length > 0)
            {
                RECT r; GetWindowRect(h, out r);
                list.Add(string.Format("{0}|{1}|{2}|{3},{4},{5},{6}|{7}", h, sb, IsWindowVisible(h), r.Left, r.Top, r.Right, r.Bottom, cls));
            }
            return true;
        }, IntPtr.Zero);
        return list.ToArray();
    }

    public static void Drag(int x1, int y1, int x2, int y2, int steps)
    {
        SetCursorPos(x1, y1);
        System.Threading.Thread.Sleep(180);
        mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(180);
        for (int i = 1; i <= steps; i++)
        {
            int x = x1 + (x2 - x1) * i / steps;
            int y = y1 + (y2 - y1) * i / steps;
            SetCursorPos(x, y);
            System.Threading.Thread.Sleep(35);
        }
        System.Threading.Thread.Sleep(250);
        mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(120);
    }

    public static void MoveTo(int x, int y)
    {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(60);
    }

    public static void Click(int x, int y)
    {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(80);
        mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(60);
        mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
    }

    public static void Alt(char c)
    {
        keybd_event(0x12, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(60);
        byte vk = (byte)char.ToUpper(c);
        keybd_event(vk, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(90);
        keybd_event(vk, 0, 0x0002, UIntPtr.Zero);
        System.Threading.Thread.Sleep(60);
        keybd_event(0x12, 0, 0x0002, UIntPtr.Zero);
    }

    public static string State(IntPtr h)
    {
        RECT r; GetWindowRect(h, out r);
        return string.Format("hwnd={0} visible={1} rect={2},{3},{4},{5} size={6}x{7}",
            h, IsWindowVisible(h), r.Left, r.Top, r.Right, r.Bottom, r.Right - r.Left, r.Bottom - r.Top);
    }

    public static void ClickWindow(IntPtr h, int x, int y)
    {
        RECT r; GetWindowRect(h, out r);
        Click(r.Left + x, r.Top + y);
    }
}
'@

function Resolve-Hwnd {
    if ($Hwnd -ne 0) { return [IntPtr]$Hwnd }
    if (-not $Title) { throw "Title or Hwnd required" }
    $h = [Win32Api]::FindByTitle($Title)
    return $h
}

function Capture-Window([IntPtr]$h, [string]$path) {
    $rect = New-Object Win32Api+RECT
    if (-not [Win32Api]::GetWindowRect($h, [ref]$rect)) { throw "GetWindowRect failed" }
    $w = $rect.Right - $rect.Left
    $ht = $rect.Bottom - $rect.Top
    if ($w -le 0 -or $ht -le 0) { throw "empty window rectangle" }
    $bmp = New-Object System.Drawing.Bitmap $w, $ht
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    [void][Win32Api]::PrintWindow($h, $hdc, 2)
    $g.ReleaseHdc($hdc)
    $g.Dispose()

    # Fallback for DirectComposition surfaces that PrintWindow leaves blank.
    $nonEmpty = 0; $total = 0
    for ($py = 0; $py -lt $ht; $py += 4) {
        for ($px = 0; $px -lt $w; $px += 4) {
            $total++
            $c = $bmp.GetPixel($px, $py)
            if ($c.A -gt 8 -or $c.R -gt 8 -or $c.G -gt 8 -or $c.B -gt 8) { $nonEmpty++ }
        }
    }
    if ($total -eq 0 -or ($nonEmpty / $total) -lt 0.01) {
        $g2 = [System.Drawing.Graphics]::FromImage($bmp)
        $hdc2 = $g2.GetHdc()
        $screen = [Win32Api]::GetDC([IntPtr]::Zero)
        [void][Win32Api]::BitBlt($hdc2, 0, 0, $w, $ht, $screen, $rect.Left, $rect.Top, 0x00CC0020)
        [void][Win32Api]::ReleaseDC([IntPtr]::Zero, $screen)
        $g2.ReleaseHdc($hdc2)
        $g2.Dispose()
        Write-Host "(used desktop fallback)"
    }
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

switch ($Action) {
    'list' {
        [Win32Api]::List() | ForEach-Object {
            $p = $_ -split '\|'
            [pscustomobject]@{ Hwnd = $p[0]; Title = $p[1]; Visible = $p[2]; Rect = $p[3]; Class = $p[4] }
        } | Format-Table -AutoSize
    }
    'show' {
        $h = Resolve-Hwnd
        [void][Win32Api]::ShowWindow($h, 5)
        [void][Win32Api]::SetForegroundWindow($h)
        "shown $h"
    }
    'hide' {
        $h = Resolve-Hwnd
        [void][Win32Api]::ShowWindow($h, 0)
        "hidden $h"
    }
    'capture' {
        $h = Resolve-Hwnd
        if ($h -eq [IntPtr]::Zero) { throw "window not found: $Title" }
        if (-not $Out) { throw "Out required" }
        Capture-Window $h $Out
        "saved $Out"
    }
    'click' {
        if ($X -lt 0 -or $Y -lt 0) { throw "X/Y required for click" }
        [Win32Api]::Click($X, $Y)
        "clicked $X,$Y"
    }
    'altkey' {
        if (-not $Key) { throw "Key required" }
        [Win32Api]::Alt($Key[0])
        Start-Sleep -Milliseconds 900
        "alt+$Key sent"
    }
    'state' {
        $h = Resolve-Hwnd
        if ($h -eq [IntPtr]::Zero) { "window not found: $Title" } else { [Win32Api]::State($h) }
    }
    'clickwin' {
        $h = Resolve-Hwnd
        if ($h -eq [IntPtr]::Zero) { throw "window not found: $Title" }
        if ($X -lt 0 -or $Y -lt 0) { throw "X/Y required for clickwin" }
        [Win32Api]::ClickWindow($h, $X, $Y)
        "clicked window-relative $X,$Y"
    }
    'move' {
        if ($X -lt 0 -or $Y -lt 0) { throw "X/Y required for move" }
        [Win32Api]::MoveTo($X, $Y)
        "moved $X,$Y"
    }
    'clickshot' {
        $h = Resolve-Hwnd
        if ($h -eq [IntPtr]::Zero) { throw "window not found: $Title" }
        if (-not $Out) { throw "Out required" }
        [Win32Api]::ClickWindow($h, $X, $Y)
        Start-Sleep -Milliseconds $WaitMs
        Capture-Window $h $Out
        "clicked+shot $Out"
    }
    'drag' {
        if ($X -lt 0 -or $Y -lt 0 -or $ToX -lt 0 -or $ToY -lt 0) { throw "X/Y/ToX/ToY required for drag" }
        $h = [IntPtr]::Zero
        if ($Title) { $h = [Win32Api]::FindByTitle($Title) }
        $sx = $X; $sy = $Y
        if ($h -ne [IntPtr]::Zero) {
            $rect = New-Object Win32Api+RECT
            [void][Win32Api]::GetWindowRect($h, [ref]$rect)
            $sx = $rect.Left + $X
            $sy = $rect.Top + $Y
        }
        [Win32Api]::Drag($sx, $sy, $ToX, $ToY, $Steps)
        "dragged from $sx,$sy to $ToX,$ToY"
    }
}
