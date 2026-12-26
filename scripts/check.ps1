# Everything that must pass before merging to main (Windows).
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
function Run($cmd) { Write-Host "> $cmd"; Invoke-Expression $cmd; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE } }
Run "cargo fmt --all --check"
Run "cargo clippy --workspace --all-targets -- -D warnings"
Run "cargo test --workspace"
# The code only Overdesk Pro turns on: its own build does not lint or test it.
Run "cargo clippy -p overdeskd --all-targets --features 'pro-clipboard,pro-typing' -- -D warnings"
Run "cargo test -p overdeskd --features 'pro-clipboard,pro-typing'"
$env:RUSTDOCFLAGS = "-D warnings"; Run "cargo doc --workspace --no-deps"; Remove-Item Env:RUSTDOCFLAGS
if (Get-Command cargo-deny -ErrorAction SilentlyContinue) { Run "cargo deny check" } else { Write-Host "cargo-deny not installed: skipped license check" }
Write-Host "All checks passed."
