# Line coverage of the workspace's tests on Windows; fails under COVERAGE_FLOOR (97). See coverage.sh.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
$ignore = (Get-Content coverage-exclude.txt | Where-Object { $_ -notmatch '^\s*#' -and $_.Trim() } | ForEach-Object { ($_ -split '\s+')[0] }) -join '|'
# The list writes paths with /; Windows paths use \.
$ignore = $ignore.Replace('/', '[/\\]')
if (-not $ignore) { $ignore = '^$' }
$floor = if ($env:COVERAGE_FLOOR) { $env:COVERAGE_FLOOR } else { 97 }
$scope = if ($args.Count) { @() } else { @("--workspace") }
cargo llvm-cov @scope --no-clean --ignore-filename-regex $ignore --fail-under-lines $floor @args
exit $LASTEXITCODE
