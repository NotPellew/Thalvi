# Sets the clipboard to HTML and text, or reads both back. Windows PowerShell 5.1 runs -STA, which the clipboard needs.
param(
  [Parameter(Mandatory)][ValidateSet('Set', 'Read')][string]$Mode,
  [string]$Text = '',
  [string]$Html = ''
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$OutputEncoding = [Console]::OutputEncoding
Add-Type -AssemblyName System.Windows.Forms

try {
  if ($Mode -eq 'Set') {
    $data = New-Object System.Windows.Forms.DataObject
    $data.SetData([System.Windows.Forms.DataFormats]::Html, $Html)
    $data.SetData([System.Windows.Forms.DataFormats]::UnicodeText, $Text)
    [System.Windows.Forms.Clipboard]::SetDataObject($data, $true, 10, 100)
  }
  $held = [System.Windows.Forms.Clipboard]::GetDataObject()
  [pscustomobject]@{
    ok = $true
    text = [string]$held.GetData([System.Windows.Forms.DataFormats]::UnicodeText)
    html = [string]$held.GetData([System.Windows.Forms.DataFormats]::Html)
    formats = @($held.GetFormats())
    error = ''
  } | ConvertTo-Json -Compress
} catch {
  [pscustomobject]@{ ok = $false; text = ''; html = ''; formats = @(); error = $_.Exception.Message } |
    ConvertTo-Json -Compress
}
