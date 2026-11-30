# scripts/launch-desktop-app.ps1
# Crea el acceso directo de escritorio y abre la ventana nativa de Xavier Brain 2

$desktop = [System.Environment]::GetFolderPath([System.Environment+SpecialFolder]::Desktop)
$shortcutPath = Join-Path $desktop "Xavier Brain 2.lnk"

$iconPath = Join-Path $env:LOCALAPPDATA "Programs\Xavier\SouthWest AI Labs\Xavier\panel-ui\favicon.ico"
$token = if ($env:XAVIER_TOKEN) { $env:XAVIER_TOKEN } else { "" }
$appUrl = if ($token) { "http://127.0.0.1:5173/#/session?token=$token" } else { "http://127.0.0.1:5173/#/session" }

# Buscar el ejecutable de Edge o Brave
$browserPath = ""
if (Test-Path "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe") {
    $browserPath = "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
} elseif (Test-Path "C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe") {
    $browserPath = "C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe"
}

if ($browserPath -ne "") {
    $wscript = New-Object -ComObject WScript.Shell
    $shortcut = $wscript.CreateShortcut($shortcutPath)
    $shortcut.TargetPath = $browserPath
    $shortcut.Arguments = "--new-window --app=`"$appUrl`""
    if (Test-Path $iconPath) {
        $shortcut.IconLocation = "$iconPath, 0"
    }
    $shortcut.Description = "Xavier Brain 2 - Cognitive Memory Engine"
    $shortcut.Save()
    Write-Host "[OK] Acceso directo creado en: $shortcutPath" -ForegroundColor Green

    # Lanzar la ventana en primer plano
    Write-Host "Lanzando ventana de aplicación dedicada..." -ForegroundColor Cyan
    Start-Process $browserPath -ArgumentList "--new-window", "--app=`"$appUrl`""
    Write-Host "[OK] Ventana lanzada exitosamente." -ForegroundColor Green
} else {
    Write-Warning "No se encontró msedge.exe ni brave.exe"
}
