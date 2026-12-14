<#
.SYNOPSIS
	Regenerates the incident-report documentation images (HTML dark and light,
	PDF page 1) from fixed fictional data, without the GUI.

.DESCRIPTION
	Runs the `render_demo_report` example of uplink-core, which writes
	report-<theme>.html and report-<theme>.pdf for a Contoso route-change
	incident, then rasterises the output:
	  - report-html-dark.png / report-html-light.png: the HTML reports in
	    headless Microsoft Edge at a fixed window size
	  - report-pdf-page1.png: page 1 of the light PDF, rendered with the
	    Windows.Data.Pdf API that ships with Windows (no extra tools)
	The PNGs are optimised with oxipng when it is on the PATH. Requires Windows
	PowerShell 5.1 (the WinRT PDF projection is not available in PowerShell 7).

.PARAMETER OutputDirectory
	Image folder, relative to the repository root. Default docs/user/images.

.PARAMETER WorkDirectory
	Scratch folder for the rendered HTML/PDF, relative to the repository root.
	Default target/demo-report.

.PARAMETER Width
	HTML window width in pixels. Default 1100.

.PARAMETER Height
	HTML window height in pixels. Default 1300.

.PARAMETER PdfWidth
	Rendered width of the PDF page in pixels. Default 1240.

.PARAMETER SkipRender
	Reuse the files already in WorkDirectory instead of running cargo.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/docs/Export-ReportImages.ps1

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/docs/Export-ReportImages.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$OutputDirectory = "docs/user/images",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$WorkDirectory = "target/demo-report",

	[Parameter(Mandatory = $false)]
	[ValidateRange(400, 4000)]
	[int]$Width = 1100,

	[Parameter(Mandatory = $false)]
	[ValidateRange(400, 6000)]
	[int]$Height = 1300,

	[Parameter(Mandatory = $false)]
	[ValidateRange(400, 4000)]
	[int]$PdfWidth = 1240,

	[Parameter(Mandatory = $false)]
	[switch]$SkipRender
)

#region Classes
class Logger {
	static [void] Log([string]$message, [string]$color) {
		Write-Host $message -ForegroundColor $color
	}
}

class ReportImageExporter {
	[string]$Root
	[string]$Output
	[string]$Work
	[int]$Width
	[int]$Height
	[int]$PdfWidth

	ReportImageExporter([string]$root, [string]$output, [string]$work, [int]$width, [int]$height, [int]$pdfWidth) {
		$this.Root = [System.IO.Path]::GetFullPath($root)
		$this.Output = [System.IO.Path]::GetFullPath((Join-Path $this.Root $output))
		$this.Work = [System.IO.Path]::GetFullPath((Join-Path $this.Root $work))
		$this.Width = $width
		$this.Height = $height
		$this.PdfWidth = $pdfWidth
	}

	[void] Render() {
		Push-Location $this.Root
		try {
			& cargo run -q -p uplink-core --example render_demo_report -- --out $this.Work --theme both
			if ($LASTEXITCODE -ne 0) {
				throw "render_demo_report failed with exit code $LASTEXITCODE"
			}
		}
		finally {
			Pop-Location
		}
	}

	[string] FindEdge() {
		foreach ($base in @(${env:ProgramFiles(x86)}, $env:ProgramFiles)) {
			$candidate = Join-Path $base "Microsoft\Edge\Application\msedge.exe"
			if (Test-Path -LiteralPath $candidate) {
				return $candidate
			}
		}
		throw "Microsoft Edge was not found"
	}

