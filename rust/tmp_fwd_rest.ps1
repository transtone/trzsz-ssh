param([int]$Seconds = 30)
$root = 'C:\Users\dev\Documents\code\trzsz-ssh\rust'
$exe = Join-Path $root 'target\debug\tssh.exe'

function Socks5Banner([int]$proxyPort) {
    $client = New-Object System.Net.Sockets.TcpClient
    $client.Connect('127.0.0.1', $proxyPort)
    $stream = $client.GetStream()
    $stream.ReadTimeout = 6000
    # greeting: version 5, one method, no auth
    $stream.Write([byte[]]@(5, 1, 0), 0, 3)
    $reply = New-Object byte[] 2
    $null = $stream.Read($reply, 0, 2)
    if ($reply[0] -ne 5 -or $reply[1] -ne 0) { $client.Close(); return "bad greeting $($reply -join ',')" }
    # CONNECT 127.0.0.1:22
    $stream.Write([byte[]]@(5, 1, 0, 1, 127, 0, 0, 1, 0, 22), 0, 10)
    $reply = New-Object byte[] 10
    $null = $stream.Read($reply, 0, 10)
    if ($reply[1] -ne 0) { $client.Close(); return "connect failed code $($reply[1])" }
    $buffer = New-Object byte[] 128
    $read = $stream.Read($buffer, 0, 128)
    $text = [System.Text.Encoding]::ASCII.GetString($buffer, 0, $read).Trim()
    $client.Close()
    return $text
}

$out = Join-Path $env:TEMP 'fwd_d_out.txt'
$err = Join-Path $env:TEMP 'fwd_d_err.txt'
$p = Start-Process -FilePath $exe -ArgumentList @('-N', '-D', '11080', 'rocky-dev') `
    -WorkingDirectory $root -RedirectStandardOutput $out -RedirectStandardError $err -NoNewWindow -PassThru
Start-Sleep -Seconds 6
Write-Output '=== -D (socks5): banner through the proxy:'
try { Write-Output "banner: $(Socks5Banner 11080)" } catch { Write-Output "FAILED: $($_.Exception.Message)" }
if (-not $p.HasExited) { $p.Kill() }
Start-Sleep -Milliseconds 400
Get-Content $err -ErrorAction SilentlyContinue | Select-Object -Last 4

# -R: a local listener that answers PONG, reached from the server side.
$listenerJob = Start-Job -ScriptBlock {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 19999)
    $listener.Start()
    $client = $listener.AcceptTcpClient()
    $stream = $client.GetStream()
    $buffer = New-Object byte[] 64
    $read = $stream.Read($buffer, 0, 64)
    $stream.Write([System.Text.Encoding]::ASCII.GetBytes("PONG"), 0, 4)
    $stream.Flush()
    $client.Close()
    $listener.Stop()
    "received: $([System.Text.Encoding]::ASCII.GetString($buffer, 0, $read))"
}
Start-Sleep -Seconds 1

$outR = Join-Path $env:TEMP 'fwd_r_out.txt'
$errR = Join-Path $env:TEMP 'fwd_r_err.txt'
$pr = Start-Process -FilePath $exe -ArgumentList @('-N', '-R', '19998:127.0.0.1:19999', 'rocky-dev') `
    -WorkingDirectory $root -RedirectStandardOutput $outR -RedirectStandardError $errR -NoNewWindow -PassThru
Start-Sleep -Seconds 6
Write-Output '=== -R: server-side connect to our local listener:'
& $exe -T rocky-dev "exec 3<>/dev/tcp/127.0.0.1/19998 && printf 'PING' >&3 && head -c 4 <&3" 2>&1 | Select-Object -Last 3
Start-Sleep -Seconds 2
Write-Output "listener saw: $(Receive-Job $listenerJob)"
Remove-Job $listenerJob -Force
if (-not $pr.HasExited) { $pr.Kill() }
Start-Sleep -Milliseconds 400
Write-Output '=== -R client stderr:'
Get-Content $errR -ErrorAction SilentlyContinue | Select-Object -Last 4
