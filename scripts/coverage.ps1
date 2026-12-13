# Line coverage of the workspace's tests on Windows; fails under COVERAGE_FLOOR (97). See coverage.sh.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
$ignore = (Get-Content coverage-exclude.txt | Where-Object { $_ -notmatch '^\s*#' -and $_.Trim() } | ForEach-Object { ($_ -split '\s+')[0] }) -join '|'
# The list writes paths with /; Windows paths use \.
$ignore = $ignore.Replace('/', '[/\\]')
if (-not $ignore) { $ignore = '^$' }
$floor = if ($env:COVERAGE_FLOOR) { $env:COVERAGE_FLOOR } else { 97 }
$scope = if ($args.Count) { @() } else { @("--workspace") }
function Run { & cargo llvm-cov @args; if ($LASTEXITCODE) { exit $LASTEXITCODE } }
Run clean --workspace
Run @scope --no-report @args
# The ignored tests that announce on the LAN: always with no arguments, and with COVERAGE_LAN=1 (CI passes --workspace).
if (-not $args.Count -or $env:COVERAGE_LAN -eq '1') {
  Run -p overdesk-net --lib --no-report '--' --ignored discovery::
  Run -p overdesk-net --lib --no-report '--' --ignored transport::node::
  Run -p overdeskd --test cli --no-report '--' --ignored
  Run -p overdeskd --test controller --no-report '--' --ignored
}
& cargo llvm-cov report --show-missing-lines --ignore-filename-regex $ignore --fail-under-lines $floor
exit $LASTEXITCODE
