<#
.SYNOPSIS
	Win32 input and screen helpers plus the collapsed-sidebar hover sweep shared
	by the `scripts/perf/Measure-*.ps1` harnesses that drive the real window.

.DESCRIPTION
	A `.psm1` module imported with `using module` (see PerfCommon.psm1 for why).
	The native type is registered at module load; class methods reach it through
	a runtime type lookup because classes resolve type literals when the module
	is parsed, before Add-Type has run.

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/lib/UiInput.psm1
#>

if (-not ("ArcaneUplinkInput.Native" -as [type])) {
	Add-Type -ReferencedAssemblies "System.Drawing" -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

namespace ArcaneUplinkInput {
	public struct Rect { public int Left, Top, Right, Bottom; }

	public static class Native {
		[StructLayout(LayoutKind.Sequential)]
		private struct MouseInput { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr dwExtraInfo; }
		[StructLayout(LayoutKind.Sequential)]
		private struct Input { public uint type; public MouseInput mi; }

		[DllImport("user32.dll")] private static extern uint SendInput(uint count, Input[] inputs, int size);
		[DllImport("user32.dll")] private static extern bool SetCursorPos(int x, int y);
		[DllImport("user32.dll")] private static extern bool SetForegroundWindow(IntPtr hWnd);
		[DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr hWnd, out Rect rect);
		[DllImport("user32.dll")] private static extern bool SetProcessDPIAware();
		[DllImport("user32.dll")] private static extern uint GetDpiForWindow(IntPtr hWnd);
		[DllImport("user32.dll")] private static extern int GetSystemMetrics(int index);

		public static void Init() { SetProcessDPIAware(); }

		// Device pixels per logical pixel of the window's monitor (1.0 at 96 dpi).
		public static double Scale(IntPtr hWnd) {
			uint dpi = GetDpiForWindow(hWnd);
			return dpi == 0 ? 1.0 : dpi / 96.0;
		}

		public static int ScreenWidth() { return GetSystemMetrics(0); }
		public static int ScreenHeight() { return GetSystemMetrics(1); }

		public static bool Focus(IntPtr hWnd) { return SetForegroundWindow(hWnd); }

		public static Rect WindowRect(IntPtr hWnd) {
			Rect r;
			GetWindowRect(hWnd, out r);
			return r;
		}

		public static void Click(int x, int y) {
			SetCursorPos(x, y);
			Press();
		}

		public static void MoveCursor(int x, int y) { SetCursorPos(x, y); }

		public static void Press() {
			var down = new Input { type = 0, mi = new MouseInput { dwFlags = 0x0002 } };
			var up = new Input { type = 0, mi = new MouseInput { dwFlags = 0x0004 } };
			SendInput(2, new[] { down, up }, Marshal.SizeOf(typeof(Input)));
		}

		// BGRA bytes of a screen region.
		public static byte[] Capture(int x, int y, int width, int height) {
			using (var bitmap = new Bitmap(width, height, PixelFormat.Format32bppArgb)) {
				using (var g = Graphics.FromImage(bitmap)) {
					g.CopyFromScreen(x, y, 0, 0, new Size(width, height));
				}
				var data = bitmap.LockBits(new Rectangle(0, 0, width, height), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
				try {
					var bytes = new byte[data.Stride * height];
					Marshal.Copy(data.Scan0, bytes, 0, bytes.Length);
					return bytes;
				}
				finally { bitmap.UnlockBits(data); }
			}
		}

		// Mean absolute difference per colour channel; the alpha byte of each
		// BGRA pixel is skipped. Arrays of different length differ completely.
		public static double MeanAbsDiff(byte[] a, byte[] b) {
			if (a.Length != b.Length || a.Length == 0) return 255.0;
			long sum = 0;
			long count = 0;
			for (int i = 0; i < a.Length; i++) {
				if ((i & 3) == 3) continue;
				sum += Math.Abs(a[i] - b[i]);
				count++;
			}
			return count == 0 ? 0.0 : (double)sum / count;
		}
	}
}
'@
}

# Cursor positions for hovering the collapsed sidebar. Pure geometry so the
# sweep can be unit-tested without a window.
class HoverSweep {
	# Logical-pixel layout of the collapsed sidebar (crates/uplink-app/src/shell/sidebar.rs):
	# 10 px padding, a toggle row, a 10 px gap, then 40 px entries 4 px apart.
	static [int]$EntryCount = 10
	static [double]$CollapsedWidth = 64
	static [double]$ExpandedWidth = 220
	# Expanded sidebar entries that carry a tooltip (Reachability) and the entry
	# after it, so the cursor leaves and re-arms the tooltip on every sweep.
	static [int[]]$ExpandedEntries = @(4, 5)
	static [double]$ItemHeight = 40
	static [double]$ItemGap = 4

	# Screen centres of the collapsed entries, in device pixels. The
	# title bar is not part of the sidebar, so it is added to the first entry's top.
	static [object[]] Points([int]$left, [int]$top, [double]$scale, [double]$titleBarHeight, [double]$toggleRowHeight) {
		return [HoverSweep]::PointsFor($left, $top, $scale, $titleBarHeight, $toggleRowHeight, [HoverSweep]::CollapsedWidth, (0..([HoverSweep]::EntryCount - 1)))
	}

	# Screen centres of the chosen sidebar entries for a sidebar `width` logical pixels wide.
	static [object[]] PointsFor([int]$left, [int]$top, [double]$scale, [double]$titleBarHeight, [double]$toggleRowHeight, [double]$width, [int[]]$entries) {
		$points = New-Object System.Collections.Generic.List[object]
		$x = [int][math]::Round($left + ($width / 2) * $scale)
		foreach ($i in $entries) {
			$offset = $titleBarHeight + 10 + $toggleRowHeight + 10 + ($i * ([HoverSweep]::ItemHeight + [HoverSweep]::ItemGap)) + ([HoverSweep]::ItemHeight / 2)
			$points.Add(@($x, [int][math]::Round($top + $offset * $scale)))
		}
		return $points.ToArray()
	}

	# Index of the entry under the cursor `elapsedMs` into the sweep: one dwell
	# per entry, top to bottom, then back to the top.
	static [int] IndexAt([double]$elapsedMs, [double]$dwellMs, [int]$count) {
		if ($count -lt 1 -or $dwellMs -le 0 -or $elapsedMs -lt 0) { return 0 }
		return [int]([math]::Floor($elapsedMs / $dwellMs) % $count)
	}

	# A point outside the window so no hover state applies: right of it, then
	# left, below, above; the window's own bottom-right corner when it fills the
	# screen.
	static [int[]] ParkPoint([int]$left, [int]$top, [int]$right, [int]$bottom, [int]$screenWidth, [int]$screenHeight) {
		if ($right + 20 -lt $screenWidth) { return @(($right + 10), ($top + 10)) }
		if ($left - 20 -gt 0) { return @(($left - 10), ($top + 10)) }
		if ($bottom + 20 -lt $screenHeight) { return @(($left + 10), ($bottom + 10)) }
		if ($top - 20 -gt 0) { return @(($left + 10), ($top - 10)) }
		return @(($right - 2), ($bottom - 2))
	}
}

# Moves the real cursor over the sidebar (collapsed, or the tooltip entries of the expanded one) of one window, or parks it
# outside the window, so hover work shows up in a frame probe.
class SidebarHover {
	[IntPtr]$Handle
	[double]$DwellMs
	[double]$TitleBarHeight
	[double]$ToggleRowHeight
	[object[]]$Points
	[int[]]$Park
	[int]$Index = -1
	[int]$Jitter = 0
	[bool]$Expanded = $false

	SidebarHover([IntPtr]$handle, [double]$dwellMs, [double]$titleBarHeight, [double]$toggleRowHeight) {
		$this.Handle = $handle
		$this.DwellMs = $dwellMs
		$this.TitleBarHeight = $titleBarHeight
		$this.ToggleRowHeight = $toggleRowHeight
	}

	# Reads the window rectangle once; the window is not moved during a run.
	[void] Prepare() {
		$native = [type]"ArcaneUplinkInput.Native"
		$native::Init()
		$native::Focus($this.Handle) | Out-Null
		Start-Sleep -Milliseconds 300
		$rect = $native::WindowRect($this.Handle)
		$scale = $native::Scale($this.Handle)
		$this.Points = if ($this.Expanded) {
			[HoverSweep]::PointsFor($rect.Left, $rect.Top, $scale, $this.TitleBarHeight, $this.ToggleRowHeight, [HoverSweep]::ExpandedWidth, [HoverSweep]::ExpandedEntries)
		}
		else {
			[HoverSweep]::Points($rect.Left, $rect.Top, $scale, $this.TitleBarHeight, $this.ToggleRowHeight)
		}
		$this.Park = [HoverSweep]::ParkPoint($rect.Left, $rect.Top, $rect.Right, $rect.Bottom, $native::ScreenWidth(), $native::ScreenHeight())
		$this.MoveToPark()
	}

	[void] MoveToPark() {
		$native = [type]"ArcaneUplinkInput.Native"
		$native::MoveCursor($this.Park[0], $this.Park[1])
	}

	# Positions the cursor for `elapsedMs` into the sweep. A one pixel
	# alternation per call keeps cursor-move events flowing while it rests on
	# an entry, as a real hand would.
	[int] Tick([double]$elapsedMs) {
		$native = [type]"ArcaneUplinkInput.Native"
		$this.Index = [HoverSweep]::IndexAt($elapsedMs, $this.DwellMs, $this.Points.Count)
		$point = $this.Points[$this.Index]
		$this.Jitter = 1 - $this.Jitter
		$native::MoveCursor([int]$point[0] + $this.Jitter, [int]$point[1])
		return $this.Index
	}
}
