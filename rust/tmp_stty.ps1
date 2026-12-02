param([int]$Seconds = 80)
$root = 'C:\Users\dev\Documents\code\trzsz-ssh\rust'
$exe = Join-Path $root 'target\debug\tssh.exe'
$payload = Join-Path $root 'probe_payload.txt'
Set-Content -Path $payload -Value 'stty probe' -NoNewline
$out = Join-Path $env:TEMP 'zp_out.txt'
$err = Join-Path $env:TEMP 'zp_err.txt'

$p = Start-Process -FilePath $exe -ArgumentList @('-t', 'rocky-dev', '--upload-file', $payload, 'zellij attach --create zpty') `
    -WorkingDirectory $root -RedirectStandardOutput $out -RedirectStandardError $err -NoNewWindow -PassThru
Start-Sleep -Seconds 8

# Same pane: termios before, a real transfer, termios after.
& $exe -T rocky-dev "zellij --session zpty action new-pane -- sh -c 'cd /tmp && stty -a > /tmp/before.txt; trz; sleep 3; stty -a > /tmp/after.txt; sleep 30'" *>&1 | Out-Null
Start-Sleep -Seconds 22

Write-Output '=== termios diff (empty = unchanged):'
& $exe -T rocky-dev "diff /tmp/before.txt /tmp/after.txt && echo 'SAME'; grep -o 'erase = [^;]*' /tmp/after.txt | head -1" 2>&1 | Select-Object -First 8

if (-not $p.HasExited) { $p.Kill(); $p.WaitForExit(3000) | Out-Null }
Start-Sleep -Milliseconds 500
& $exe -T rocky-dev "zellij delete-session zpty --force >/dev/null 2>&1; rm -f /tmp/before.txt /tmp/after.txt /tmp/probe_payload.txt*; echo cleaned" 2>&1 | Select-Object -Last 1
