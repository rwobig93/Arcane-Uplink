using module '..\PerfCommon.psm1'

<#
.SYNOPSIS
	Pester spec for the pure classes PerfCommon.psm1 gained while fixing the
	widget perf harness's process-identity diagnostic defect (2026-09-19
	investigation): [ProcessTreeWalker] (descendant-of-one-PID discovery,
	replacing a global process-name/command-line match) and
	[SampleFailureClassifier] (why UiProcessSampler.SampleWindow returned
	$null, replacing the single guessed "did the app exit?" message).

.DESCRIPTION
	Imported directly via `using module` rather than
	scripts/perf/tests/PerfScriptClassLoader.psm1's scratch-file trick: that
	trick exists only for the Measure-*.ps1 harness *scripts*, which have a
	live-process script body after their `#region Classes` block that must
	never run during a unit test. PerfCommon.psm1 is already nothing but
	class declarations - no top-level executable code to strip out - so it
	is safe to `using module` straight into a Pester spec, the same way
	Measure-WidgetPerf.ps1 and Measure-UiPerf.ps1 themselves do.
#>

Describe "ProcessTreeWalker.DescendantPids" {
	It "finds a direct child of the root pid" {
		$snapshot = @([pscustomobject]@{ pid = 200; parentPid = 100 })
		$result = @([ProcessTreeWalker]::DescendantPids($snapshot, 100))
		# Joined-string comparison, not `$result | Should Be @(...)`: this
		# Pester version's array handling of a piped `Should Be` only checks
		# that every *actual* element appears somewhere in the *expected*
		# array - a strict subset of `$expected` still reports a pass, which
		# would have silently hidden the exact "missing a descendant" bug
		# this test exists to catch.
		($result -join ",") | Should Be "200"
	}

	It "finds a grandchild reached through an intermediate process (host -> browser -> renderer)" {
		$snapshot = @(
			[pscustomobject]@{ pid = 200; parentPid = 100 },
			[pscustomobject]@{ pid = 300; parentPid = 200 }
		)
		$result = @([ProcessTreeWalker]::DescendantPids($snapshot, 100) | Sort-Object)
		($result -join ",") | Should Be "200,300"
	}

	It "excludes a process that is not a descendant of the root pid, even if present in the snapshot" {
		$snapshot = @(
			[pscustomobject]@{ pid = 200; parentPid = 100 },
			[pscustomobject]@{ pid = 999; parentPid = 555 }
		)
		$result = @([ProcessTreeWalker]::DescendantPids($snapshot, 100))
		($result -join ",") | Should Be "200"
	}

	It "returns an empty array when the root pid has no descendants in the snapshot" {
		$snapshot = @([pscustomobject]@{ pid = 999; parentPid = 555 })
		$result = @([ProcessTreeWalker]::DescendantPids($snapshot, 100))
		$result.Count | Should Be 0
	}

	It "does not loop forever on a cyclic snapshot" {
		$snapshot = @(
			[pscustomobject]@{ pid = 100; parentPid = 200 },
			[pscustomobject]@{ pid = 200; parentPid = 100 }
		)
		{ [ProcessTreeWalker]::DescendantPids($snapshot, 100) } | Should Not Throw
	}

	It "de-duplicates a pid reachable by more than one path" {
		$snapshot = @(
			[pscustomobject]@{ pid = 200; parentPid = 100 },
			[pscustomobject]@{ pid = 300; parentPid = 100 },
			[pscustomobject]@{ pid = 300; parentPid = 200 }
		)
		$result = @([ProcessTreeWalker]::DescendantPids($snapshot, 100))
		($result | Where-Object { $_ -eq 300 }).Count | Should Be 1
	}
}

Describe "SampleFailureClassifier.Describe" {
	It "reports a known exit code when the host process exited and one was obtainable" {
		$message = [SampleFailureClassifier]::Describe($true, 4242, $true, 1, $null)
		$message | Should Match "4242"
		$message | Should Match "exit code 1"
		$message | Should Match "exited"
	}

	It "reports the exit code as unknown - never a guessed number - when it could not be obtained" {
		$message = [SampleFailureClassifier]::Describe($true, 4242, $false, $null, $null)
		$message | Should Match "unknown"
		$message | Should Not Match "exit code 0"
	}

	It "reports a thrown exception distinctly from the host exiting" {
		$message = [SampleFailureClassifier]::Describe($false, 4242, $false, $null, "boom")
		$message | Should Match "boom"
		$message | Should Not Match "exited during the sampling window"
	}

	It "prefers the exception explanation over a stale hostExited flag if both were somehow set" {
		$message = [SampleFailureClassifier]::Describe($true, 4242, $false, $null, "boom")
		$message | Should Match "boom"
	}
}
