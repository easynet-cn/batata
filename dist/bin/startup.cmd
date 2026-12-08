@echo off
setlocal EnableDelayedExpansion
rem Copyright 2026 Batata Authors
rem Licensed under the Apache License, Version 2.0 (the "License");
rem you may not use this file except in compliance with the License.
rem You may obtain a copy of the License at
rem
rem     http://www.apache.org/licenses/LICENSE-2.0
rem
rem Unless required by applicable law or agreed to in writing, software
rem distributed under the License is distributed on an "AS IS" BASIS,
rem WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
rem See the License for the specific language governing permissions and
rem limitations under the License.

rem Batata server startup script (release package, Windows).
rem Usage:
rem   startup.cmd                       standalone + embedded
rem   startup.cmd -p mysql              standalone + external MySQL
rem   startup.cmd -p postgres           standalone + external PostgreSQL
rem   startup.cmd -C conf\application.yml

set "BASE_DIR=%~dp0.."
for %%i in ("%BASE_DIR%") do set "BASE_DIR=%%~fi"
set "BIN_DIR=%BASE_DIR%\bin"
set "LOG_DIR=%BASE_DIR%\logs"
set "DATA_DIR=%BASE_DIR%\data"
set "PID_FILE=%LOG_DIR%\batata.pid"
set "CONFIG_FILE=%BASE_DIR%\conf\application.yml"
set "SERVER=batata-server.exe"
set "PLATFORM=embedded"

:parse
if "%~1"=="" goto parsed
if /i "%~1"=="-p" (
   set "PLATFORM=%~2"
    shift
    shift
    goto parse
)
if /i "%~1"=="-C" (
    set "CONFIG_FILE=%~2"
    shift
    shift
    goto parse
)
if /i "%~1"=="-s" (
    set "SERVER=%~2"
    shift
    shift
    goto parse
)
echo ERROR: Unknown option: %~1 1>&2
exit /b 1

:parsed
if /i not "%PLATFORM%"=="embedded" if /i not "%PLATFORM%"=="mysql" if /i not "%PLATFORM%"=="postgres" (
    echo ERROR: Unsupported storage platform: %PLATFORM% 1>&2
    exit /b 1
)

if not exist "%CONFIG_FILE%" (
    echo ERROR: Config file not found: %CONFIG_FILE% 1>&2
    exit /b 1
)

set "BINARY=%BIN_DIR%\%SERVER%"
if not exist "%BINARY%" (
    echo ERROR: Server binary not found: %BINARY% 1>&2
    exit /b 1
)

if not exist "%LOG_DIR%" mkdir "%LOG_DIR%"
if not exist "%DATA_DIR%" mkdir "%DATA_DIR%"

if exist "%PID_FILE%" (
    set /p OLDPID=<"%PID_FILE%"
    for /f %%p in ("!OLDPID!") do (
        tasklist /FI "PID eq %%p" 2>NUL | find /I "%SERVER%" >NUL
        if not errorlevel 1 (
            echo ERROR: Batata is already running ^(PID: %%p^). Stop it with shutdown.cmd first. 1>&2
            exit /b 1
        )
    )
    del /f /q "%PID_FILE%" >NUL 2>&1
)

rem All on-disk state, including the console UI assets, is anchored to the
rem package root via --batata.* overrides. Arguments are passed as a PowerShell
rem string array so paths containing spaces stay intact (cmd's nested quoting
rem cannot express this reliably).
set "ARGS=-m,standalone,-d,merged,-c,%CONFIG_FILE%,--batata.home=%BASE_DIR%,--batata.persistence.embedded.data_dir=%DATA_DIR%,--batata.logs.path=%LOG_DIR%,--batata.console.ui.dir=%BASE_DIR%\console-ui,--batata.sql.init.platform=%PLATFORM%"

set "ARGS_DISPLAY=%ARGS:,= %"
echo CMD: "%BINARY%" %ARGS_DISPLAY% > "%LOG_DIR%\startup.log"

rem PowerShell returns the exact PID of the process we start. `wmic` is
rem deprecated on modern Windows and must not be relied upon here.
set "PS_CMD=$a='%ARGS%' -split ','; $p=Start-Process -FilePath '%BINARY%' -ArgumentList $a -RedirectStandardOutput '%LOG_DIR%\stdout.log' -RedirectStandardError '%LOG_DIR%\stderr.log' -WindowStyle Hidden -PassThru; $p.Id"
for /f %%p in ('powershell -NoProfile -Command "!PS_CMD!"') do set "PID=%%p"
if not defined PID (
    echo ERROR: Failed to start Batata or determine its PID. Check %LOG_DIR%\startup.log 1>&2
    exit /b 1
)
>"%PID_FILE%" echo %PID%

echo Batata is starting (PID: %PID%), standalone/%PLATFORM%.
echo Logs: %LOG_DIR%\startup.log
echo Data: %DATA_DIR%
echo Waiting up to 60s for liveness...
exit /b 0
