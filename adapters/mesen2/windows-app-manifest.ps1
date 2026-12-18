# Pinned Mesen uses this manifest for its Windows apphost. Lua uses narrow
# environment and file APIs, while emucap sends UTF-8 paths to the host.
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = "Stop"

$Original = [IO.File]::ReadAllText($Path)
$Settings = @'
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    </windowsSettings>
  </application>
'@
$Newline = if ($Original.Contains("`r`n")) { "`r`n" } else { "`n" }
$Settings = ($Settings -split "\r?\n") -join $Newline
$Updated = $Original.Replace('</assembly>', $Settings + $Newline + $Newline + '</assembly>')
$Document = [xml]$Updated
$Namespaces = [Xml.XmlNamespaceManager]::new($Document.NameTable)
$Namespaces.AddNamespace('asm', 'urn:schemas-microsoft-com:asm.v1')
$Namespaces.AddNamespace('app', 'urn:schemas-microsoft-com:asm.v3')
$Namespaces.AddNamespace('settings', 'http://schemas.microsoft.com/SMI/2019/WindowsSettings')
$Pages = $Document.SelectNodes('/asm:assembly/app:application/app:windowsSettings/settings:activeCodePage', $Namespaces)
if ($Original -eq $Updated -or $Pages.Count -ne 1 -or $Pages[0].InnerText -cne 'UTF-8') {
    throw 'Unexpected Mesen application manifest'
}
[IO.File]::WriteAllText($Path, $Updated, [Text.UTF8Encoding]::new($true))
