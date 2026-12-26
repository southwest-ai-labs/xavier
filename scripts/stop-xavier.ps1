# scripts/stop-xavier.ps1
# Script para detener el servidor Xavier gracefully

Write-Host "Buscando procesos xavier.exe..." -ForegroundColor Cyan

$procs = Get-Process xavier -ErrorAction SilentlyContinue

if ($procs) {
    Write-Host "Enviando senal de apagado graceful a $($procs.Count) proceso(s) de Xavier..."
    foreach ($p in $procs) {
        $p.CloseMainWindow() | Out-Null
    }
    # Wait up to 5 seconds for graceful WAL checkpoint & shutdown
    $timeout = [DateTime]::UtcNow.AddSeconds(5)
    while ([DateTime]::UtcNow -lt $timeout) {
        $running = Get-Process xavier -ErrorAction SilentlyContinue
        if (-not $running) { break }
        Start-Sleep -Milliseconds 500
    }
    $remaining = Get-Process xavier -ErrorAction SilentlyContinue
    if ($remaining) {
        Write-Host "Forzando cierre de procesos remanentes..." -ForegroundColor Yellow
        $remaining | Stop-Process -Force
    }
    Write-Host "Xavier se ha detenido." -ForegroundColor Green
} else {
    Write-Host "No se encontraron procesos de Xavier en ejecucion." -ForegroundColor Yellow
}
