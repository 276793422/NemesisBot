# New-Fixture.ps1 - extract a repo snapshot into a mother fixture (fresh git repo, no fix history)
# Usage: powershell -NoProfile -File New-Fixture.ps1 -RepoDir C:\AI\NemesisBot_Rust -Commit <sha> -DestDir <dir>
param(
    [Parameter(Mandatory=$true)][string]$RepoDir,
    [Parameter(Mandatory=$true)][string]$Commit,
    [Parameter(Mandatory=$true)][string]$DestDir
)
$ErrorActionPreference = 'Stop'
if (Test-Path $DestDir) { throw "dest already exists: $DestDir" }
New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
# BUG-20261129-043: this used to be `git archive $Commit | tar -x -C $DestDir` and
# broke twice on the README's minimum runtime (PowerShell 5.1, red-proven in
# log/r3365_red.log):
#   1. PS 5.1 native-to-native pipelines decode/re-encode the stream as text
#      (line-split + CRLF rewrite) - the tar stream is 512-byte fixed blocks, so
#      any byte rewrite breaks block alignment ("Malformed extended header").
#      Same trap prep-mothers.ps1 already documents + dodges via `archive -o`.
#   2. Bare `tar` resolves via PATH: MSYS/GNU tar (Git Bash PATH) treats
#      "C:\..." as a remote host spec ("Cannot open: No such file or directory").
#      Same trap prep-mothers.ps1 already dodges via System32\tar.exe full path.
# Both fixes mirror prep-mothers.ps1: archive to a file, extract with System32 tar.
$TAR = Join-Path $env:SystemRoot 'System32\tar.exe'
if (-not (Test-Path $TAR)) { throw "windows bsdtar not found: $TAR" }
$tarFile = Join-Path ([IO.Path]::GetTempPath()) ("newfixture_" + [IO.Path]::GetRandomFileName() + ".tar")
# git archive = tracked files only (respects .gitignore; skips submodules by design)
git -C $RepoDir archive -o $tarFile $Commit
if ($LASTEXITCODE -ne 0) { throw "git archive failed rc=$LASTEXITCODE" }
& $TAR -xf $tarFile -C $DestDir
$tarRc = $LASTEXITCODE
Remove-Item $tarFile -Force -ErrorAction SilentlyContinue
if ($tarRc -ne 0) { throw "tar extract failed rc=$tarRc" }
git -C $DestDir init -q -b main
# -f is load-bearing: the snapshot must reproduce the source commit's FULL tracked
# set, but files that are tracked-yet-gitignored in the source repo (e.g.
# /test-tools/resource — 11 fixture PNGs, green-proven 2026-11-29) match the
# copied .gitignore in the fresh dest repo as untracked files, and bare `add -A`
# silently drops them. Everything tar unpacked came from the source tree, so
# forcing is always correct here.
git -C $DestDir add -A -f
git -C $DestDir -c user.name=fixture -c user.email=fixture@local commit -qm "snapshot $Commit"
$files = (git -C $DestDir ls-files | Measure-Object).Count
[PSCustomObject]@{ dest=$DestDir; commit=$Commit; tracked_files=$files } | ConvertTo-Json -Compress
