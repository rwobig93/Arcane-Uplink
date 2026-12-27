using module '..\perf\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Captures the user-guide screenshots in docs/user/images from a built
	uplink-ui.

.DESCRIPTION
	Reads a shot plan (JSON, default scripts/docs/doc-screenshots.json), starts
	the chosen uplink-ui build once per theme/endpoint group, resizes the main
	window to a fixed size and saves each requested window to a PNG with
	PrintWindow (or a screen crop for popups that live outside the window).

	Each plan entry is { name, route, theme, target, clicks, after, settleMs,
	uiState, uiConfig, mask, env, holder, widgets } where
	  route    - passed to `uplink-ui --route <name>` (omit to stay put); a
	             `route/tab` deep link (for example settings/appearance,
	             events/types) also selects a tab, so tab bars are never clicked
	             by pixel; `route/tab?key=value&key=value` also opens a row
	             detail or dialog (percent-encode spaces as %20)
	  theme    - theme id (default from -Theme); entries are grouped by theme
	  target   - main (default), widget, popup (a separate uplink-ui popup
	             window such as a menu), screen (crop of the main window plus
	             "margin" pixels) or region (screen rect [x, y, w, h]); the last
	             two copy screen pixels and can include other applications
	  clicks   - ordered list of { x, y, button, waitMs, target } in client
	             pixels of the main window (or the widget when target is
	             widget), sent as real mouse input before the capture
	  after    - inputs run after the capture (for example { "key": 27 } sends
	             Escape to close a dialog); "key" is a virtual-key code and
	             takes optional "shift"/"ctrl". Other input steps in clicks and
	             after: { "text": "abc" }, { "wheel": -120, "x", "y" } and
	             { "drag": [x1, y1, x2, y2] }, { "double": true, "x", "y" } and
	             { "waitMs": 3000 } alone (a pause); every step takes waitMs, the
	             pause after it (default 700), and "keepFocus": true to skip
	             focusing the window first (needed to click an item of a popup
	             menu, which closes when the window is focused again)
	             A window larger than the display is captured in tiles and
	             moved on screen for clicks that fall outside the display.
	  settleMs - wait after route and clicks (default 4000)
  uiState  - object merged into the ui_state map of ui.json before launch (for
             example { "resources.live.cores_open": true } to show the per-core
             load section expanded); entries with different values get separate
             launches
	  uiConfig - object merged into the top level of ui.json before launch (for
	             example { "time_zone": "Europe/Berlin", "time_format": "h24" });
	             entries with different values get separate launches
	  mask     - array of [x, y, w, h] rects in client pixels of the captured
	             window, painted solid after the capture as a last-resort
	             redaction for values the demo data cannot control; empty by
	             default (region captures use screen-rect pixels relative to the
	             region)
	  endpoint - when set, ARCANE_UPLINK_ENDPOINT is set to endpoint for that
	             group (a debug build then finds no agent)
	  env      - object of environment variables set for the group's launch
	             (entries with different values launch separately). With -Demo,
	             ARCANE_UPLINK_DEMO_VARIANT also restarts the demo agent in that
	             variant for the group. The value "{storageRoot}" is replaced by
	             the root of the Storage demo tree, which the script creates with
	             New-StorageDemoTree.ps1 and maps to a neutral drive letter (subst,
	             removed again) so no repository path shows in the shot
	  holder   - true starts the Storage demo tree's file-holder helper for the
	             group and stops it afterwards (needs "{storageRoot}" in env)
	  widgets  - file name in scripts/docs of the widgets.json to seed for the
	             entry, also when it captures no widget; a widget seed holds
	             exactly one widget (entries with different files launch
	             separately)
	An entry with "skip": true is ignored; one that cannot be scripted carries a
	"manual" reason. "pending": true marks a shot the docs do not reference yet,
	and "note" holds hints for re-deriving its inputs (both are read only by the
	plan coverage test).

	With -Build the script first runs `cargo build -p uplink-app` (the debug app
	has to exist before a capture) and, together with -Demo, builds the demo agent.

	With -Demo the script builds and starts a demo agent (uplink-agent built
	with the demo-data feature into target/demo-agent/build, run as
	`console --demo --data-dir target/demo-agent/data --endpoint <pipe>`), exports
	ARCANE_UPLINK_ENDPOINT for every group that sets no endpoint of its own,
	pins the display time zone to UTC unless an entry sets one, and stops the
	agent on exit. The scratch data directory is recreated for every run. The
	installed agent service is never touched. Run the plan with -Demo for every
	published screenshot so no capture machine data appears in the images.

	ui.json, widgets.json and tray.json in the app config directory are backed
	up before the first edit and restored byte-identically afterwards, even on
	failure; SHA-256 values before and after are printed. -WidgetsJson points at
	a widgets.json to seed (default scripts/docs/widgets-demo.json, one fictional
	open widget); it is only written for groups with widget shots. An entry's
	"widgets" file takes precedence.

	Only development builds are driven, so an installed Arcane Uplink and its
	service may stay running: the script uses the development settings folder
	(created when missing) and endpoint, refuses a binary without the dev
	identity and the installed service's pipe, and refuses to start while another
	development uplink-ui is running.

.PARAMETER Plan
	Path to the shot plan JSON.

.PARAMETER Theme
	Default theme id for entries without one.

.PARAMETER OutputDir
	Directory the PNGs are written to.

.PARAMETER Width
	Main window outer width in physical pixels.

.PARAMETER Height
	Main window outer height in physical pixels.

.PARAMETER Exe
	uplink-ui executable; defaults to target/debug/uplink-ui.exe. A build
	without the dev identity is refused.

.PARAMETER Only
	Capture only the named entries.

.PARAMETER WidgetsJson
	widgets.json content file to seed before launching groups with widget shots;
	defaults to scripts/docs/widgets-demo.json. Entries with a "widgets" field
	use that file instead.

.PARAMETER Build
	Build the debug app (and, with -Demo, the demo agent) before capturing.

