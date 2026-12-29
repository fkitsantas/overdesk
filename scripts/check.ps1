# Everything that must pass before merging to main (Windows).
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
function Run($cmd) { Write-Host "> $cmd"; Invoke-Expression $cmd; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE } }
Run "cargo fmt --all --check"
Run "cargo clippy --locked --workspace --all-targets -- -D warnings"
Run "cargo test --locked --workspace"
# The code only Overdesk Pro turns on: its own build does not lint or test it.
Run "cargo clippy --locked -p overdeskd --all-targets --features 'pro-clipboard,pro-typing' -- -D warnings"
Run "cargo test --locked -p overdeskd --features 'pro-clipboard,pro-typing'"
$env:RUSTDOCFLAGS = "-D warnings"; Run "cargo doc --locked --workspace --no-deps"; Remove-Item Env:RUSTDOCFLAGS
if (-not (Get-Command cargo-deny -ErrorAction SilentlyContinue)) { throw "cargo-deny is not installed (cargo install cargo-deny): advisories, bans and licences NOT checked" }
Run "cargo deny check"
Write-Host "All checks passed."
