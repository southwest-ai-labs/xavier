$body = @{query="SWAL"; limit=5} | ConvertTo-Json -Compress
$temp = [System.IO.Path]::GetTempFileName() + ".json"
try {
    [System.IO.File]::WriteAllText($temp, $body)
    $TOKEN = $env:XAVIER_TOKEN
    if (-not $TOKEN) { $TOKEN = $env:XAVIER_API_KEY }
    if (-not $TOKEN) {
        throw "Missing Xavier token. Set XAVIER_TOKEN or XAVIER_API_KEY."
    }
    $port = if ($env:XAVIER_PORT) { $env:XAVIER_PORT } else { "8006" }
    $headers = @{
        "X-Xavier-Token" = $TOKEN
        "Content-Type"   = "application/json"
    }
    Invoke-RestMethod -Uri "http://localhost:$port/memory/search" -Method Post -Headers $headers -InFile $temp
} finally {
    if (Test-Path $temp) {
        Remove-Item $temp -Force -ErrorAction SilentlyContinue
    }
}
