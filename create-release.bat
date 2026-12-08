@echo off
REM ============================================================
REM  Marquee Launcher - build release + copy portable exes to root
REM  Double-click this file to rebuild MarqueeLauncher.exe and
REM  MarqueeAsio.exe (the standalone ASIO tray app).
REM  Builds the Marquee ASIO driver DLLs (x64 + x86) and embeds them
REM  in BOTH exes, so either one's Register button can install them.
REM  Produces two zips: the launcher (which includes the tray app) and
REM  the tray app on its own, for people who only want the driver.
REM ============================================================
setlocal
cd /d "%~dp0"

set "NO_PAUSE=0"
if "%MARQUEE_NO_PAUSE%"=="1" set "NO_PAUSE=1"
for %%A in (%*) do (
  if /I "%%~A"=="--yes" set "NO_PAUSE=1"
  if /I "%%~A"=="-y" set "NO_PAUSE=1"
  if /I "%%~A"=="/y" set "NO_PAUSE=1"
)

where cargo >nul 2>nul
if errorlevel 1 (
  echo [X] Rust/Cargo is not on PATH.
  echo     Install Rust from https://rustup.rs then re-run this script.
  echo.
  call :maybe_pause
  exit /b 1
)

REM ---- Ensure both Windows targets exist ----
rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc >nul 2>nul

REM ---- Tests and lints first: nothing gets packaged from a tree that fails them ----
REM Same checks as CI's x64 job. Run before the release flags below are set up:
REM the driver must NOT be embedded here (the registration tests check that a
REM dev build reports it unavailable), and the remap flags would make these
REM rebuild everything from scratch.
set "MARQUEE_ASIO_DLL_X64="
set "MARQUEE_ASIO_DLL_X86="
set "MARQUEE_ASIO_HOST_X64="
set "MARQUEE_ASIO_HOST_X86="
set "MARQUEE_RELEASE_BUILD="
echo Checking formatting...
cargo fmt --all --check
if errorlevel 1 goto :checks_failed
echo.
echo Running tests...
cargo test --workspace
if errorlevel 1 goto :checks_failed
cargo test --workspace --target i686-pc-windows-msvc
if errorlevel 1 goto :checks_failed
echo.
echo Running clippy...
cargo clippy --workspace --all-targets -- -D warnings
if errorlevel 1 goto :checks_failed
cargo clippy --workspace --all-targets --target i686-pc-windows-msvc -- -D warnings
if errorlevel 1 goto :checks_failed
echo.

REM ---- Keep this machine's paths out of the binaries ----
REM Panic messages embed source paths, and those under the user profile carry
REM the Windows user name. release-remap.ps1 writes --remap-path-prefix flags
REM for this machine's profile, cargo and rustup homes, and checkout into a
REM config file under target\ (untracked), which every cargo build below loads
REM with --config. A RUSTFLAGS variable would replace those flags entirely, so
REM the script folds any it finds into the file and both are cleared here.
set "REMAP_TOML=target\release-remap.toml"
powershell -NoProfile -ExecutionPolicy Bypass -File ".cargo\release-remap.ps1" -Out "%REMAP_TOML%"
if errorlevel 1 goto :build_failed
set "RUSTFLAGS="
set "CARGO_ENCODED_RUSTFLAGS="
set "REMAP=--config %REMAP_TOML%"

echo Building Marquee ASIO driver DLLs (x64 + x86)...
cargo build --profile driver --locked -p marquee-asio --target x86_64-pc-windows-msvc %REMAP%
if errorlevel 1 goto :build_failed
cargo build --profile driver --locked -p marquee-asio --target i686-pc-windows-msvc %REMAP%
if errorlevel 1 goto :build_failed

set "MARQUEE_ASIO_DLL_X64=%CD%\target\x86_64-pc-windows-msvc\driver\marquee_asio.dll"
set "MARQUEE_ASIO_DLL_X86=%CD%\target\i686-pc-windows-msvc\driver\marquee_asio.dll"
set "MARQUEE_ASIO_HOST_X64=%CD%\target\x86_64-pc-windows-msvc\driver\MarqueeAsioHost.exe"
set "MARQUEE_ASIO_HOST_X86=%CD%\target\i686-pc-windows-msvc\driver\MarqueeAsioHost.exe"

