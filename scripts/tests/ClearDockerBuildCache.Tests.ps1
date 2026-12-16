<#
.SYNOPSIS
	Pester spec for [DockerCache] (scripts/Clear-DockerBuildCache.ps1): argument
	building, size formatting and the volume filter with docker mocked.
#>

$scriptPath = Join-Path (Split-Path -Parent $PSScriptRoot) "Clear-DockerBuildCache.ps1"
$content = Get-Content -Path $scriptPath -Raw
$match = [regex]::Match($content, "(?s)#region Classes\r?\n(.*?)#endregion Classes")
if (-not $match.Success) {
	throw "no '#region Classes' block found in $scriptPath"
}
Invoke-Expression $match.Groups[1].Value

Describe "DockerCache.TaskArguments" {
	It "runs the script with -Compact and the vhdx path" {
		$result = [DockerCache]::TaskArguments("C:\r\s.ps1", "D:\d.vhdx")
		$result | Should Match "-File `"C:\\r\\s.ps1`" -Compact -VhdxPath `"D:\\d.vhdx`""
	}
}

Describe "DockerCache.FormatSize" {
	It "formats bytes as GB" {
		[DockerCache]::FormatSize(3GB) | Should Be ("{0:N1} GB" -f 3)
	}
}

Describe "DockerCache.ExistingVolumes" {
	It "keeps only volumes docker lists" {
		function docker { $global:LASTEXITCODE = 0; "keep-me"; "transitus-x" }
		$result = [DockerCache]::ExistingVolumes(@("keep-me", "absent"))
		$result.Count | Should Be 1
		$result[0] | Should Be "keep-me"
	}
}

Describe "DockerCache.AssertDockerRunning" {
	It "throws a clear message when docker info fails" {
		function docker { $global:LASTEXITCODE = 1 }
		{ [DockerCache]::AssertDockerRunning() } | Should Throw "Docker is not running"
	}
}
