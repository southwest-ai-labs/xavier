$env:NODE_OPTIONS="--max-old-space-size=128"
$scriptPath = Join-Path $PSScriptRoot "sync-all-to-xavier.js"
node $scriptPath
