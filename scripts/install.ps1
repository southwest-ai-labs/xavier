# Xavier - Windows Installer
# Ejecutar en PowerShell como Administrador o Usuario
[CmdletBinding()]
param(
    [switch]$DownloadLatest,
    [string]$Version,
    [string]$InstallDir = "$env:LOCALAPPDATA\Xavier",
    [switch]$Silent,
    [switch]$Quiet,
    [string]$LogPath,
    [switch]$StartService
)

$IsQuiet = $Silent -or $Quiet

function Write-Log([string]$msg, [string]$color = "White") {
    if (-not [string]::IsNullOrEmpty($LogPath)) {
        $timestamp = (Get-Date).ToString("yyyy-MM-dd HH:mm:ss")
        Add-Content -Path $LogPath -Value "[$timestamp] $msg" -ErrorAction SilentlyContinue
    }
    if (-not $IsQuiet) {
        Write-Host $msg -ForegroundColor $color
    }
}

# Write UTF-8 without BOM: a BOM glued to the first XAVIER_* key breaks parsers
# that read the file as literal KEY=VALUE lines.
function Write-EnvFile([string]$Path, [string]$Content) {
    $Encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $Encoding)
}

try {
    $ErrorActionPreference = "Stop"

    # Fuerza TLS 1.2 para compatibilidad con GitHub API en PowerShell 5.1 / 7+
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

    $XavierDir = $InstallDir
    $BinDir = "$XavierDir\bin"
    $BinPath = "$BinDir\xavier.exe"
    $DataDir = "$XavierDir\data"
    $ConfigDir = "$XavierDir\config"
    $PanelDestDir = "$XavierDir\panel-ui\build"

    $LocalExe = Join-Path $PSScriptRoot "target\release\xavier.exe"
    $LocalPanel = Join-Path $PSScriptRoot "panel-ui\build"
    # .env.example shipped inside the release ZIP, read while it is extracted.
    $BundleEnvExample = $null

    Write-Log "=== Xavier Windows Installer ===" "Cyan"

    # Ensure target directories exist
    Write-Log "Creando directorios..." "Yellow"
    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
    New-Item -ItemType Directory -Force -Path $ConfigDir | Out-Null

    $ShouldDownload = $DownloadLatest -or ($Version -ne "") -or (-not (Test-Path $LocalExe))

    if ($ShouldDownload) {
        Write-Log "Descargando release oficial desde GitHub..." "Yellow"

        $Headers = @{ "User-Agent" = "Xavier-Installer" }
        $ZipUrl = $null

        try {
            if ($Version) {
                $Tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
                $ApiUrl = "https://api.github.com/repos/southwest-ai-labs/xavier/releases/tags/$Tag"
            } else {
                $ApiUrl = "https://api.github.com/repos/southwest-ai-labs/xavier/releases/latest"
            }

            Write-Log "Consultando API de GitHub: $ApiUrl" "Gray"
            $Release = Invoke-RestMethod -Uri $ApiUrl -Headers $Headers -ErrorAction Stop
            $Asset = $Release.assets | Where-Object { $_.name -match '^xavier-v[^/]+-x86_64-pc-windows-msvc\.zip$' -or $_.name -eq 'xavier-x86_64-pc-windows-msvc.zip' } | Select-Object -First 1

            if ($Asset) {
                $ZipUrl = $Asset.browser_download_url
                Write-Log "Asset encontrado: $($Asset.name)" "Green"
            }
        } catch {
            Write-Log "Aviso: No se pudo consultar la API de GitHub ($($_.Exception.Message)). Resolviendo descarga directa..." "Yellow"
        }

        if (-not $ZipUrl) {
            if ($Version) {
                $Tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
                $ZipUrl = "https://github.com/southwest-ai-labs/xavier/releases/download/$Tag/xavier-$Tag-x86_64-pc-windows-msvc.zip"
            } else {
                $LatestTag = $null
                try {
                    $Req = [System.Net.HttpWebRequest]::Create("https://github.com/southwest-ai-labs/xavier/releases/latest")
                    $Req.Method = "GET"
                    $Req.AllowAutoRedirect = $false
                    $Req.UserAgent = "Xavier-Installer"
                    $Resp = $Req.GetResponse()
                    try {
                        $Location = $Resp.Headers["Location"]
                    } finally {
                        $Resp.Close()
                    }
                    if ($Location -and $Location -match '/releases/tag/([^/?#]+)') {
                        $LatestTag = $Matches[1]
                    }
                } catch [System.Net.WebException] {
                    $ErrResp = $_.Exception.Response
                    if ($ErrResp) {
                        $Location = $ErrResp.Headers["Location"]
                        $ErrResp.Close()
                        if ($Location -and $Location -match '/releases/tag/([^/?#]+)') {
                            $LatestTag = $Matches[1]
                        }
                    }
                } catch {
                    # Fallback failed; handled below
                }

                if (-not $LatestTag) {
                    Write-Log "ERROR CRÍTICO: No se pudo determinar el tag de la última release desde GitHub API ni mediante redirección de /releases/latest. Ejecuta el instalador indicando -Version (por ejemplo: -Version v0.2.25)." "Red"
                    exit 2
                }

                Write-Log "Tag resuelto vía redirección /releases/latest: $LatestTag" "Gray"
                $ZipUrl = "https://github.com/southwest-ai-labs/xavier/releases/download/$LatestTag/xavier-$LatestTag-x86_64-pc-windows-msvc.zip"
            }
        }

        $TempZip = Join-Path $env:TEMP "xavier_release_$([Guid]::NewGuid().ToString('N')).zip"
        $TempSha = "$TempZip.sha256"
        $TempExtract = Join-Path $env:TEMP "xavier_extract_$([Guid]::NewGuid().ToString('N'))"

        try {
            Write-Log "Descargando paquete desde: $ZipUrl" "Cyan"
            Invoke-WebRequest -Uri $ZipUrl -OutFile $TempZip -UseBasicParsing -Headers $Headers

            # Verificación SHA-256 sidecar (fail-closed)
            $ShaUrl = "$ZipUrl.sha256"
            Write-Log "Descargando checksum SHA-256: $ShaUrl" "Gray"
            try {
                Invoke-WebRequest -Uri $ShaUrl -OutFile $TempSha -UseBasicParsing -Headers $Headers -ErrorAction Stop
            } catch {
                Write-Log "ERROR CRÍTICO: No se pudo descargar el checksum SHA-256 ($($_.Exception.Message)). Abortando instalación por seguridad (fail-closed)." "Red"
                exit 2
            }

            if (-not (Test-Path $TempSha)) {
                Write-Log "ERROR CRÍTICO: Archivo .sha256 faltante tras descarga. Abortando instalación." "Red"
                exit 2
            }

            $ExpectedRaw = (Get-Content $TempSha -Raw).Trim()
            $ExpectedHash = ($ExpectedRaw -split '\s+')[0].Trim().ToLower()
            if ($ExpectedHash -notmatch '^[0-9a-f]{64}$') {
                Write-Log "ERROR CRÍTICO: Formato de checksum SHA-256 inválido en $ShaUrl. Abortando instalación." "Red"
                exit 2
            }

            $ActualHash = (Get-FileHash -Path $TempZip -Algorithm SHA256).Hash.ToLower()
            if ($ActualHash -ne $ExpectedHash) {
                Write-Log "ERROR CRÍTICO: Discrepancia de integridad SHA-256." "Red"
                Write-Log "  Esperado: $ExpectedHash" "Red"
                Write-Log "  Obtenido: $ActualHash" "Red"
                exit 2
            }
            Write-Log "Integridad SHA-256 verificada con éxito: $ActualHash" "Green"

            Write-Log "Extrayendo archivos..." "Yellow"
            Expand-Archive -Path $TempZip -DestinationPath $TempExtract -Force

            # .env.example si el paquete llegara a incluirlo (hoy el ZIP solo trae
            # xavier.exe). Se lee aquí porque $TempExtract se borra en el finally.
            $BundleEnv = Get-ChildItem -Path $TempExtract -Filter ".env.example" -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($BundleEnv) { $BundleEnvExample = Get-Content -Path $BundleEnv.FullName -Raw }

            # Localizar xavier.exe
            $DownloadedExe = Get-ChildItem -Path $TempExtract -Filter "xavier.exe" -Recurse | Select-Object -First 1
            if (-not $DownloadedExe) {
                Write-Log "ERROR: El archivo ZIP descargado no contiene xavier.exe" "Red"
                exit 3
            }

            Copy-Item -Path $DownloadedExe.FullName -Destination $BinPath -Force
            Write-Log "  xavier.exe -> $BinPath ($([Math]::Round((Get-Item $BinPath).Length / 1MB, 2)) MB)" "Green"

            # Localizar panel-ui/build si está incluido en el ZIP
            $DownloadedPanelIndex = Get-ChildItem -Path $TempExtract -Filter "index.html" -Recurse | Where-Object { $_.DirectoryName -like "*panel-ui*" -or $_.DirectoryName -like "*build*" } | Select-Object -First 1
            if ($DownloadedPanelIndex) {
                New-Item -ItemType Directory -Force -Path $PanelDestDir | Out-Null
                Copy-Item -Path "$($DownloadedPanelIndex.DirectoryName)\*" -Destination $PanelDestDir -Recurse -Force
                Write-Log "  panel-ui -> $PanelDestDir" "Green"
            } else {
                Write-Log "Aviso: El paquete descargado no incluye panel-ui/build." "Yellow"
            }
        } finally {
            if (Test-Path $TempZip) { Remove-Item -Path $TempZip -Force -ErrorAction SilentlyContinue }
            if (Test-Path $TempSha) { Remove-Item -Path $TempSha -Force -ErrorAction SilentlyContinue }
            if (Test-Path $TempExtract) { Remove-Item -Path $TempExtract -Recurse -Force -ErrorAction SilentlyContinue }
        }
    } else {
        Write-Log "Copiando binario local..." "Yellow"
        Copy-Item -Path $LocalExe -Destination $BinPath -Force
        Write-Log "  xavier.exe -> $BinPath ($([Math]::Round((Get-Item $BinPath).Length / 1MB, 2)) MB)" "Green"

        if (Test-Path $LocalPanel) {
            Write-Log "Copiando activos de Web UI (panel-ui/build)..." "Yellow"
            New-Item -ItemType Directory -Force -Path $PanelDestDir | Out-Null
            Copy-Item -Path "$LocalPanel\*" -Destination $PanelDestDir -Recurse -Force
            Write-Log "  panel-ui -> $PanelDestDir" "Green"
        } else {
            Write-Log "Aviso: No se encuentra panel-ui\build local. Ejecuta 'cd panel-ui && pnpm build' para incluir la interfaz web." "Yellow"
        }
    }

    # Config de ejemplo. El .env debe quedar creado siempre: bajo 'irm ... | iex'
    # $PSScriptRoot está vacío y el ZIP de release no incluye .env.example, así
    # que se resuelve desde el script, el repo, el paquete o un fallback (#4242).
    $ConfigDest = "$ConfigDir\.env"
    if (-not (Test-Path $ConfigDest)) {
        $EnvCandidates = @()
        if (-not [string]::IsNullOrEmpty($PSScriptRoot)) {
            # Junto al script (bundle portable) y en la raíz del repo (scripts\..).
            $EnvCandidates += (Join-Path $PSScriptRoot ".env.example")
            $EnvCandidates += (Join-Path (Split-Path -Parent $PSScriptRoot) ".env.example")
        }
        $EnvSource = $EnvCandidates | Where-Object { (Test-Path -LiteralPath $_) } | Select-Object -First 1

        if ($EnvSource) {
            Copy-Item $EnvSource $ConfigDest -Force
            Write-Log "  $EnvSource -> $ConfigDest (EDITALO con tus valores)" "Green"
        } elseif ($BundleEnvExample) {
            Write-EnvFile $ConfigDest $BundleEnvExample
            Write-Log "  .env.example del paquete -> $ConfigDest (EDITALO con tus valores)" "Green"
        } else {
            # Fallback mínimo para 'irm ... | iex' y para el ZIP portable.
            $MinimalEnv = @"
# Xavier runtime environment (minimal fallback written by scripts/install.ps1)
# Full reference: https://github.com/southwest-ai-labs/xavier/blob/main/.env.example
XAVIER_TOKEN=change-me-to-a-long-random-token
XAVIER_HOST=127.0.0.1
XAVIER_PORT=8006
"@
            Write-EnvFile $ConfigDest $MinimalEnv
            Write-Log "  .env mínimo escrito en $ConfigDest (ejemplo completo en el repo)" "Yellow"
        }
    } else {
        Write-Log "  Config exists: $ConfigDest (skip)" "Gray"
    }

    # Agregar al PATH
    $UserPath = [Environment]::GetEnvironmentVariable("PATH", "User")
    if ($UserPath -notlike "*$BinDir*") {
        Write-Log "Agregando al PATH de usuario..." "Yellow"
        [Environment]::SetEnvironmentVariable("PATH", "$BinDir;$UserPath", "User")
        Write-Log "  $BinDir agregado al PATH" "Green"
        Write-Log "  REINICIA la terminal para que surta efecto" "Yellow"
    } else {
        Write-Log "  $BinDir ya está en el PATH" "Gray"
    }

    # Setear XAVIER_TOKEN si no existe y persistirlo SIEMPRE en el .env
    $CurrentToken = [Environment]::GetEnvironmentVariable("XAVIER_TOKEN", "User")
    if (-not $CurrentToken) {
        $NewToken = -join ((65..90) + (97..122) + (48..57) | Get-Random -Count 32 | % { [char]$_ })
        [Environment]::SetEnvironmentVariable("XAVIER_TOKEN", $NewToken, "User")
        $CurrentToken = $NewToken
        Write-Log "  XAVIER_TOKEN generado y seteado" "Green"
    } else {
        Write-Log "  XAVIER_TOKEN ya existe en el entorno de usuario (reutilizado)" "Gray"
    }

    if (Test-Path $ConfigDest) {
        $EnvContent = Get-Content $ConfigDest -Raw
        if ($null -eq $EnvContent) { $EnvContent = "" }
        # Escape '$': -replace lo interpreta como referencia de grupo.
        $TokenLine = "XAVIER_TOKEN=$CurrentToken".Replace('$', '$$')
        if ($EnvContent -match "(?m)^[ \t]*XAVIER_TOKEN[ \t]*=") {
            $EnvContent = $EnvContent -replace "(?m)^[ \t]*XAVIER_TOKEN[ \t]*=[^\r\n]*", $TokenLine
        } else {
            if ($EnvContent.Length -gt 0 -and -not $EnvContent.EndsWith("`n")) { $EnvContent += "`n" }
            $EnvContent += "$TokenLine`n"
        }
        Write-EnvFile $ConfigDest $EnvContent
        Write-Log "  Token persistido en $ConfigDest" "Green"
    } else {
        Write-Log "  ADVERTENCIA: no se pudo crear $ConfigDest; el token vive solo en el entorno de usuario" "Yellow"
    }

    # Iniciar servicio automáticamente si se solicitó
    if ($StartService) {
        Write-Log "Iniciando Xavier en segundo plano..." "Cyan"
        Start-Process -FilePath $BinPath -ArgumentList "http" -WindowStyle Hidden
        Write-Log "Xavier iniciado en segundo plano en http://127.0.0.1:8006" "Green"
    }

    Write-Log "" "White"
    Write-Log "=== Instalación completa ===" "Cyan"
    Write-Log "Binario:     $BinPath" "White"
    Write-Log "Panel UI:    $PanelDestDir" "White"
    Write-Log "Datos:       $DataDir" "White"
    Write-Log "Config:      $ConfigDir\.env" "White"
    Write-Log "" "White"
    Write-Log "Ejecutar:    xavier --help" "Cyan"
    Write-Log "Servidor:    xavier http (o alias: xavier serve)" "Cyan"
    Write-Log "Diagnóstico: xavier doctor" "Cyan"

    exit 0
} catch {
    Write-Log "ERROR FATAL: $($_.Exception.Message)" "Red"
    exit 1
}
