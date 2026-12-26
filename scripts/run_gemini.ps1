param(
    [string]$PromptFile = $(if ($env:GEMINI_PROMPT_FILE) { $env:GEMINI_PROMPT_FILE } else { "PROMPT.md" })
)

if (-not (Test-Path $PromptFile)) {
    Write-Error "Prompt file not found: $PromptFile"
    exit 1
}

$prompt = Get-Content $PromptFile -Raw
$tempFile = [System.IO.Path]::GetTempFileName() + ".txt"
try {
    $prompt | Out-File -FilePath $tempFile -Encoding utf8
    $geminiBin = if (Get-Command gemini -ErrorAction SilentlyContinue) { "gemini" } else { "npx" }
    & $geminiBin $tempFile 2>&1
} finally {
    Remove-Item $tempFile -Force -ErrorAction SilentlyContinue
}
