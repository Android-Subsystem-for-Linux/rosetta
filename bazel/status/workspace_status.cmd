@echo off
setlocal EnableExtensions EnableDelayedExpansion

rem Volatile workspace revision (only consumed when --stamp is active so local edits do not bust caches).
set "devtools_rev="
for /f "usebackq delims=" %%i in (`git describe --always --dirty 2^>nul`) do set "devtools_rev=%%i"
if not defined devtools_rev (
    for /f "usebackq delims=" %%i in (`git rev-parse "--short=7" HEAD 2^>nul`) do set "devtools_rev=%%i"
)
if not defined devtools_rev set "devtools_rev=dev"
echo DEVTOOLS_REVISION !devtools_rev!
exit /b 0
