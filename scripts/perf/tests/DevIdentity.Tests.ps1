using module '..\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Pester spec for [DevIdentity] (scripts/perf/lib/DevIdentity.psm1): the
	binary check, the path-based process check and the endpoint rules. Uses
	files and a pipe it creates itself - no app or agent.
#>

Describe "DevIdentity.BinaryProblem" {
	$dev = Join-Path $TestDrive "dev.exe"
	$installed = Join-Path $TestDrive "installed.exe"
	[System.IO.File]::WriteAllBytes($dev, [byte[]](@(0, 255) + [System.Text.Encoding]::ASCII.GetBytes("xx$([DevIdentity]::AppId)xx") + @(0)))
	[System.IO.File]::WriteAllBytes($installed, [byte[]](@(0, 255) + [System.Text.Encoding]::ASCII.GetBytes("xxdev.arcaneuplink.app\\.\pipe\arcane-uplinkxx") + @(0)))

	It "accepts a binary that carries the dev name" {
		[DevIdentity]::BinaryProblem($dev, [DevIdentity]::AppId) | Should BeNullOrEmpty
	}

	It "refuses a binary with only the installed names" {
		[DevIdentity]::BinaryProblem($installed, [DevIdentity]::AppId) | Should Match "not a development build"
		[DevIdentity]::BinaryProblem($installed, [DevIdentity]::AgentMarker) | Should Match "not a development build"
	}

	It "refuses a file that does not exist" {
		[DevIdentity]::BinaryProblem((Join-Path $TestDrive "none.exe"), [DevIdentity]::AppId) | Should Match "not a development build"
	}

	It "resolves a relative path against the PowerShell location" {
		Push-Location $TestDrive
		try { [DevIdentity]::FileContains(".\dev.exe", [DevIdentity]::AppId) | Should Be $true }
		finally { Pop-Location }
	}
}

Describe "DevIdentity.DevProcesses" {
	$dev = Join-Path $TestDrive "dev\uplink-ui.exe"
	$installed = Join-Path $TestDrive "installed\uplink-ui.exe"
	New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dev), (Split-Path -Parent $installed) | Out-Null
	Set-Content -Path $dev -Value ([DevIdentity]::AppId) -Encoding Ascii
	Set-Content -Path $installed -Value "dev.arcaneuplink.app" -Encoding Ascii

	It "keeps only processes running a development executable" {
		$processes = @(
			[pscustomobject]@{ Id = 1; Path = $installed },
			[pscustomobject]@{ Id = 2; Path = $dev },
			[pscustomobject]@{ Id = 3; Path = $null }
		)
		$found = @([DevIdentity]::DevProcesses($processes, [DevIdentity]::AppId))
		$found.Count | Should Be 1
		$found[0].Id | Should Be 2
	}

	It "counts a process with an unreadable path as installed" {
		@([DevIdentity]::DevProcesses(@([pscustomobject]@{ Id = 3; Path = $null }), [DevIdentity]::AppId)).Count | Should Be 0
	}

	It "is empty without processes" {
		@([DevIdentity]::DevProcesses(@(), [DevIdentity]::AppId)).Count | Should Be 0
	}
}

Describe "DevIdentity.Endpoint" {
	$previous = $env:ARCANE_UPLINK_ENDPOINT
	try {
		It "is the dev pipe without an override" {
			$env:ARCANE_UPLINK_ENDPOINT = $null
			[DevIdentity]::Endpoint() | Should Be "\\.\pipe\arcane-uplink-dev"
		}

		It "takes another endpoint from the environment" {
			$env:ARCANE_UPLINK_ENDPOINT = "\\.\pipe\arcane-uplink-perf-x"
			[DevIdentity]::Endpoint() | Should Be "\\.\pipe\arcane-uplink-perf-x"
		}

		It "refuses the installed service's pipe under any spelling" {
			$env:ARCANE_UPLINK_ENDPOINT = "\\.\pipe\arcane-uplink"
			{ [DevIdentity]::Endpoint() } | Should Throw "installed"
			{ [DevIdentity]::RequireNotInstalled("//./pipe/Arcane-Uplink") } | Should Throw "installed"
		}
	}
	finally {
		$env:ARCANE_UPLINK_ENDPOINT = $previous
	}
}

Describe "DevIdentity.IsListening" {
	It "sees a pipe only while it is served" {
		$endpoint = [DevIdentity]::ScratchEndpoint("spec")
		[DevIdentity]::IsListening($endpoint) | Should Be $false
		$server = New-Object System.IO.Pipes.NamedPipeServerStream($endpoint.Substring($endpoint.LastIndexOf("\") + 1))
		try { [DevIdentity]::IsListening($endpoint) | Should Be $true }
		finally { $server.Dispose() }
	}
}
