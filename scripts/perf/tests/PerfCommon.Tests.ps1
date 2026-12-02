using module '..\PerfCommon.psm1'

<#
.SYNOPSIS
	Pester spec for the pure classes in PerfCommon.psm1: [SampleFailureClassifier]
	(why UiProcessSampler.SampleWindow returned $null).

.DESCRIPTION
	Imported directly via `using module` rather than
	scripts/perf/tests/PerfScriptClassLoader.psm1's scratch-file trick: that
	trick exists only for the Measure-*.ps1 harness *scripts*, which have a
	live-process script body after their `#region Classes` block that must
	never run during a unit test. PerfCommon.psm1 is already nothing but
	class declarations, so it is safe to `using module` straight into a spec.
#>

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

Describe "UiProcessSampler" {
	It "targets only the iced app's single uplink-ui process" {
		([UiProcessSampler]::HostNames -join ",") | Should Be "uplink-ui"
	}

	It "does not bind to a missing process" {
		$sampler = [UiProcessSampler]::new()
		$sampler.BindToProcess($null) | Should Be $false
	}
}
