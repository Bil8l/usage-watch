# Local UI preview. No production analytics token or network reporting.
$env:UW_SUPPORT_URL = 'https://ko-fi.com/X8X41GBE8P'
$env:UW_LOCAL_PREVIEW = '1'
$env:UW_POSTHOG_TOKEN = ''
$env:UW_POSTHOG_REGION = 'EU'
cargo build --locked
if ($LASTEXITCODE) { throw 'Local build failed' }
