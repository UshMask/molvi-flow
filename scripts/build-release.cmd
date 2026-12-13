@echo off
rem Wrapper so the build script runs even under a Restricted execution policy.
rem Usage: scripts\build-release.cmd [-Lite]
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-release.ps1" %*
