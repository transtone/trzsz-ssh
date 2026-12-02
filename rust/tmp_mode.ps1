param([int]$Seconds = 90)
$root = 'C:\Users\dev\Documents\code\trzsz-ssh\rust'
$exe = Join-Path $root 'target\debug\tssh.exe'
$payload = Join-Path $root 'probe_payload.txt'
Set-Content -Path $payload -Value 'zellij after-transfer probe' -NoNewline
$out = Join-Path $env:TEMP 'mz_out.txt'
$err = Join-Path $env:TEMP 'mz_err.txt'
$env:TRZSZ_DEBUG = '1'

$p = Start-Process -FilePath $exe -ArgumentList @('-t', 'rocky-dev', '--upload-file', $payload, 'zellij attach --create zmode') `
    -WorkingDirectory $root -RedirectStandardOutput $out -RedirectStandardError $err -NoNewWindow -PassThru
Start-Sleep -Seconds 8

function Act([string]$cmd) { & $exe -T rocky-dev $cmd *>&1 | Out-Null }

# Transfer inside a zellij pane.
Act "cd /tmp && zellij --session zmode action new-pane -- sh -c 'cd /tmp && trz; sleep 30'"
Start-Sleep -Seconds 20

# After the transfer: type a command into the original pane (focus returns there).
Act "zellij --session zmode action write-chars 'echo AFTER_TRANSFER_OK'"
Act "zellij --session zmode action write 13"
Start-Sleep -Seconds 3
Act "zellij --session zmode action dump-screen --path /tmp/d1.txt"
Act "grep -c AFTER_TRANSFER_OK /tmp/d1.txt"

# Backspace (127) then Ctrl-C (3) — do they still behave like keys?
Act "zellij --session zmode action write-chars 'echo BS_'"
Act "zellij --session zmode action write 127"
Act "zellij --session zmode action write-chars 'X'"
Act "zellij --session zmode action write 13"
Start-Sleep -Seconds 3
Act "zellij --session zmode action dump-screen --path /tmp/d2.txt"
Write-Output '=== pane after typing echo BS_<backspace>X:'
Act "tail -6 /tmp/d2.txt"

$deadline = (Get-Date).AddSeconds($Seconds)
while (-not $p.HasExited -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300 }
if (-not $p.HasExited) { $p.Kill() }
Act "zellij delete-session zmode --force >/dev/null 2>&1; rm -f /tmp/d1.txt /tmp/d2.txt /tmp/probe_payload.txt*; echo cleaned"
Write-Output '=== client trace (transfer + input bytes):'
Get-Content $err -ErrorAction SilentlyContinue | Select-String -Pattern 'tunnel to|client: |worker done|pty-write' | Select-Object -Last 12
