# Puts the resources of a compiled .res file into a finished program: Blood's linker takes none.
param([Parameter(Mandatory)][string]$Program, [Parameter(Mandatory)][string]$Resources)
$ErrorActionPreference = 'Stop'

Add-Type -Namespace Blood -Name Update -MemberDefinition @'
[DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] public static extern IntPtr BeginUpdateResourceW(string file, bool delete);
[DllImport("kernel32", SetLastError = true)] public static extern bool UpdateResourceW(IntPtr update, IntPtr type, IntPtr name, ushort language, byte[] data, uint size);
[DllImport("kernel32", SetLastError = true)] public static extern bool EndUpdateResourceW(IntPtr update, bool discard);
'@

$bytes = [IO.File]::ReadAllBytes($Resources)
$update = [Blood.Update]::BeginUpdateResourceW((Resolve-Path $Program).Path, $false)
if ($update -eq [IntPtr]::Zero) { throw "$Program could not be opened: error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())" }
$at = 0
while ($at -lt $bytes.Length) {
    $size = [BitConverter]::ToUInt32($bytes, $at)
    $header = [BitConverter]::ToUInt32($bytes, $at + 4)
    # Types and names are numbers here, each marked by 0xFFFF; the empty entry every file starts with has type 0.
    $type = [BitConverter]::ToUInt16($bytes, $at + 10)
    $name = [BitConverter]::ToUInt16($bytes, $at + 14)
    $language = [BitConverter]::ToUInt16($bytes, $at + 22)
    if ($type -ne 0) {
        if ([BitConverter]::ToUInt16($bytes, $at + 8) -ne 0xFFFF -or [BitConverter]::ToUInt16($bytes, $at + 12) -ne 0xFFFF) { throw "$Resources holds a named resource" }
        $data = [byte[]]::new($size)
        [Array]::Copy($bytes, $at + $header, $data, 0, $size)
        if (-not [Blood.Update]::UpdateResourceW($update, [IntPtr][int]$type, [IntPtr][int]$name, $language, $data, $size)) { throw "resource $type/$name was refused" }
    }
    $at += ($header + $size + 3) -band -bnot 3
}
if (-not [Blood.Update]::EndUpdateResourceW($update, $false)) { throw "$Program could not be written: error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())" }
