# Writes target\release\THIRD-PARTY-NOTICES.txt, which the installer ships: the licenses of every crate in the
# program (cargo-about, see about.toml) and of OpenSSL. Run from the repository root after the release build.
param([string]$CargoAbout = 'cargo-about')
$ErrorActionPreference = 'Stop'
$out = 'target\release\THIRD-PARTY-NOTICES.txt'
& $CargoAbout generate --offline --fail about.hbs -o $out
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$openssl = Get-Content 'vcpkg_installed\x64-windows-static\share\openssl\copyright' -Raw
$rule = '=' * 80
Add-Content $out "`n$rule`nOpenSSL, Copyright The OpenSSL Project Authors`n$rule`n`n$openssl"
