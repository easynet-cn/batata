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

rem Batata server shutdown script (release package, Windows).
rem Only the PID file written by startup.cmd is trusted. There is deliberately
rem NO taskkill /IM by process name: that would also kill unrelated batata
rem processes on the same host.

set "BASE_DIR=%~dp0.."
for %%i in ("%BASE_DIR%") do set "BASE_DIR=%%~fi"
set "PID_FILE=%BASE_DIR%\logs\batata.pid"

if not exist "%PID_FILE%" (
    echo No Batata server is running in this package ^(PID file not found: %PID_FILE%^). 1>&2
    exit /b 1
)

set /p PID=<"%PID_FILE%"
for /f %%p in ("!PID!") do set "PID=%%p"
if not defined PID (
    echo PID file is empty: %PID_FILE% 1>&2
    del /f /q "%PID_FILE%" >NUL 2>&1
    exit /b 1
)

tasklist /FI "PID eq %PID%" 2>NUL | find /I "batata-server.exe" >NUL
if errorlevel 1 (
    echo Batata ^(PID: %PID%^) is not running. Cleaning up PID file.
    del /f /q "%PID_FILE%" >NUL 2>&1
    exit /b 0
)

echo Sending shutdown request to Batata ^(PID: %PID%^)...
rem Without /F: requests graceful shutdown so the server can drain in-flight work.
taskkill /PID %PID% >NUL 2>&1

set /a COUNT=0
:wait
set /a COUNT+=1
if %COUNT% GTR 30 goto force
tasklist /FI "PID eq %PID%" 2>NUL | find /I "batata-server.exe" >NUL
if errorlevel 1 (
    echo Batata stopped successfully.
    del /f /q "%PID_FILE%" >NUL 2>&1
    exit /b 0
)
echo|set /p="."
timeout /t 1 /nobreak >NUL
goto wait

:force
echo.
echo WARNING: Batata did not stop within 30s; force killing PID %PID%. 1>&2
taskkill /F /PID %PID% >NUL 2>&1
del /f /q "%PID_FILE%" >NUL 2>&1
echo Batata force stopped.
exit /b 0
