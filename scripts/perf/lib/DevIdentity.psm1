<#
.SYNOPSIS
	The names a development build uses, and how the scripts tell one apart from
	an installed Arcane Uplink.

.DESCRIPTION
	Mirrors the dev names in crates/uplink-core/src/build_identity.rs. The perf
	and screenshot scripts only ever drive development binaries, so they can run
	beside an installed app and its service without reading or changing that
	install. A binary is a development one when it contains a dev name, which the
	release guard keeps out of every shipped binary. A running process is a
	development one when its executable is; a process whose path cannot be read
	(a service seen without elevation) counts as installed.

	Import with `using module`.

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/lib/DevIdentity.psm1
#>

class DevIdentity {
	# Settings (%APPDATA%) and cache (%LOCALAPPDATA%) folder; only uplink-ui
	# carries it.
	static [string]$AppId = "dev.arcaneuplink.app-dev"
	# Part of the dev endpoint, which uplink-agent carries.
	static [string]$AgentMarker = "arcane-uplink-dev"
	static [string]$PipeName = "\\.\pipe\arcane-uplink-dev"
	static [string]$InstalledPipeName = "\\.\pipe\arcane-uplink"
	static [string]$LogFolder = "ArcaneUplink-Dev"
	static [string]$BuildCommand = "cargo build --release -p uplink-app -p uplink-agent --features uplink-app/dev-identity,uplink-agent/dev-identity --target-dir target/dev-identity"

	static [string] ConfigDirectory() {
		return (Join-Path $env:APPDATA ([DevIdentity]::AppId))
	}

	static [string] LogFile([string]$name) {
		return (Join-Path $env:LOCALAPPDATA "$([DevIdentity]::LogFolder)\logs\$name")
	}

	static [bool] FileContains([string]$path, [string]$text) {
		try {
			# .NET resolves relative paths against the process directory, not the
			# PowerShell location.
			$full = (Resolve-Path -LiteralPath $path -ErrorAction Stop).ProviderPath
			$content = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($full))
			return $content.IndexOf($text, [System.StringComparison]::Ordinal) -ge 0
		}
		catch {
			return $false
		}
	}

	# Why $path must not be run, or nothing when it is a development build.
	static [string] BinaryProblem([string]$path, [string]$marker) {
		if ([DevIdentity]::FileContains($path, $marker)) { return $null }
		return "$path is not a development build (no '$marker' in it), so it would use an installed Arcane Uplink's settings and endpoint. Build one first: $([DevIdentity]::BuildCommand)"
	}

	# The development ones among processes already fetched by the caller.
	static [object[]] DevProcesses([object[]]$processes, [string]$marker) {
		return @($processes | Where-Object { $_ -and $_.Path -and [DevIdentity]::FileContains($_.Path, $marker) })
	}

	static [object[]] RunningUi() {
		return [DevIdentity]::DevProcesses(@(Get-Process -Name "uplink-ui" -ErrorAction SilentlyContinue), [DevIdentity]::AppId)
	}

	static [object[]] RunningAgents() {
		return [DevIdentity]::DevProcesses(@(Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue), [DevIdentity]::AgentMarker)
	}

	# Throws for the installed service's pipe, under any spelling of its path.
	static [void] RequireNotInstalled([string]$endpoint) {
		$leaf = ($endpoint -split "[\\/]")[-1]
		if ($leaf -ieq ([DevIdentity]::InstalledPipeName -split "\\")[-1]) {
			throw "endpoint $endpoint belongs to the installed Arcane Uplink service; scripts never connect to it - clear ARCANE_UPLINK_ENDPOINT"
		}
	}

	# The endpoint a development UI started from this shell connects to.
	static [string] Endpoint() {
		$requested = [Environment]::GetEnvironmentVariable("ARCANE_UPLINK_ENDPOINT")
		if (-not $requested) { return [DevIdentity]::PipeName }
		[DevIdentity]::RequireNotInstalled($requested)
		return $requested
	}

	static [string] ScratchEndpoint([string]$purpose) {
		return "\\.\pipe\arcane-uplink-$purpose-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
	}

	# Lists the pipe names instead of connecting, which would take one of the
	# server's connections.
	static [bool] IsListening([string]$endpoint) {
		$leaf = ($endpoint -split "[\\/]")[-1]
		return @([System.IO.Directory]::GetFiles("\\.\pipe\")) -contains "\\.\pipe\$leaf"
	}
}
