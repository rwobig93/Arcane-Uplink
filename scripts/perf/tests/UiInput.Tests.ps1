using module '..\lib\UiInput.psm1'
using module '..\PerfCommon.psm1'

<#
.SYNOPSIS
	Pester spec for the pure geometry in lib/UiInput.psm1 ([HoverSweep]) and the
	ui.json seed of the collapsed sidebar. No window, cursor or process.
#>

Describe "HoverSweep.Points" {
	It "yields one point per collapsed nav entry, all in the collapsed sidebar column" {
		$points = [HoverSweep]::Points(100, 50, 1.0, 40, 20)
		$points.Count | Should Be 10
		foreach ($point in $points) { $point[0] | Should Be 132 }
	}

	It "starts below the title bar, toggle row and paddings and steps one entry at a time" {
		$points = [HoverSweep]::Points(0, 0, 1.0, 40, 20)
		# 40 title + 10 pad + 20 toggle + 10 gap + 20 half entry
		$points[0][1] | Should Be 100
		$points[1][1] | Should Be 144
		$points[9][1] | Should Be (100 + 9 * 44)
	}

	It "scales logical offsets by the display scale and keeps the window origin" {
		$points = [HoverSweep]::Points(10, 20, 1.5, 40, 20)
		$points[0][0] | Should Be (10 + 48)
		$points[0][1] | Should Be (20 + 150)
	}
}

Describe "HoverSweep.PointsFor" {
	It "centres the expanded sidebar column on its own width" {
		$points = [HoverSweep]::PointsFor(100, 50, 1.0, 40, 20, [HoverSweep]::ExpandedWidth, [HoverSweep]::ExpandedEntries)
		foreach ($point in $points) { $point[0] | Should Be 210 }
	}

	It "visits only the tooltip entry and its neighbour, at their own rows" {
		$points = [HoverSweep]::PointsFor(0, 0, 1.0, 40, 20, [HoverSweep]::ExpandedWidth, [HoverSweep]::ExpandedEntries)
		$points.Count | Should Be 2
		$points[0][1] | Should Be (100 + 4 * 44)
		$points[1][1] | Should Be (100 + 5 * 44)
	}
}

Describe "HoverSweep.IndexAt" {
	It "rests on one entry per dwell, top to bottom" {
		[HoverSweep]::IndexAt(0, 600, 10) | Should Be 0
		[HoverSweep]::IndexAt(599, 600, 10) | Should Be 0
		[HoverSweep]::IndexAt(600, 600, 10) | Should Be 1
		[HoverSweep]::IndexAt(5400, 600, 10) | Should Be 9
	}

	It "wraps back to the top after the last entry" {
		[HoverSweep]::IndexAt(6000, 600, 10) | Should Be 0
		[HoverSweep]::IndexAt(6600, 600, 10) | Should Be 1
	}

	It "stays on the first entry for a bad dwell or a negative time" {
		[HoverSweep]::IndexAt(1000, 0, 10) | Should Be 0
		[HoverSweep]::IndexAt(-5, 600, 10) | Should Be 0
	}
}

Describe "HoverSweep.ParkPoint" {
	It "prefers the right of the window" {
		$p = [HoverSweep]::ParkPoint(100, 100, 900, 700, 1920, 1080)
		$p[0] | Should Be 910
		$p[1] | Should Be 110
	}

	It "falls back to the left, then below, then above" {
		([HoverSweep]::ParkPoint(300, 100, 1910, 700, 1920, 1080))[0] | Should Be 290
		$below = [HoverSweep]::ParkPoint(0, 0, 1915, 700, 1920, 1080)
		$below[1] | Should Be 710
		$above = [HoverSweep]::ParkPoint(0, 300, 1915, 1075, 1920, 1080)
		$above[1] | Should Be 290
	}

	It "uses the window's own corner when it fills the screen" {
		$p = [HoverSweep]::ParkPoint(0, 0, 1920, 1080, 1920, 1080)
		$p[0] | Should Be 1918
		$p[1] | Should Be 1078
	}
}

Describe "UiRunConfig.WithSidebarCollapsed" {
	It "adds sidebar_collapsed and keeps the other settings" {
		$parsed = [UiRunConfig]::WithSidebarCollapsed('{"version":1,"theme_id":"tron"}', $true) | ConvertFrom-Json
		$parsed.sidebar_collapsed | Should Be $true
		$parsed.theme_id | Should Be "tron"
	}

	It "overwrites an existing value" {
		$parsed = [UiRunConfig]::WithSidebarCollapsed('{"version":1,"sidebar_collapsed":false}', $true) | ConvertFrom-Json
		$parsed.sidebar_collapsed | Should Be $true
	}

	It "starts from a minimal document when there is no ui.json" {
		$parsed = [UiRunConfig]::WithSidebarCollapsed($null, $true) | ConvertFrom-Json
		$parsed.version | Should Be 1
		$parsed.sidebar_collapsed | Should Be $true
	}
}
