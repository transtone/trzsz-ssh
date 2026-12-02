$env:TSSH_LANG = 'en'
Write-Output "TSSH_LANG=en  -> $(& '.\target\debug\examples\lang_probe.exe')"
$env:TSSH_LANG = 'zh'
Write-Output "TSSH_LANG=zh  -> $(& '.\target\debug\examples\lang_probe.exe')"
Remove-Item Env:TSSH_LANG
$env:LANG = 'en_US.UTF-8'
Write-Output "LANG=en_US    -> $(& '.\target\debug\examples\lang_probe.exe')"
$env:LANG = 'zh_TW.UTF-8'
Write-Output "LANG=zh_TW    -> $(& '.\target\debug\examples\lang_probe.exe')"
Remove-Item Env:LANG
Write-Output "no locale     -> $(& '.\target\debug\examples\lang_probe.exe')"