	[void] HtmlToPng([string]$edge, [string]$html, [string]$png) {
		$profile = Join-Path $this.Work "edge-profile"
		$uri = ([System.Uri](Resolve-Path -LiteralPath $html).Path).AbsoluteUri
		if (Test-Path -LiteralPath $png) {
			Remove-Item -LiteralPath $png -Force
		}
		$arguments = @(
			"--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run",
			"--user-data-dir=`"$profile`"", "--window-size=$($this.Width),$($this.Height)",
			"--screenshot=`"$png`"", $uri
		)
		$process = Start-Process -FilePath $edge -ArgumentList $arguments -PassThru -Wait -WindowStyle Hidden
		if ($process.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $png)) {
			throw "Edge did not produce $png (exit code $($process.ExitCode))"
		}
	}

	# The WinRT types only resolve at run time, so the rendering lives in a
	# script block compiled on demand instead of in the class body.
	[void] PdfPageToPng([string]$pdf, [string]$png) {
		$code = @'
param($Pdf, $Png, $Width)
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Data.Pdf.PdfDocument, Windows.Data.Pdf, ContentType = WindowsRuntime]
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
$null = [Windows.Storage.Streams.InMemoryRandomAccessStream, Windows.Storage.Streams, ContentType = WindowsRuntime]
$methods = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq "AsTask" -and $_.GetParameters().Count -eq 1 }
$asOperation = $methods | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' } | Select-Object -First 1
$asAction = $methods | Where-Object { $_.GetParameters()[0].ParameterType.Name -eq "IAsyncAction" } | Select-Object -First 1
function Wait-Operation($operation, [type]$resultType) {
	$task = $asOperation.MakeGenericMethod($resultType).Invoke($null, @($operation))
	$task.Wait(-1) | Out-Null
	return $task.Result
}
$file = Wait-Operation ([Windows.Storage.StorageFile]::GetFileFromPathAsync($Pdf)) ([Windows.Storage.StorageFile])
$document = Wait-Operation ([Windows.Data.Pdf.PdfDocument]::LoadFromFileAsync($file)) ([Windows.Data.Pdf.PdfDocument])
$page = $document.GetPage(0)
$stream = New-Object Windows.Storage.Streams.InMemoryRandomAccessStream
$options = New-Object Windows.Data.Pdf.PdfPageRenderOptions
$options.DestinationWidth = [uint32]$Width
$task = $asAction.Invoke($null, @($page.RenderToStreamAsync($stream, $options)))
$task.Wait(-1) | Out-Null
$null = $stream.Seek(0)
$reader = [System.IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($stream)
$target = [System.IO.File]::Create($Png)
try {
	$reader.CopyTo($target)
}
finally {
	$target.Close()
	$reader.Close()
	$page.Dispose()
}
'@
		& ([scriptblock]::Create($code)) $pdf $png $this.PdfWidth
	}

	[void] Optimise([string]$png) {
		$oxipng = Get-Command oxipng -ErrorAction SilentlyContinue
		if ($oxipng) {
			& $oxipng.Source -q --strip safe -o 4 $png
		}
	}

	[string[]] Export() {
		New-Item -ItemType Directory -Force -Path $this.Output | Out-Null
		$edge = $this.FindEdge()
		$written = New-Object "System.Collections.Generic.List[string]"
		foreach ($theme in @("dark", "light")) {
			$png = Join-Path $this.Output "report-html-$theme.png"
			$this.HtmlToPng($edge, (Join-Path $this.Work "report-$theme.html"), $png)
			$written.Add($png)
		}
		$pdfPng = Join-Path $this.Output "report-pdf-page1.png"
		$this.PdfPageToPng((Join-Path $this.Work "report-light.pdf"), $pdfPng)
		$written.Add($pdfPng)
		foreach ($png in $written) {
			$this.Optimise($png)
		}
		return $written.ToArray()
	}
}
#endregion

#region Script Execution
try {
	$root = Join-Path (Split-Path -Parent $PSCommandPath) "..\.."
	$exporter = [ReportImageExporter]::new($root, $OutputDirectory, $WorkDirectory, $Width, $Height, $PdfWidth)
	if (-not $SkipRender) {
		[Logger]::Log("Rendering the demo report", "Cyan")
		$exporter.Render()
	}
	foreach ($png in $exporter.Export()) {
		[Logger]::Log("Wrote $png ($((Get-Item -LiteralPath $png).Length) bytes)", "Green")
	}
	$global:LASTEXITCODE = 0
}
catch {
	[Logger]::Log("FAILURE: $($PSItem.ToString())", "Red")
	$global:LASTEXITCODE = 1
}
exit $LASTEXITCODE
#endregion
