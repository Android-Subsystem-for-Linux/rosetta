"""Single source of truth for Rosetta's app version (CalVer + 9-digit versionCode).

Convention:
- APP_VERSION_NAME: CalVer `YYYY.0M.0D[-channel.N]` without a leading `v`
  (WebUI renders `v{version} ({code})`; Git tags use `v` + APP_VERSION_NAME).
- APP_VERSION_CODE: 9-digit integer `YYYYMMDD` + daily revision `0..9`.
"""

APP_VERSION_NAME = "2027.01.02-alpha.1"
APP_VERSION_CODE = 202701020
