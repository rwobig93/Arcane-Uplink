<#
.SYNOPSIS
	Shared helpers for the GitLab CI `windows` runner scripts (Windows
	PowerShell 5.1, shell executor).

.DESCRIPTION
	Dot-source it: `. (Join-Path $PSScriptRoot "CiCommon.ps1")`.

	Windows PowerShell 5.1 does not stop on a failing native command: a
	non-zero exit code only sets $LASTEXITCODE. Every native call in the CI
	scripts therefore goes through [CiNative] (or the Invoke-CiNative /
	Get-CiNativeOutput wrappers the other scripts' classes use - a class body
	cannot reference a class from a dot-sourced file at parse time, a
	function it can). YAML `script:` lines use Invoke-CiStep, which exits the
	job session on failure instead of throwing.

	[CiNative] also sets $ErrorActionPreference to Continue around the call:
	under Stop, 5.1 turns redirected native stderr (cargo's progress output)
	into terminating NativeCommandError records.

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/CiCommon.ps1 (item 11-3)
#>
[CmdletBinding()]
param()

#region Classes

class CiLogger {
	static [void] Log([string]$Message) {
		Write-Host "== $Message" -ForegroundColor Cyan
	}

	static [void] LogDisplay([string]$Message, [string]$Color) {
		Write-Host $Message -ForegroundColor $Color
	}

	static [void] LogSuccess([string]$Message) {
		Write-Host "== $Message" -ForegroundColor Green
	}

	static [void] LogFailure([string]$Message) {
		Write-Host "ERROR: $Message" -ForegroundColor Red
	}
}

class CiNative {
	# Runs a native command with inherited stderr; stdout is forwarded to the
	# host (class methods discard un-returned pipeline output). Throws on a
	# non-zero exit code.
	static [void] Run([string]$FilePath, [string[]]$Arguments) {
		$ErrorActionPreference = "Continue"
		[CiLogger]::LogDisplay("+ $FilePath $($Arguments -join ' ')", "DarkGray")
		& $FilePath @Arguments | Out-Host
		$code = $global:LASTEXITCODE
		if ($code -ne 0) {
			throw "'$FilePath $($Arguments -join ' ')' exited with $code"
		}
	}

	# Runs a native command and returns its trimmed stdout. Throws on a
	# non-zero exit code.
	static [string] Capture([string]$FilePath, [string[]]$Arguments) {
		$ErrorActionPreference = "Continue"
		$output = & $FilePath @Arguments
		$code = $global:LASTEXITCODE
		if ($code -ne 0) {
			throw "'$FilePath $($Arguments -join ' ')' exited with $code"
		}
		return (($output | ForEach-Object { "$_" }) -join "`n").Trim()
	}

	# Like Capture, but returns $null instead of throwing (probes whose
	# failure the caller reports itself). stderr is suppressed.
	static [string] TryCapture([string]$FilePath, [string[]]$Arguments) {
		$ErrorActionPreference = "Continue"
		try {
			$output = & $FilePath @Arguments 2>$null
			if ($global:LASTEXITCODE -ne 0) {
				return $null
			}
			return (($output | ForEach-Object { "$_" }) -join "`n").Trim()
		}
		catch {
			return $null
		}
	}
}

#endregion

#region Functions

# The native-call wrappers are deliberately NOT advanced functions:
# [CmdletBinding()] would bind native flags such as -D or -v to the common
# parameters -Debug / -Verbose instead of passing them through.

function global:Invoke-CiNative {
	if ($args.Count -lt 1) {
		throw "Invoke-CiNative: usage: Invoke-CiNative <exe> [args...]"
	}
	[CiNative]::Run([string]$args[0], [string[]]@($args | Select-Object -Skip 1))
}

# For YAML `script:` lines: runs the native command and ends the whole job
# session (exit code of the command, or 1) on failure, so the runner never
# continues past a failed step whatever its per-line error handling is.
function global:Invoke-CiStep {
	if ($args.Count -lt 1) {
		Write-Host "ERROR: Invoke-CiStep: usage: Invoke-CiStep <exe> [args...]" -ForegroundColor Red
		exit 1
	}
	try {
		[CiNative]::Run([string]$args[0], [string[]]@($args | Select-Object -Skip 1))
	}
	catch {
		Write-Host "ERROR: $($PSItem.ToString())" -ForegroundColor Red
		$code = $global:LASTEXITCODE
		if (-not $code) {
			$code = 1
		}
		exit $code
	}
}

function global:Get-CiNativeOutput {
	if ($args.Count -lt 1) {
		throw "Get-CiNativeOutput: usage: Get-CiNativeOutput <exe> [args...]"
	}
	return [CiNative]::Capture([string]$args[0], [string[]]@($args | Select-Object -Skip 1))
}

function global:Get-CiNativeOutputOrNull {
	if ($args.Count -lt 1) {
		throw "Get-CiNativeOutputOrNull: usage: Get-CiNativeOutputOrNull <exe> [args...]"
	}
	return [CiNative]::TryCapture([string]$args[0], [string[]]@($args | Select-Object -Skip 1))
}

function global:Write-CiLog {
	[CmdletBinding()]
	param(
		[Parameter(Mandatory = $true, Position = 0)]
		[ValidateNotNullOrEmpty()]
		[string]$Message,

		[Parameter(Mandatory = $false)]
		[ValidateSet("Status", "Success", "Failure", "Debug")]
		[string]$Level = "Status"
	)
	switch ($Level) {
		"Success" { [CiLogger]::LogSuccess($Message) }
		"Failure" { [CiLogger]::LogFailure($Message) }
		"Debug" { [CiLogger]::LogDisplay($Message, "DarkGray") }
		default { [CiLogger]::Log($Message) }
	}
}

#endregion