.PARAMETER Demo
	Serve every group without its own endpoint from a demo agent with fixed,
	fictional data.

.PARAMETER AgentExe
	Prebuilt demo agent executable to use with -Demo instead of building one.

.PARAMETER ListWindows
	Launch once, print every uplink-ui window and exit.

.EXAMPLE
	.\Capture-DocScreenshots.ps1 -Only overview,about

.NOTES
	Author: Arcane Uplink
	Source: scripts/docs/Capture-DocScreenshots.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Plan,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Theme = "glass",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$OutputDir,

	[Parameter(Mandatory = $false)]
	[ValidateRange(640, 3840)]
	[int]$Width = 1280,

	[Parameter(Mandatory = $false)]
	[ValidateRange(480, 2160)]
	[int]$Height = 800,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Exe,

	[Parameter(Mandatory = $false)]
	[string[]]$Only,

	[Parameter(Mandatory = $false)]
	[string]$WidgetsJson,

	[Parameter(Mandatory = $false)]
	[switch]$Build,

	[Parameter(Mandatory = $false)]
	[switch]$ListWindows,

	[Parameter(Mandatory = $false)]
	[switch]$Demo,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$AgentExe
)

#region Classes
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;

public static class DocWin {
	public delegate bool EnumProc(IntPtr h, IntPtr l);
	[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
	[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
	[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
	[DllImport("user32.dll")] static extern int GetSystemMetrics(int i);
	[DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
	[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
	[DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
	[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
	[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
	[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int hh, uint f);
	[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
	[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
	[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
	[DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
	[DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint f, UIntPtr e);
	[DllImport("user32.dll")] static extern void mouse_event(uint f, uint dx, uint dy, uint d, UIntPtr e);

	public static List<IntPtr> Windows(uint pid, string title) {
		var list = new List<IntPtr>();
		EnumWindows((h, l) => {
			uint p; GetWindowThreadProcessId(h, out p);
			if (p != pid || !IsWindowVisible(h)) return true;
			if (title == null || Title(h) == title) list.Add(h);
			return true;
		}, IntPtr.Zero);
		return list;
	}

	public static IntPtr Popup(uint pid) {
		IntPtr best = IntPtr.Zero; long bestArea = 400;
		EnumWindows((h, l) => {
			uint p; GetWindowThreadProcessId(h, out p);
			if (p != pid || !IsWindowVisible(h)) return true;
			string t = Title(h);
			if (t == "Arcane Uplink" || t == "Arcane Uplink widget") return true;
			RECT r; GetWindowRect(h, out r);
			long a = (long)(r.R - r.L) * (r.B - r.T);
			if (a > bestArea) { best = h; bestArea = a; }
			return true;
		}, IntPtr.Zero);
		return best;
	}

	public static string Title(IntPtr h) { var sb = new StringBuilder(256); GetWindowText(h, sb, 256); return sb.ToString(); }

	public static void Place(IntPtr h, int x, int y, int w, int hh) {
		ShowWindow(h, 9);
		SetWindowPos(h, new IntPtr(-1), x, y, w, hh, 0x0040);
		SetForegroundWindow(h);
	}

	// Moves the window (size unchanged) when the click target lies outside the
	// screen, which happens when the window is larger than the display.
	static void BringIntoView(IntPtr h, ref POINT p) {
		int sw = GetSystemMetrics(0), sh = GetSystemMetrics(1);
		if (p.X >= 4 && p.Y >= 4 && p.X <= sw - 4 && p.Y <= sh - 4) return;
		RECT r; GetWindowRect(h, out r);
		int dx = (p.X < 4 || p.X > sw - 4) ? sw / 2 - p.X : 0;
		int dy = (p.Y < 4 || p.Y > sh - 4) ? sh / 2 - p.Y : 0;
		SetWindowPos(h, IntPtr.Zero, r.L + dx, r.T + dy, 0, 0, 0x0015);
		System.Threading.Thread.Sleep(800);
		p.X += dx; p.Y += dy;
	}

	public static void Click(IntPtr h, int cx, int cy, bool right) {
		var p = new POINT { X = cx, Y = cy }; ClientToScreen(h, ref p);
		BringIntoView(h, ref p);
		SetCursorPos(p.X - 3, p.Y);
		System.Threading.Thread.Sleep(200);
		SetCursorPos(p.X, p.Y);
		System.Threading.Thread.Sleep(250);
		uint down = right ? 0x8u : 0x2u, up = right ? 0x10u : 0x4u;
		mouse_event(down, 0, 0, 0, UIntPtr.Zero);
		System.Threading.Thread.Sleep(60);
		mouse_event(up, 0, 0, 0, UIntPtr.Zero);
	}

	public static void DoubleClick(IntPtr h, int cx, int cy) {
		var p = new POINT { X = cx, Y = cy }; ClientToScreen(h, ref p);
		BringIntoView(h, ref p);
		SetCursorPos(p.X - 3, p.Y);
		System.Threading.Thread.Sleep(200);
		SetCursorPos(p.X, p.Y);
		System.Threading.Thread.Sleep(250);
		for (int i = 0; i < 2; i++) {
			mouse_event(0x2, 0, 0, 0, UIntPtr.Zero);
			System.Threading.Thread.Sleep(40);
			mouse_event(0x4, 0, 0, 0, UIntPtr.Zero);
			System.Threading.Thread.Sleep(60);
		}
	}

	public static void Key(byte vk) {
		keybd_event(vk, 0, 0, UIntPtr.Zero);
		keybd_event(vk, 0, 2, UIntPtr.Zero);
	}

	public static void KeyMod(byte vk, bool shift, bool ctrl) {
		if (ctrl) keybd_event(0x11, 0, 0, UIntPtr.Zero);
		if (shift) keybd_event(0x10, 0, 0, UIntPtr.Zero);
		Key(vk);
		if (shift) keybd_event(0x10, 0, 2, UIntPtr.Zero);
		if (ctrl) keybd_event(0x11, 0, 2, UIntPtr.Zero);
	}

	[DllImport("user32.dll")] static extern short VkKeyScan(char c);

	public static void Type(string text) {
		foreach (char c in text) {
			short s = VkKeyScan(c);
			KeyMod((byte)(s & 0xff), (s & 0x100) != 0, false);
			System.Threading.Thread.Sleep(25);
		}
	}

	public static void Hover(IntPtr h, int cx, int cy) {
		var p = new POINT { X = cx, Y = cy }; ClientToScreen(h, ref p);
		SetCursorPos(p.X - 4, p.Y);
		System.Threading.Thread.Sleep(150);
		SetCursorPos(p.X, p.Y);
	}

	public static void Wheel(IntPtr h, int cx, int cy, int delta) {
		var p = new POINT { X = cx, Y = cy }; ClientToScreen(h, ref p);
		SetCursorPos(p.X, p.Y);
		System.Threading.Thread.Sleep(200);
		mouse_event(0x800, 0, 0, unchecked((uint)delta), UIntPtr.Zero);
	}

	public static void Drag(IntPtr h, int x1, int y1, int x2, int y2) {
		var a = new POINT { X = x1, Y = y1 }; ClientToScreen(h, ref a);
		var b = new POINT { X = x2, Y = y2 }; ClientToScreen(h, ref b);
		SetCursorPos(a.X, a.Y);
		System.Threading.Thread.Sleep(250);
		mouse_event(0x2, 0, 0, 0, UIntPtr.Zero);
		for (int i = 1; i <= 10; i++) {
			SetCursorPos(a.X + (b.X - a.X) * i / 10, a.Y + (b.Y - a.Y) * i / 10);
			System.Threading.Thread.Sleep(40);
		}
		mouse_event(0x4, 0, 0, 0, UIntPtr.Zero);
	}

	static void PrintInto(IntPtr h, Bitmap bmp) {
		using (var g = Graphics.FromImage(bmp)) {
			IntPtr dc = g.GetHdc();
			PrintWindow(h, dc, 2);
			g.ReleaseHdc(dc);
		}
	}

	// A window larger than the display only paints its on-screen part, so it is
	// moved across the screen and the visible tiles are stitched together.
	public static void SavePrintWindow(IntPtr h, string path) {
		RECT r; GetWindowRect(h, out r);
		int w = r.R - r.L, hh = r.B - r.T;
		int sw = GetSystemMetrics(0), sh = GetSystemMetrics(1);
		if (w <= sw && hh <= sh) {
			using (var bmp = new Bitmap(w, hh)) {
				PrintInto(h, bmp);
				bmp.Save(path, ImageFormat.Png);
			}
			return;
		}
		using (var full = new Bitmap(w, hh))
		using (var fg = Graphics.FromImage(full)) {
			for (int vy = 0; vy < hh; vy += sh) {
				for (int vx = 0; vx < w; vx += sw) {
					int ox = Math.Min(vx, Math.Max(0, w - sw)), oy = Math.Min(vy, Math.Max(0, hh - sh));
					SetWindowPos(h, IntPtr.Zero, -ox, -oy, 0, 0, 0x0015);
					// Park the pointer on a blank strip (title bar or bottom margin) so
					// the moved window shows no hover state or tooltip.
					SetCursorPos(Math.Min(700, w / 2) - ox, (oy == 0 ? 18 : hh - 5 - oy));
					System.Threading.Thread.Sleep(1500);
					using (var tile = new Bitmap(w, hh)) {
						PrintInto(h, tile);
						var area = new Rectangle(ox, oy, Math.Min(sw, w - ox), Math.Min(sh, hh - oy));
						fg.DrawImage(tile, area, area, GraphicsUnit.Pixel);
					}
				}
			}
			SetWindowPos(h, IntPtr.Zero, r.L, r.T, 0, 0, 0x0015);
			full.Save(path, ImageFormat.Png);
		}
	}

	public static void SaveScreenRegion(int x, int y, int w, int hh, string path) {
		using (var bmp = new Bitmap(w, hh))
		using (var g = Graphics.FromImage(bmp)) {
			g.CopyFromScreen(x, y, 0, 0, new Size(w, hh));
			bmp.Save(path, ImageFormat.Png);
		}
	}

	// Offset of the client origin inside a capture of the window grown by margin.
	public static int[] ClientOffset(IntPtr h, int margin) {
		RECT r; GetWindowRect(h, out r);
		var p = new POINT { X = 0, Y = 0 }; ClientToScreen(h, ref p);
		return new int[] { p.X - (r.L - margin), p.Y - (r.T - margin) };
	}

	// Paints solid rects (flat x, y, w, h quadruples) over a saved PNG.
	public static void Mask(string path, int[] rects, int dx, int dy) {
		Bitmap bmp;
		using (var src = new Bitmap(path)) { bmp = new Bitmap(src); }
		using (bmp)
		using (var g = Graphics.FromImage(bmp))
		using (var brush = new SolidBrush(Color.FromArgb(255, 40, 40, 40))) {
			for (int i = 0; i + 3 < rects.Length; i += 4) {
				g.FillRectangle(brush, rects[i] + dx, rects[i + 1] + dy, rects[i + 2], rects[i + 3]);
			}
			bmp.Save(path, ImageFormat.Png);
		}
	}

	public static void SaveScreenCrop(IntPtr h, int margin, string path) {
		RECT r; GetWindowRect(h, out r);
		SaveScreenRegion(r.L - margin, r.T - margin, r.R - r.L + 2 * margin, r.B - r.T + 2 * margin, path);
	}
}
"@ -ReferencedAssemblies System.Drawing
[void][DocWin]::SetProcessDPIAware()

class Logger {
	static [void] Log([string]$message, [string]$color) {
		Write-Host $message -ForegroundColor $color
	}
}

class ConfigBackup {
	[string]$Dir
	[string[]]$Names = @("ui.json", "widgets.json", "tray.json")
	[hashtable]$Saved = @{}
	[hashtable]$HashBefore = @{}

	ConfigBackup([string]$dir) {
		$this.Dir = $dir
	}

	# The saved ui.json as an object; a first run has none, so it starts from
	# the smallest file the app accepts.
	[object] UiSettings() {
		$bytes = $this.Saved["ui.json"]
		if ($null -eq $bytes) { return ('{"version":1}' | ConvertFrom-Json) }
		return ([System.Text.Encoding]::UTF8.GetString($bytes).TrimStart([char]0xFEFF) | ConvertFrom-Json)
	}

	# No BOM: serde_json does not skip one.
	[void] WriteUi([object]$ui) {
		New-Item -ItemType Directory -Force -Path $this.Dir | Out-Null
		[System.IO.File]::WriteAllText((Join-Path $this.Dir "ui.json"), ($ui | ConvertTo-Json -Depth 10), (New-Object System.Text.UTF8Encoding($false)))
	}

	[void] Save() {
		foreach ($name in $this.Names) {
			$path = Join-Path $this.Dir $name
			if (Test-Path $path) {
				$this.Saved[$name] = [System.IO.File]::ReadAllBytes($path)
				$this.HashBefore[$name] = (Get-FileHash $path -Algorithm SHA256).Hash
			} else {
				$this.Saved[$name] = $null
				$this.HashBefore[$name] = "(absent)"
			}
		}
	}

	[void] Restore() {
		foreach ($name in $this.Names) {
			$path = Join-Path $this.Dir $name
			if ($this.Saved.ContainsKey($name)) {
				if ($null -eq $this.Saved[$name]) {
					if (Test-Path $path) { Remove-Item $path -Force }
				} else {
					[System.IO.File]::WriteAllBytes($path, $this.Saved[$name])
				}
			}
		}
	}

	[void] Report() {
		foreach ($name in $this.Names) {
			$path = Join-Path $this.Dir $name
			$after = if (Test-Path $path) { (Get-FileHash $path -Algorithm SHA256).Hash } else { "(absent)" }
			$state = if ($after -eq $this.HashBefore[$name]) { "identical" } else { "DIFFERENT" }
			[Logger]::Log("$name before=$($this.HashBefore[$name]) after=$after $state", "Cyan")
		}
	}
}

class UiSession {
	[string]$Exe
	[System.Diagnostics.Process]$Proc
	[int]$Width
	[int]$Height

	UiSession([string]$exe, [int]$width, [int]$height) {
		$this.Exe = $exe
		$this.Width = $width
		$this.Height = $height
	}

	[void] Start() {
		$this.Proc = Start-Process -FilePath $this.Exe -PassThru
		$deadline = (Get-Date).AddSeconds(30)
		while ((Get-Date) -lt $deadline) {
			Start-Sleep -Milliseconds 500
			if ($this.Main() -ne [IntPtr]::Zero) { break }
		}
		if ($this.Main() -eq [IntPtr]::Zero) { throw "main window did not appear" }
		([type]"DocWin")::Place($this.Main(), 40, 20, $this.Width, $this.Height)
		Start-Sleep -Seconds 3
		# The first click on a freshly started window only focuses it.
		([type]"DocWin")::Click($this.Main(), 110, 650, $false)
		Start-Sleep -Milliseconds 500
	}

	[IntPtr] Main() {
		$found = ([type]"DocWin")::Windows([uint32]$this.Proc.Id, "Arcane Uplink")
		if ($found.Count -gt 0) { return $found[0] }
		return [IntPtr]::Zero
	}

	[IntPtr] Widget() {
		$found = ([type]"DocWin")::Windows([uint32]$this.Proc.Id, "Arcane Uplink widget")
		if ($found.Count -gt 0) { return $found[0] }
		return [IntPtr]::Zero
	}

	[void] Route([string]$route) {
		Start-Process -FilePath $this.Exe -ArgumentList @("--route", $route) -WindowStyle Hidden | Out-Null
	}

	[void] Stop() {
		if ($null -ne $this.Proc -and -not $this.Proc.HasExited) {
			Stop-Process -Id $this.Proc.Id -Force
			$this.Proc.WaitForExit(5000) | Out-Null
		}
	}
}

class DemoAgent {
	[string]$RepoRoot
	[string]$Exe
	[string]$DataDir
	[string]$Endpoint = "\\.\pipe\arcane-uplink-docs-demo"
	[string]$Variant = ""
	[System.Diagnostics.Process]$Proc

	DemoAgent([string]$repoRoot, [string]$exe) {
		$this.RepoRoot = $repoRoot
		$this.Exe = $exe
		$this.DataDir = Join-Path $repoRoot "target\demo-agent\data"
	}

	# Builds the demo agent into its own target dir so target/debug stays unlocked.
	[void] Build() {
		if ($this.Exe) { return }
		$targetDir = Join-Path $this.RepoRoot "target\demo-agent\build"
		& cargo build -p uplink-agent --features demo-data --target-dir $targetDir --manifest-path (Join-Path $this.RepoRoot "Cargo.toml")
		if ($LASTEXITCODE -ne 0) { throw "demo agent build failed" }
		$this.Exe = Join-Path $targetDir "debug\uplink-agent.exe"
	}

	[void] Start() {
		$this.Start("")
	}

	# Starts the agent on a fresh data dir; a non-empty variant (for example no-cpu-sensor) selects
	# the demo variant through ARCANE_UPLINK_DEMO_VARIANT.
	[void] Start([string]$variant) {
		$this.Build()
		if (-not (Test-Path $this.Exe)) { throw "demo agent not found: $($this.Exe)" }
		$problem = [DevIdentity]::BinaryProblem($this.Exe, [DevIdentity]::AgentMarker)
		if ($problem) { throw $problem }
		if (Test-Path $this.DataDir) { Remove-Item $this.DataDir -Recurse -Force }
		New-Item -ItemType Directory -Force -Path $this.DataDir | Out-Null
		$this.Variant = $variant
		$name = "ARCANE_UPLINK_DEMO_VARIANT"
		$previous = [Environment]::GetEnvironmentVariable($name, "Process")
		[Environment]::SetEnvironmentVariable($name, $(if ($variant) { $variant } else { $null }), "Process")
		try {
			$this.Proc = Start-Process -FilePath $this.Exe -PassThru -WindowStyle Hidden -ArgumentList @(
				"console", "--demo", "--data-dir", $this.DataDir, "--endpoint", $this.Endpoint
			)
		} finally {
			[Environment]::SetEnvironmentVariable($name, $previous, "Process")
		}
		$leaf = $this.Endpoint.Substring($this.Endpoint.LastIndexOf("\") + 1)
		$deadline = (Get-Date).AddSeconds(60)
		while ((Get-Date) -lt $deadline) {
			if ($this.Proc.HasExited) { throw "demo agent exited with code $($this.Proc.ExitCode)" }
			if ([System.IO.Directory]::GetFiles("\\.\pipe\") -contains "\\.\pipe\$leaf") {
				[Logger]::Log("demo agent listening on $($this.Endpoint)", "Cyan")
				return
			}
			Start-Sleep -Milliseconds 500
		}
		throw "demo agent endpoint did not appear"
	}

	[void] Stop() {
		if ($null -ne $this.Proc -and -not $this.Proc.HasExited) {
			Stop-Process -Id $this.Proc.Id -Force
			$this.Proc.WaitForExit(5000) | Out-Null
		}
	}
}

# Sets process environment variables for one launch group and puts the previous values back.
class EnvScope {
	[hashtable]$Previous = @{}

	[void] Set([string]$name, [string]$value) {
		if (-not $this.Previous.ContainsKey($name)) {
			$this.Previous[$name] = [Environment]::GetEnvironmentVariable($name, "Process")
		}
		[Environment]::SetEnvironmentVariable($name, $value, "Process")
	}

	[void] Restore() {
		foreach ($name in @($this.Previous.Keys)) {
			[Environment]::SetEnvironmentVariable($name, $this.Previous[$name], "Process")
		}
		$this.Previous = @{}
	}
}

# The fictional Storage tree (scripts/docs/New-StorageDemoTree.ps1) reached through a neutral path.
# Without a holder the tree is mapped to a free drive letter (subst). The Restart Manager, which
# lists what keeps a file open, does not resolve subst drives, so a holder group uses a real
# folder in the system drive root instead.
class StorageDemo {
	static [string] $Token = "{storageRoot}"
	static [string] $FolderName = "Northwind"
	[string]$RepoRoot
	[string]$Drive = ""
	[string]$Folder = ""
	[int]$HolderId = 0

	StorageDemo([string]$repoRoot) {
		$this.RepoRoot = $repoRoot
	}

	[string] TreeScript() {
		return (Join-Path $this.RepoRoot "scripts\docs\New-StorageDemoTree.ps1")
	}

	[string] MarkerPath([string]$path) {
		return "$path.arcane-uplink-docs"
	}

	# Creates the tree and returns the root the app scans (a drive root such as X:\ or the real
	# folder when a holder is requested).
	[string] Start([bool]$hold) {
		$tree = Join-Path $this.RepoRoot "target\demo-storage\tree"
		if ($hold) {
			$demoFolder = Join-Path ($env:SystemDrive + "\") ([StorageDemo]::FolderName)
			if ((Test-Path -LiteralPath $demoFolder) -and -not (Test-Path -LiteralPath $this.MarkerPath($demoFolder))) {
				throw "$demoFolder exists and was not created by this script; refusing to replace it"
			}
			$tree = $demoFolder
		}
		if ($hold) {
			$output = @(& $this.TreeScript() -Root $tree -Hold)
			if ($LASTEXITCODE -ne 0 -or $output.Count -eq 0) { throw "storage demo tree with holder failed" }
			$this.HolderId = [int]$output[$output.Count - 1]
			$this.Folder = $tree
			Set-Content -LiteralPath $this.MarkerPath($tree) -Value "created by Capture-DocScreenshots.ps1" -Encoding Ascii
			return $tree
		}
		& $this.TreeScript() -Root $tree | Out-Null
		if ($LASTEXITCODE -ne 0) { throw "storage demo tree failed" }
		$used = @([System.IO.DriveInfo]::GetDrives() | ForEach-Object { $_.Name.Substring(0, 1).ToUpper() })
		$letter = @(90..68 | ForEach-Object { [string][char]$_ } | Where-Object { $used -notcontains $_ })[0]
		if (-not $letter) { throw "no free drive letter for the storage demo tree" }
		& subst.exe "${letter}:" $tree
		if ($LASTEXITCODE -ne 0) { throw "subst ${letter}: failed" }
		$this.Drive = "${letter}:"
		return "$($this.Drive)\"
	}

	[void] Stop() {
		if ($this.Drive) {
			& subst.exe $this.Drive /D | Out-Null
			$this.Drive = ""
		}
		if ($this.HolderId -gt 0) {
			& $this.TreeScript() -StopHolder $this.HolderId
			$this.HolderId = 0
		}
		if ($this.Folder) {
			Start-Sleep -Milliseconds 500
			Remove-Item -LiteralPath $this.Folder -Recurse -Force -ErrorAction SilentlyContinue
			Remove-Item -LiteralPath $this.MarkerPath($this.Folder) -Force -ErrorAction SilentlyContinue
			$this.Folder = ""
		}
	}
}
class ShotPlan {
	static [string[]] $Routes = @("overview", "resources", "software", "network", "reachability", "alerts", "events", "widgets", "settings", "about")

	static [string] GroupKey([object]$entry, [string]$defaultTheme) {
		$themeId = if ($entry.theme) { $entry.theme } else { $defaultTheme }
		$homeLocation = $entry.homeLocation | ConvertTo-Json -Compress
		$uiState = $entry.uiState | ConvertTo-Json -Compress
		$uiConfig = $entry.uiConfig | ConvertTo-Json -Compress
		$envVars = $entry.env | ConvertTo-Json -Compress
		$holder = [bool]$entry.holder
		$widgets = [ShotPlan]::NeedsWidgets($entry)
		return "$themeId|$($entry.endpoint)|$homeLocation|$uiState|$uiConfig|$envVars|$holder|$widgets|$($entry.widgets)"
	}

	# The entry's env object as an ordered name -> value table (empty without one).
	static [System.Collections.Specialized.OrderedDictionary] EnvVars([object]$entry) {
		$vars = [ordered]@{}
		if ($entry.env) {
			foreach ($prop in $entry.env.PSObject.Properties) { $vars[$prop.Name] = [string]$prop.Value }
		}
		return $vars
	}

	# The demo agent variant the entry asks for; empty selects the standard demo data.
	static [string] Variant([object]$entry) {
		$vars = [ShotPlan]::EnvVars($entry)
		if ($vars.Contains("ARCANE_UPLINK_DEMO_VARIANT")) { return $vars["ARCANE_UPLINK_DEMO_VARIANT"] }
		return ""
	}

	static [bool] UsesStorage([object]$entry) {
		foreach ($value in [ShotPlan]::EnvVars($entry).Values) {
			if ($value.Contains("{storageRoot}")) { return $true }
		}
		return $false
	}

	# Whether the entry captures or clicks a widget window, so the widgets seed has to be in place.
	static [bool] NeedsWidgets([object]$entry) {
		if ($entry.target -eq "widget") { return $true }
		foreach ($step in @($entry.clicks) + @($entry.after)) {
			if ($step -and $step.target -eq "widget") { return $true }
		}
		return $false
	}

	# The widgets.json to seed for the entry: its own file in $docsDir, else $fallback for a widget
	# shot; empty when the entry needs none.
	static [string] WidgetsSeed([object]$entry, [string]$docsDir, [string]$fallback) {
		if ($entry.widgets) {
			$path = Join-Path $docsDir $entry.widgets
			if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "$($entry.name): widgets file not found: $path" }
			return $path
		}
		if ([ShotPlan]::NeedsWidgets($entry)) { return $fallback }
		return ""
	}

	# Flattens the entry's mask rects into x, y, w, h quadruples; throws on a malformed rect.
	static [int[]] MaskRects([object]$entry) {
		$flat = [System.Collections.Generic.List[int]]::new()
		if (-not $entry.mask) { return $flat.ToArray() }
		foreach ($rect in @($entry.mask)) {
			$values = @($rect)
			if ($values.Count -ne 4 -or $values[2] -le 0 -or $values[3] -le 0) {
				throw "$($entry.name): mask rect must be [x, y, w, h] with positive w and h"
			}
			foreach ($value in $values) { $flat.Add([int]$value) }
		}
		return $flat.ToArray()
	}

	# Returns the problems found in a parsed plan; an empty list means the plan is clean.
	static [string[]] Lint([object[]]$entries) {
		$problems = [System.Collections.Generic.List[string]]::new()
		$names = @{}
		foreach ($entry in $entries) {
			$name = [string]$entry.name
			if (-not $name) { $problems.Add("entry without a name"); continue }
			if ($names.ContainsKey($name)) { $problems.Add("$name`: duplicate name") }
			$names[$name] = $true
			$hasTab = $false
			if ($entry.route) {
				$split = ([string]$entry.route).Split([char[]]"?", 2)
				$parts = $split[0].Split("/")
				if ([ShotPlan]::Routes -notcontains $parts[0]) { $problems.Add("$name`: unknown route '$($parts[0])'") }
				if ($parts.Count -gt 2 -or ($parts.Count -eq 2 -and $parts[1] -notmatch "^[a-z0-9]+(-[a-z0-9]+)*$")) {
					$problems.Add("$name`: malformed route '$($entry.route)'")
				}
				if ($split.Count -eq 2 -and ($split[1] -notmatch "^[a-z]+=[^&=\s]*(&[a-z]+=[^&=\s]*)*$")) {
					$problems.Add("$name`: malformed route selector '$($entry.route)' (use route/tab?key=value&key=value, %20 for spaces)")
				}
				$hasTab = $parts.Count -eq 2
			}
			foreach ($var in [ShotPlan]::EnvVars($entry).Keys) {
				if ($var -cnotmatch "^[A-Z][A-Z0-9_]*$") { $problems.Add("$name`: env name '$var' must be upper-case letters, digits and underscores") }
			}
			if ($entry.holder -and -not [ShotPlan]::UsesStorage($entry)) {
				$problems.Add("$name`: holder needs an env value with {storageRoot}")
			}
			if (-not $hasTab) {
				foreach ($click in @($entry.clicks)) {
					if ($click -and $click.target -ne "widget" -and $null -ne $click.y -and $click.y -ge 100 -and $click.y -le 140) {
						$problems.Add("$name`: click at y=$($click.y) falls in the tab bar; use a route/tab deep link")
					}
				}
			}
			try { [ShotPlan]::MaskRects($entry) | Out-Null } catch { $problems.Add($PSItem.ToString()) }
		}
		return $problems.ToArray()
	}

	# Compares plan entries (skipped and manual ones included) with the image names the docs
	# reference. An entry marked "pending" is a shot not yet referenced and must stay unreferenced
	# until the flag is removed; every other entry must be referenced.
	static [string[]] Coverage([object[]]$entries, [string[]]$referenced) {
		$problems = [System.Collections.Generic.List[string]]::new()
		$known = @{}
		foreach ($entry in $entries) {
			$name = [string]$entry.name
			$known[$name] = $true
			$isReferenced = $referenced -contains $name
			if ($entry.pending -and $isReferenced) { $problems.Add("$name`: referenced by the docs, remove the pending flag") }
			if (-not $entry.pending -and -not $isReferenced) { $problems.Add("$name`: no doc references images/$name.png") }
			if ($entry.skip -and -not $entry.manual) { $problems.Add("$name`: skipped entry needs a manual reason") }
		}
		foreach ($ref in $referenced) {
			if (-not $known.ContainsKey($ref)) { $problems.Add("$ref`: referenced by the docs but not in the plan") }
		}
		return $problems.ToArray()
	}

	# Merges the entry's uiConfig keys into the top level of a parsed ui.json.
	static [void] ApplyUiConfig([object]$ui, [object]$uiConfig) {
		if (-not $uiConfig) { return }
		foreach ($prop in $uiConfig.PSObject.Properties) {
			$ui | Add-Member -NotePropertyName $prop.Name -NotePropertyValue $prop.Value -Force
		}
	}

	# Merges the entry's uiState keys into the ui_state map of a parsed ui.json.
	static [void] ApplyUiState([object]$ui, [object]$uiState) {
		if (-not $uiState) { return }
		if ($null -eq $ui.PSObject.Properties["ui_state"] -or $null -eq $ui.ui_state) {
			$ui | Add-Member -NotePropertyName "ui_state" -NotePropertyValue ([pscustomobject]@{}) -Force
		}
		foreach ($prop in $uiState.PSObject.Properties) {
			$ui.ui_state | Add-Member -NotePropertyName $prop.Name -NotePropertyValue $prop.Value -Force
		}
	}
}

class ShotRunner {
	[UiSession]$Session
	[string]$OutDir

	ShotRunner([UiSession]$session, [string]$outDir) {
		$this.Session = $session
		$this.OutDir = $outDir
	}

	[void] Capture($shot) {
		try {
			if ($shot.route) {
				$this.Session.Route($shot.route)
				Start-Sleep -Seconds 2
			}
			$this.RunInputs($shot.clicks)
			$settle = if ($shot.settleMs) { [int]$shot.settleMs } else { 4000 }
			Start-Sleep -Milliseconds $settle
			$path = Join-Path $this.OutDir "$($shot.name).png"
			$mode = if ($shot.target) { [string]$shot.target } else { "main" }
			switch ($mode) {
				"widget" { ([type]"DocWin")::SavePrintWindow($this.Session.Widget(), $path) }
				"popup" {
					$popup = ([type]"DocWin")::Popup([uint32]$this.Session.Proc.Id)
					if ($popup -eq [IntPtr]::Zero) { throw "no popup window found" }
					([type]"DocWin")::SavePrintWindow($popup, $path)
				}
				"screen" {
					$margin = if ($shot.margin) { [int]$shot.margin } else { 0 }
					([type]"DocWin")::SaveScreenCrop($this.Session.Main(), $margin, $path)
				}
				"region" { ([type]"DocWin")::SaveScreenRegion([int]$shot.rect[0], [int]$shot.rect[1], [int]$shot.rect[2], [int]$shot.rect[3], $path) }
				default { ([type]"DocWin")::SavePrintWindow($this.Session.Main(), $path) }
			}
			$this.Mask($shot, $mode, $path)
			[Logger]::Log("captured $($shot.name)", "Green")
			$this.RunInputs($shot.after)
		} catch {
			[Logger]::Log("FAILURE: $($shot.name): $($PSItem.ToString())", "Red")
		}
	}

	[void] Mask($shot, [string]$mode, [string]$path) {
		$rects = [ShotPlan]::MaskRects($shot)
		if ($rects.Count -eq 0) { return }
		$win = [type]"DocWin"
		$offset = @(0, 0)
		switch ($mode) {
			"widget" { $offset = $win::ClientOffset($this.Session.Widget(), 0) }
			"popup" { $offset = $win::ClientOffset($win::Popup([uint32]$this.Session.Proc.Id), 0) }
			"screen" {
				$margin = if ($shot.margin) { [int]$shot.margin } else { 0 }
				$offset = $win::ClientOffset($this.Session.Main(), $margin)
			}
			"region" { $offset = @(0, 0) }
			default { $offset = $win::ClientOffset($this.Session.Main(), 0) }
		}
		$win::Mask($path, $rects, $offset[0], $offset[1])
	}

	[void] RunInputs($inputs) {
		if (-not $inputs) { return }
		$win = [type]"DocWin"
		foreach ($c in $inputs) {
			$target = if ($c.target -eq "widget") { $this.Session.Widget() } else { $this.Session.Main() }
			if (-not $c.keepFocus) { $win::SetForegroundWindow($target) | Out-Null }
			$wait = if ($c.waitMs) { [int]$c.waitMs } else { 700 }
			if ($null -eq $c.x -and -not $c.key -and $null -eq $c.text -and -not $c.drag) {
				# Wait-only step: just the waitMs pause below.
			} elseif ($c.focusPopup) {
				$popup = $win::Popup([uint32]$this.Session.Proc.Id)
				if ($popup -eq [IntPtr]::Zero) { throw "no popup window to focus" }
				$win::SetForegroundWindow($popup) | Out-Null
			} elseif ($c.hover) {
				$win::Hover($target, [int]$c.x, [int]$c.y)
			} elseif ($c.key) {
				$win::KeyMod([byte]$c.key, [bool]$c.shift, [bool]$c.ctrl)
			} elseif ($null -ne $c.text) {
				$win::Type([string]$c.text)
			} elseif ($null -ne $c.wheel) {
				$win::Wheel($target, [int]$c.x, [int]$c.y, [int]$c.wheel)
			} elseif ($c.double) {
				$win::DoubleClick($target, [int]$c.x, [int]$c.y)
			} elseif ($c.drag) {
				$win::Drag($target, [int]$c.drag[0], [int]$c.drag[1], [int]$c.drag[2], [int]$c.drag[3])
			} else {
				$win::Click($target, [int]$c.x, [int]$c.y, ($c.button -eq "right"))
			}
			Start-Sleep -Milliseconds $wait
		}
	}
}
#endregion

#region Script Execution
$backup = $null
$session = $null
$demoAgent = $null
$storage = $null
$envScope = [EnvScope]::new()
$inheritedEndpoint = $null
try {
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	if (-not $Plan) { $Plan = Join-Path $PSScriptRoot "doc-screenshots.json" }
	if (-not $OutputDir) { $OutputDir = Join-Path $repoRoot "docs\user\images" }
	if (-not $Exe) { $Exe = Join-Path $repoRoot "target\debug\uplink-ui.exe" }
	if (-not $WidgetsJson) { $WidgetsJson = Join-Path $PSScriptRoot "widgets-demo.json" }
	if (@([DevIdentity]::RunningUi()).Count -gt 0) {
		throw "a development uplink-ui process is already running; close it first"
	}
	if ($Build) {
		& cargo build -p uplink-app --manifest-path (Join-Path $repoRoot "Cargo.toml")
		if ($LASTEXITCODE -ne 0) { throw "uplink-app build failed" }
	}
	$exePath = (Resolve-Path $Exe).Path
	$problem = [DevIdentity]::BinaryProblem($exePath, [DevIdentity]::AppId)
	if ($problem) { throw $problem }
	# Refused before anything is written: the inherited endpoint and every one the
	# plan names.
	[DevIdentity]::Endpoint() | Out-Null
	$entries = @((Get-Content $Plan -Raw | ConvertFrom-Json) | Where-Object { -not $_.skip })
	if ($Only) {
		$wanted = @($Only | ForEach-Object { $_ -split "," })
		$entries = @($entries | Where-Object { $wanted -contains $_.name })
	}
	foreach ($entry in $entries) {
		if ($entry.endpoint) { [DevIdentity]::RequireNotInstalled([string]$entry.endpoint) }
	}
	New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
	$outDir = (Resolve-Path $OutputDir).Path
	$configDir = [DevIdentity]::ConfigDirectory()
	$backup = [ConfigBackup]::new($configDir)
	$backup.Save()

	# A side-by-side agent endpoint exported by the caller applies to every group
	# that sets none of its own.
	$inheritedEndpoint = [Environment]::GetEnvironmentVariable("ARCANE_UPLINK_ENDPOINT", "Process")
	$problems = [ShotPlan]::Lint($entries)
	if ($problems.Count -gt 0) { throw "plan problems: $($problems -join '; ')" }
	if ($Demo) {
		$demoAgent = [DemoAgent]::new($repoRoot, $AgentExe)
		$demoAgent.Start()
		[Environment]::SetEnvironmentVariable("ARCANE_UPLINK_ENDPOINT", $demoAgent.Endpoint, "Process")
		$inheritedEndpoint = $demoAgent.Endpoint
	}
	$groups = $entries | Group-Object -Property @{ Expression = { [ShotPlan]::GroupKey($_, $Theme) } }
	foreach ($group in $groups) {
		$first = $group.Group[0]
		$backup.Restore()
		$themeId = if ($first.theme) { $first.theme } else { $Theme }
		if ($Demo -and [ShotPlan]::Variant($first) -ne $demoAgent.Variant) {
			$demoAgent.Stop()
			$demoAgent.Start([ShotPlan]::Variant($first))
		}
		$storageRoot = ""
		if ([ShotPlan]::UsesStorage($first)) {
			$storage = [StorageDemo]::new($repoRoot)
			$storageRoot = $storage.Start([bool]$first.holder)
		}
		foreach ($pair in [ShotPlan]::EnvVars($first).GetEnumerator()) {
			if ($pair.Key -eq "ARCANE_UPLINK_DEMO_VARIANT") { continue }
			$envScope.Set($pair.Key, $pair.Value.Replace("{storageRoot}", $storageRoot))
		}
		$ui = $backup.UiSettings()
		[ShotPlan]::ApplyUiConfig($ui, [pscustomobject]@{ theme_id = $themeId; title_bar = "themed" })
		if ($first.homeLocation) { [ShotPlan]::ApplyUiConfig($ui, [pscustomobject]@{ home_location = $first.homeLocation }) }
		[ShotPlan]::ApplyUiState($ui, $first.uiState)
		if ($Demo) { $ui | Add-Member -NotePropertyName "time_zone" -NotePropertyValue "UTC" -Force }
		[ShotPlan]::ApplyUiConfig($ui, $first.uiConfig)
		$backup.WriteUi($ui)
		$widgetsSeed = [ShotPlan]::WidgetsSeed($first, $PSScriptRoot, $WidgetsJson)
		if ($widgetsSeed) { Copy-Item -LiteralPath $widgetsSeed -Destination (Join-Path $configDir "widgets.json") -Force }
		if ($first.endpoint) { [Environment]::SetEnvironmentVariable("ARCANE_UPLINK_ENDPOINT", [string]$first.endpoint, "Process") }
		$session = [UiSession]::new($exePath, $Width, $Height)
		$session.Start()
		if ($ListWindows) {
			Start-Sleep -Seconds 3
			foreach ($h in [DocWin]::Windows([uint32]$session.Proc.Id, [NullString]::Value)) {
				$r = New-Object DocWin+RECT
				[DocWin]::GetWindowRect($h, [ref]$r) | Out-Null
				[Logger]::Log("$h '$([DocWin]::Title($h))' $($r.L),$($r.T) $($r.R - $r.L)x$($r.B - $r.T)", "Cyan")
			}
			break
		}
		$runner = [ShotRunner]::new($session, $outDir)
		foreach ($shot in $group.Group) { $runner.Capture($shot) }
		$session.Stop()
		$session = $null
		$envScope.Restore()
		if ($null -ne $storage) {
			$storage.Stop()
			$storage = $null
		}
		[Environment]::SetEnvironmentVariable("ARCANE_UPLINK_ENDPOINT", $inheritedEndpoint, "Process")
	}
} catch {
	[Logger]::Log("FAILURE: $($PSItem.ToString())", "Red")
	$global:LASTEXITCODE = 1
} finally {
	if ($null -ne $session) { $session.Stop() }
	$envScope.Restore()
	if ($null -ne $storage) { $storage.Stop() }
	if ($null -ne $demoAgent) {
		$demoAgent.Stop()
		[Environment]::SetEnvironmentVariable("ARCANE_UPLINK_ENDPOINT", $null, "Process")
	}
	Start-Sleep -Milliseconds 500
	if ($null -ne $backup) {
		$backup.Restore()
		$backup.Report()
	}
}
#endregion
