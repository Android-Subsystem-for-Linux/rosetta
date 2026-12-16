@echo off
setlocal EnableExtensions EnableDelayedExpansion

rem Stable submodule metadata (cached unless submodule HEAD changes).
if exist "3rdparty\moby\.git" (
    set "moby_tag=docker-v0.0.0"
    for /f "usebackq delims=" %%i in (`git -C 3rdparty/moby describe --tags --match "docker-v*" "--abbrev=0" 2^>nul`) do set "moby_tag=%%i"
    set "moby_commit=unknown"
    for /f "usebackq delims=" %%i in (`git -C 3rdparty/moby rev-parse "--short=7" HEAD 2^>nul`) do set "moby_commit=%%i"
    set "moby_time=1970-01-01T00:00:00Z"
    for /f "usebackq delims=" %%i in (`git -C 3rdparty/moby log -1 "--format=%%cI" 2^>nul`) do set "moby_time=%%i"
    set "moby_version=!moby_tag!"
    if "!moby_tag:~0,8!"=="docker-v" set "moby_version=!moby_tag:~8!"
    echo STABLE_MOBY_VERSION !moby_version!
    echo STABLE_MOBY_COMMIT !moby_commit!
    echo STABLE_MOBY_BUILD_TIME !moby_time!
)

if exist "3rdparty\arcane\.git" (
    set "arcane_rev=unknown"
    for /f "usebackq delims=" %%i in (`git -C 3rdparty/arcane rev-parse HEAD 2^>nul`) do set "arcane_rev=%%i"
    set "arcane_created=1970-01-01T00:00:00Z"
    for /f "usebackq delims=" %%i in (`git -C 3rdparty/arcane log -1 "--format=%%cI" 2^>nul`) do set "arcane_created=%%i"
    set "arcane_version="
    for /f "usebackq delims=" %%i in (`powershell -NoProfile -NonInteractive -Command "(Get-Content -Raw -LiteralPath '3rdparty/arcane/frontend/package.json' | ConvertFrom-Json).version" 2^>nul`) do set "arcane_version=%%i"
    echo STABLE_ARCANE_VERSION !arcane_version!
    echo STABLE_ARCANE_REVISION !arcane_rev!
    echo STABLE_ARCANE_CREATED !arcane_created!
)

rem Volatile workspace revision (only consumed when --stamp is active so local edits do not bust caches).
set "devtools_rev="
for /f "usebackq delims=" %%i in (`git describe --always --dirty 2^>nul`) do set "devtools_rev=%%i"
if not defined devtools_rev (
    for /f "usebackq delims=" %%i in (`git rev-parse "--short=7" HEAD 2^>nul`) do set "devtools_rev=%%i"
)
if not defined devtools_rev set "devtools_rev=dev"
echo DEVTOOLS_REVISION !devtools_rev!
exit /b 0