REM ---- This is a release: it takes a number ----
REM Only a build asked for like this is numbered (YYYY.M.D.count, the count
REM being today's releases so far); the tests above and any other cargo build
REM are YYYY.M.D-dev and use no number up. Both exes get the same one, and
REM building the same sources again keeps it. To cut a release under a number
REM chosen beforehand, set MARQUEE_APP_VERSION to it. See docs\releases.md.
set "MARQUEE_RELEASE_BUILD=1"

echo.
echo Building Marquee Launcher and Marquee ASIO in release mode (x64 + x86)... this can take a minute.
echo.

REM ---- Build both architectures (asInvoker manifest = no forced elevation; default in build.rs) ----
set "MARQUEE_EXEC_LEVEL="
cargo build --release --locked -p marquee-slint -p marquee-asio-tray --target x86_64-pc-windows-msvc %REMAP%
if errorlevel 1 goto :build_failed
cargo build --release --locked -p marquee-slint -p marquee-asio-tray --target i686-pc-windows-msvc %REMAP%
if errorlevel 1 goto :build_failed

set "X64_DIR=target\x86_64-pc-windows-msvc\release"
set "X86_DIR=target\i686-pc-windows-msvc\release"

set "DST=MarqueeLauncher.exe"
copy /Y "%X64_DIR%\marquee-slint.exe" "%DST%" >nul
if errorlevel 1 (
  echo.
  echo [X] Build succeeded but copying %DST% failed.
  echo     Is it currently running? Close it and re-run.
  echo.
  call :maybe_pause
  exit /b 1
)
echo [OK] Portable launcher ready (x64): %~dp0%DST%
for %%I in ("%DST%") do echo      size: %%~zI bytes

set "TRAY_DST=MarqueeAsio.exe"
copy /Y "%X64_DIR%\MarqueeAsio.exe" "%TRAY_DST%" >nul
if errorlevel 1 (
  echo.
  echo [X] Build succeeded but copying %TRAY_DST% failed.
  echo     Is it currently running? Exit it from the tray and re-run.
  echo.
  call :maybe_pause
  exit /b 1
)
echo [OK] Portable tray app ready (x64): %~dp0%TRAY_DST%
for %%I in ("%TRAY_DST%") do echo      size: %%~zI bytes

REM ---- The release's number, and proof all four exes carry it ----
REM The build scripts wrote it to slint-app\.app-version and into each exe's
REM version resource. A zip named for one build holding the exe of another is
REM the mistake this stops.
set "VER="
if exist "slint-app\.app-version" set /p VER=<slint-app\.app-version
if not defined VER (
  echo.
  echo [X] No release number: slint-app\.app-version is missing or empty.
  echo.
  call :maybe_pause
  exit /b 1
)
powershell -NoProfile -Command "$bad = @('%X64_DIR%\marquee-slint.exe','%X64_DIR%\MarqueeAsio.exe','%X86_DIR%\marquee-slint.exe','%X86_DIR%\MarqueeAsio.exe') | Where-Object { (Get-Item $_).VersionInfo.ProductVersion -ne '%VER%' }; if ($bad) { Write-Host ('[X] Not version %VER%: ' + ($bad -join ', ')); exit 1 }"
if errorlevel 1 (
  echo     The exes and slint-app\.app-version disagree. Nothing was packaged.
  echo.
  call :maybe_pause
  exit /b 1
)
if not exist "dist" mkdir "dist"

REM ---- keep this release's debug symbols, outside the zips ----
REM The shipped binaries carry only their PDB's file name; the PDBs (and the
REM exact binaries they match) are kept here so a crash address from a user's
REM log or dump can be resolved later. Never shipped: they hold this machine's
REM paths. The version is the release date plus that day's release count.
set "SYM=dist\symbols\%VER%"
echo.
echo Keeping debug symbols in %SYM% ...
if exist "%SYM%" rd /s /q "%SYM%"
mkdir "%SYM%\x64" "%SYM%\x86"
set "SYM_OK=1"
for %%A in (x64 x86) do (
  if "%%A"=="x64" (
    set "APP=target\x86_64-pc-windows-msvc\release"
    set "DRV=target\x86_64-pc-windows-msvc\driver"
  ) else (
    set "APP=target\i686-pc-windows-msvc\release"
    set "DRV=target\i686-pc-windows-msvc\driver"
  )
  call :keep_arch %%A
)
if "%SYM_OK%"=="1" (echo [OK] Symbols kept: %~dp0%SYM%) else (echo [!] Some symbols were not kept; see above. The release itself is unaffected.)

