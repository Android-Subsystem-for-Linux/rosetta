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

rem Volatile workspace revision (only consumed when --stamp is active so local edits do not bust caches).
set "devtools_rev="
for /f "usebackq delims=" %%i in (`git describe --always --dirty 2^>nul`) do set "devtools_rev=%%i"
if not defined devtools_rev (
    for /f "usebackq delims=" %%i in (`git rev-parse "--short=7" HEAD 2^>nul`) do set "devtools_rev=%%i"
)
if not defined devtools_rev set "devtools_rev=dev"
echo DEVTOOLS_REVISION !devtools_rev!
exit /b 0
