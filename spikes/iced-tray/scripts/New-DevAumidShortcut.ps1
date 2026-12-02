<#
.SYNOPSIS
Creates (or removes) a Start Menu shortcut carrying an AppUserModelID so toasts can use an app-specific identity.

.DESCRIPTION
Windows only shows toasts for an AUMID that has a Start Menu shortcut with System.AppUserModel.ID set.
Run the spike with the ICED_TRAY_AUMID environment variable set to the same id.

.PARAMETER Aumid
The AppUserModelID to register.

.PARAMETER Target
Executable the shortcut points at.

.PARAMETER Remove
Delete the shortcut instead of creating it.

.EXAMPLE
.\scripts\New-DevAumidShortcut.ps1 (run from the spike root after building)

.NOTES
Author: Arcane Uplink
Source: spikes/iced-tray
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Aumid = "ArcaneUplink.Dev.IcedTraySpike",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Target = "target\debug\tray_spike.exe",

	[Parameter(Mandatory = $false)]
	[switch]$Remove
)

#region Classes
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class ShortcutWriter {
	[ComImport, Guid("00021401-0000-0000-C000-000000000046")]
	class CShellLink { }

	[ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("000214F9-0000-0000-C000-000000000046")]
	interface IShellLinkW {
		void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder f, int c, IntPtr d, uint fl);
		void GetIDList(out IntPtr p);
		void SetIDList(IntPtr p);
		void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder n, int c);
		void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string n);
		void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder d, int c);
		void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string d);
		void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder a, int c);
		void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string a);
		void GetHotkey(out short h);
		void SetHotkey(short h);
		void GetShowCmd(out int s);
		void SetShowCmd(int s);
		void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] System.Text.StringBuilder i, int c, out int n);
		void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string i, int n);
		void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string r, uint d);
		void Resolve(IntPtr h, uint f);
		void SetPath([MarshalAs(UnmanagedType.LPWStr)] string p);
	}

	[StructLayout(LayoutKind.Sequential, Pack = 4)]
	struct PropertyKey { public Guid FormatId; public uint PropertyId; }

	[StructLayout(LayoutKind.Explicit)]
	struct PropVariant {
		[FieldOffset(0)] public ushort Type;
		[FieldOffset(8)] public IntPtr Pointer;
	}

	[ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99")]
	interface IPropertyStore {
		void GetCount(out uint c);
		void GetAt(uint i, out PropertyKey k);
		void GetValue(ref PropertyKey k, out PropVariant v);
		void SetValue(ref PropertyKey k, ref PropVariant v);
		void Commit();
	}

	[ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("0000010B-0000-0000-C000-000000000046")]
	interface IPersistFile {
		void GetClassID(out Guid g);
		[PreserveSig] int IsDirty();
		void Load([MarshalAs(UnmanagedType.LPWStr)] string f, uint m);
		void Save([MarshalAs(UnmanagedType.LPWStr)] string f, [MarshalAs(UnmanagedType.Bool)] bool r);
		void SaveCompleted([MarshalAs(UnmanagedType.LPWStr)] string f);
		void GetCurFile([MarshalAs(UnmanagedType.LPWStr)] out string f);
	}

	public static void Create(string shortcutPath, string target, string aumid) {
		var link = (IShellLinkW)new CShellLink();
		link.SetPath(target);
		link.SetWorkingDirectory(System.IO.Path.GetDirectoryName(target));
		var store = (IPropertyStore)link;
		var key = new PropertyKey { FormatId = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"), PropertyId = 5 };
		var value = new PropVariant { Type = 31, Pointer = Marshal.StringToCoTaskMemUni(aumid) };
		store.SetValue(ref key, ref value);
		store.Commit();
		((IPersistFile)link).Save(shortcutPath, true);
		Marshal.FreeCoTaskMem(value.Pointer);
	}
}
"@
#endregion

#region Script Execution
try {
	$shortcutPath = Join-Path ([Environment]::GetFolderPath("StartMenu")) "Programs\Iced Tray Spike.lnk"
	if ($Remove) {
		Remove-Item -LiteralPath $shortcutPath -ErrorAction SilentlyContinue
		Write-Host "Removed $shortcutPath" -ForegroundColor Green
		Exit
	}
	[ShortcutWriter]::Create($shortcutPath, (Resolve-Path -LiteralPath $Target).Path, $Aumid)
	Write-Host "Created $shortcutPath with AUMID $Aumid" -ForegroundColor Green
	Write-Host "Run the spike with: `$env:ICED_TRAY_AUMID = `"$Aumid`"" -ForegroundColor Cyan
}
catch {
	Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}
#endregion
