# Thin Windows PowerShell wrapper around scripts/dev_install.py.
# Deliberately omits param()/[CmdletBinding()] so flags like --no-build, --release,
# --dry-run, and -h pass through verbatim in $args.
$ErrorActionPreference = 'Stop'

$scriptPath = Join-Path $PSScriptRoot 'dev_install.py'
if (-not (Test-Path -LiteralPath $scriptPath)) {
    [Console]::Error.WriteLine("dev-install.ps1: error: missing $scriptPath")
    exit 1
}

function Resolve-Python3 {
    foreach ($candidate in @(
        @{ Exe = 'python';  Prefix = @() },
        @{ Exe = 'python3'; Prefix = @() },
        @{ Exe = 'py';      Prefix = @('-3') }
    )) {
        $cmd = Get-Command $candidate.Exe -ErrorAction SilentlyContinue
        if (-not $cmd) { continue }
        try {
            $probeArgs = @($candidate.Prefix) + @('-c', 'import sys; sys.exit(0 if sys.version_info[0] >= 3 else 1)')
            & $cmd.Source @probeArgs *> $null
            if ($LASTEXITCODE -eq 0) {
                return @{ Source = $cmd.Source; Prefix = $candidate.Prefix }
            }
        } catch {
            continue
        }
    }
    return $null
}

$py = Resolve-Python3
if (-not $py) {
    [Console]::Error.WriteLine('dev-install.ps1: error: Python 3 is required to run scripts/dev_install.py')
    exit 1
}

$pyArgs = @($py.Prefix) + @('-B', $scriptPath) + @($args)
& $py.Source @pyArgs
exit $LASTEXITCODE
