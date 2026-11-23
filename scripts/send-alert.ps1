$botToken = $env:TELEGRAM_BOT_TOKEN
$chatId = $env:TELEGRAM_CHAT_ID

if ([string]::IsNullOrWhiteSpace($botToken) -or [string]::IsNullOrWhiteSpace($chatId)) {
    Write-Error "TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID environment variables must be set."
    exit 1
}

$alertText = if ($args.Count -gt 0 -and -not [string]::IsNullOrWhiteSpace($args[0])) {
    $args[0]
} else {
    'Xavier Alert - Human review required.'
}

$body = @{
    chat_id = $chatId
    text    = $alertText
}

try {
    $uri = "https://api.telegram.org/bot$botToken/sendMessage"
    Invoke-RestMethod -Uri $uri -Method Post -Body $body | Out-Null
} catch {
    # Sanitize exception message to prevent bot token leakage in logs
    $redactedMessage = $_.Exception.Message -replace [regex]::Escape($botToken), "[REDACTED_BOT_TOKEN]"
    Write-Error "Failed to send Telegram alert: $redactedMessage"
    exit 1
}
