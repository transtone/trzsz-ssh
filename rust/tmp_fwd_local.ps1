param([int]$Seconds = 25)
$root = 'C:\Users\dev\Documents\code\trzsz-ssh\rust'
$exe = Join-Path $root 'target\debug\tssh.exe'
$out = Join-Path $env:TEMP 'fwd_out.txt'
$err = Join-Path $env:TEMP 'fwd_err.txt'

# -L 2222 -> rocky-dev's own sshd (127.0.0.1:22).
$p = Start-Process -FilePath $exe -ArgumentList @('-N', '-L', '2222:127.0.0.1:22', 'rocky-dev') `
    -WorkingDirectory $root -RedirectStandardOutput $out -RedirectStandardError $err -NoNewWindow -PassThru
Start-Sleep -Seconds 6

Write-Output '=== -L: banner through the forward:'
$client = New-Object System.Net.Sockets.TcpClient
try {
    $client.Connect('127.0.0.1', 2222)
    $stream = $client.GetStream()
    $stream.ReadTimeout = 5000
    $buffer = New-Object byte[] 128
    $read = $stream.Read($buffer, 0, 128)
    $text = [System.Text.Encoding]::ASCII.GetString($buffer, 0, $read).Trim()
    Write-Output "banner: $text"
} catch {
    Write-Output "FAILED: $($_.Exception.Message)"
} finally {
    $client.Close()
}

if (-not $p.HasExited) { $p.Kill() }
Start-Sleep -Milliseconds 500
Write-Output '=== client stderr:'
Get-Content $err -ErrorAction SilentlyContinue | Select-Object -Last 6
