param([int]$Seconds = 45)
$root = 'C:\Users\dev\Documents\code\trzsz-ssh\rust'
$exe = Join-Path $root 'target\debug\tssh.exe'

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $exe
$psi.Arguments = '-t -o EscapeChar=~ rocky-dev'
$psi.WorkingDirectory = $root
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$p = [System.Diagnostics.Process]::Start($psi)
$stdin = $p.StandardInput
$stdin.AutoFlush = $true

# Plain bytes, so no BOM sneaks in.
function Send([string]$text) {
    $bytes = [System.Text.Encoding]::ASCII.GetBytes($text)
    $p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $p.StandardInput.BaseStream.Flush()
}

Start-Sleep -Seconds 5
Send "`r"
Start-Sleep -Milliseconds 700
Send "~"
Start-Sleep -Seconds 2
Send "q"
Start-Sleep -Seconds 1
Send "echo CONSOLE_OK`r"
Start-Sleep -Seconds 3
Send "`r"
Start-Sleep -Milliseconds 700
Send "~"
Start-Sleep -Seconds 2
Send "."

$deadline = (Get-Date).AddSeconds($Seconds)
while (-not $p.HasExited -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
if (-not $p.HasExited) { $p.Kill(); Write-Output 'KILLED' }
$stdoutText = $p.StandardOutput.ReadToEnd()
$stderrText = $p.StandardError.ReadToEnd()
Write-Output ("exit {0}; stdout {1} chars; stderr {2} chars" -f $p.ExitCode, $stdoutText.Length, $stderrText.Length)
Write-Output ('console menu seen: ' + $stderrText.Contains('tssh console'))
Write-Output ('CONSOLE_OK seen: ' + $stdoutText.Contains('CONSOLE_OK'))
Write-Output ('disconnect message seen: ' + $stdoutText.Contains('disconnected from the console'))
Write-Output '--- stderr:'
Write-Output $stderrText
