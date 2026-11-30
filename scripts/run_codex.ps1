param(
    [string]$PromptFile = $(if ($env:CODEX_PROMPT_FILE) { $env:CODEX_PROMPT_FILE } else { "PROMPT.md" })
)

if (-not (Test-Path $PromptFile)) {
    Write-Error "Prompt file not found: $PromptFile"
    exit 1
}

$prompt = Get-Content $PromptFile -Raw
$tempFile = [System.IO.Path]::GetTempFileName() + ".txt"
try {
    $prompt | Out-File -FilePath $tempFile -Encoding utf8
    codex -c model="gpt-5.5" -c model_reasoning_effort="medium" exec @$tempFile 2>&1
} finally {
    Remove-Item $tempFile -Force -ErrorAction SilentlyContinue
}
