param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ExtraArgs
)

$ErrorActionPreference = 'Stop'

if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '4' }
if (-not $env:RUST_TEST_THREADS) { $env:RUST_TEST_THREADS = '4' }
if (-not $env:CARGO_INCREMENTAL) { $env:CARGO_INCREMENTAL = '0' }
if (-not $env:CARGO_PROFILE_DEV_DEBUG) { $env:CARGO_PROFILE_DEV_DEBUG = '0' }

function Resolve-BashPath {
    $bashCmd = Get-Command bash -ErrorAction SilentlyContinue
    if ($bashCmd -and (Test-Path $bashCmd.Source)) {
        return $bashCmd.Source
    }
    $gitCmd = Get-Command git -ErrorAction SilentlyContinue
    if ($gitCmd -and (Test-Path $gitCmd.Source)) {
        $gitRoot = Split-Path (Split-Path $gitCmd.Source -Parent) -Parent
        foreach ($rel in @('bin\bash.exe', 'usr\bin\bash.exe')) {
            $cand = Join-Path $gitRoot $rel
            if (Test-Path $cand) {
                return $cand
            }
        }
    }
    return $null
}

$bash = Resolve-BashPath
if ($bash) {
    $escaped = ($ExtraArgs | ForEach-Object {
        $q = $_ -replace '"', '\"'
        "`"$q`""
    }) -join ' '
    $cmd = "if command -v nice >/dev/null 2>&1; then exec nice -n 19 cargo xtask visual-diff $escaped; else exec cargo xtask visual-diff $escaped; fi"
    & $bash -lc $cmd
    exit $LASTEXITCODE
}

& cargo xtask visual-diff @ExtraArgs
exit $LASTEXITCODE
