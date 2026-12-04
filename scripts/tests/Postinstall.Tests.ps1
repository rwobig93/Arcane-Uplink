<#
.SYNOPSIS
	Pester spec for the service recovery configuration in
	packaging/windows/scripts/postinstall.ps1. Static assertions on the script
	text - no services are touched.
#>

$scriptPath = Join-Path $PSScriptRoot "../../packaging/windows/scripts/postinstall.ps1"
$content = Get-Content -Path $scriptPath -Raw

Describe "postinstall.ps1 service recovery" {
	It "parses without errors" {
		$errors = $null
		[System.Management.Automation.Language.Parser]::ParseInput($content, [ref]$null, [ref]$errors) | Out-Null
		@($errors).Count | Should Be 0
	}

	It "restarts after 5 seconds, then 60 seconds twice" {
		$content | Should Match "sc\.exe failure \`$ServiceName reset= 86400 actions= restart/5000/restart/60000/restart/60000"
	}

	It "does not use a 60 second first restart delay" {
		$content | Should Not Match "actions= restart/60000"
	}

	It "sets the failure flag so a non-zero exit triggers recovery" {
		$content | Should Match "sc\.exe failureflag \`$ServiceName 1"
	}
}