REM ---- package versioned zips into dist\ (x64 + x86) ----

REM Each zip is built from a staging folder rather than straight from the repo
REM root, because the two need DIFFERENT README.md files: the tray ships as a
REM standalone product and must not carry the launcher's documentation. Both
REM are written for the person who downloaded the zip (packaging\user-README.md
REM and the tray's own README), not for someone reading the repository. The
REM zips are named as the release workflow names them.
set "STAGE=dist\_stage"

for %%A in (x64 x86) do (
  if "%%A"=="x64" (set "APP=%X64_DIR%") else (set "APP=%X86_DIR%")
  call :package_arch %%A
  if errorlevel 1 goto :zip_failed
)
if exist "%STAGE%" rd /s /q "%STAGE%"
echo.
echo [OK] Release %VER% is ready.
echo.
call :maybe_pause
exit /b 0

REM ---- copy %1 to %2 for the symbols folder; a miss is reported, not fatal ----
:keep
copy /Y %1 %2 >nul 2>nul
if errorlevel 1 (
  echo [!] Missing %~1
  set "SYM_OK=0"
)
exit /b 0

REM ---- the apps, driver DLL, its host and their PDBs for one architecture ----
REM (A subroutine rather than inline in the for loop, where %APP%/%DRV% would
REM expand before the loop sets them.)
:keep_arch
call :keep "%APP%\marquee-slint.exe" "%SYM%\%1\MarqueeLauncher.exe"
call :keep "%APP%\marquee_slint.pdb" "%SYM%\%1\"
call :keep "%APP%\MarqueeAsio.exe" "%SYM%\%1\"
call :keep "%APP%\MarqueeAsio.pdb" "%SYM%\%1\"
call :keep "%DRV%\marquee_asio.dll" "%SYM%\%1\"
call :keep "%DRV%\marquee_asio.pdb" "%SYM%\%1\"
call :keep "%DRV%\MarqueeAsioHost.exe" "%SYM%\%1\"
call :keep "%DRV%\MarqueeAsioHost.pdb" "%SYM%\%1\"
exit /b 0

REM ---- package launcher + standalone tray zips for one architecture ----
:package_arch
REM The launcher zip carries the tray app too: they share the driver and the
REM settings file, so shipping the pair avoids a version mismatch between them.
set "ZIP=dist\MarqueeLauncher-%VER%-windows-%1.zip"
call :stage_reset
copy /Y "%APP%\marquee-slint.exe" "%STAGE%\MarqueeLauncher.exe" >nul
if errorlevel 1 exit /b 1
copy /Y "%APP%\MarqueeAsio.exe" "%STAGE%\MarqueeAsio.exe" >nul
if errorlevel 1 exit /b 1
copy /Y "packaging\user-README.md" "%STAGE%\README.md" >nul
if errorlevel 1 exit /b 1
set "NOTICE_APP=Marquee Launcher"
set "LICENCE_PREAMBLE=packaging\licence-preamble-launcher.txt"
set "NOTICE_ROOTS=marquee-slint,marquee-asio-tray,marquee-asio"
call :stage_licences
if errorlevel 1 exit /b 1
set "FILES=MarqueeLauncher.exe MarqueeAsio.exe README.md LICENSE.txt THIRD-PARTY-NOTICES.txt"
set "PSFILES='MarqueeLauncher.exe','MarqueeAsio.exe','README.md','LICENSE.txt','THIRD-PARTY-NOTICES.txt'"
call :make_zip
if errorlevel 1 exit /b 1
echo [OK] Release zip (%1): %~dp0%ZIP%

REM ...and the tray on its own, with its own README, for people who want the
REM driver and nothing else.
set "ZIP=dist\MarqueeAsio-%VER%-windows-%1.zip"
call :stage_reset
copy /Y "%APP%\MarqueeAsio.exe" "%STAGE%\MarqueeAsio.exe" >nul
if errorlevel 1 exit /b 1
copy /Y "asio\marquee-asio-tray\README.md" "%STAGE%\README.md" >nul
if errorlevel 1 exit /b 1
set "NOTICE_APP=Marquee ASIO"
set "LICENCE_PREAMBLE=packaging\licence-preamble-asio.txt"
set "NOTICE_ROOTS=marquee-asio-tray,marquee-asio"
call :stage_licences
if errorlevel 1 exit /b 1
set "FILES=MarqueeAsio.exe README.md LICENSE.txt THIRD-PARTY-NOTICES.txt"
set "PSFILES='MarqueeAsio.exe','README.md','LICENSE.txt','THIRD-PARTY-NOTICES.txt'"
call :make_zip
if errorlevel 1 exit /b 1
echo [OK] Tray-only zip (%1): %~dp0%ZIP%
exit /b 0

:stage_reset
if exist "%STAGE%" rd /s /q "%STAGE%"
mkdir "%STAGE%"
exit /b 0

REM ---- the licence texts every zip carries ----
REM The GPL asks that its text go with each binary copy, and the licences of
REM the crates linked in ask the same of their notices. LICENSE.txt is the GPL
REM under a short preamble (%LICENCE_PREAMBLE%) saying whose program this is,
REM under which version, and where its source is. The notices are made from
REM cargo's own dependency graph for %NOTICE_ROOTS%.
:stage_licences
copy /b /Y "%LICENCE_PREAMBLE%"+"LICENSE" "%STAGE%\LICENSE.txt" >nul
if errorlevel 1 exit /b 1
powershell -NoProfile -ExecutionPolicy Bypass -File ".cargo\third-party-notices.ps1" -App "%NOTICE_APP%" -Roots "%NOTICE_ROOTS%" -Out "%STAGE%\THIRD-PARTY-NOTICES.txt"
exit /b %errorlevel%

REM ---- zip %FILES% (relative to %STAGE%) into %ZIP% ----
:make_zip
echo.
echo Packaging %ZIP% ...
if exist "%ZIP%" del /q "%ZIP%"
REM tar.exe (bsdtar) ships with Windows 10 1803+; -a picks zip format from the .zip extension.
where tar >nul 2>nul
if errorlevel 1 goto :make_zip_fallback
tar -a -cf "%ZIP%" -C "%STAGE%" %FILES%
exit /b %errorlevel%

:make_zip_fallback
REM No tar (pre-1803 Windows): use .NET ZipFile via stock Windows PowerShell,
REM bypassing the Microsoft.PowerShell.Archive module autoload entirely.
powershell -NoProfile -Command "Add-Type -AssemblyName System.IO.Compression.FileSystem; $z=[IO.Compression.ZipFile]::Open('%ZIP%','Create'); foreach($f in %PSFILES%){[IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z,(Join-Path '%STAGE%' $f),$f)|Out-Null}; $z.Dispose()"
exit /b %errorlevel%

:zip_failed
echo.
echo [!] Zip packaging failed. The portable exes above are still ready.
echo.
call :maybe_pause
exit /b 1

:checks_failed
echo.
echo [X] Formatting, tests or clippy failed - see the errors above. Nothing was packaged.
echo.
call :maybe_pause
exit /b 1

:build_failed
echo.
echo [X] Build failed - see the errors above.
echo.
call :maybe_pause
exit /b 1

:maybe_pause
if "%NO_PAUSE%"=="1" exit /b 0
pause
exit /b 0
