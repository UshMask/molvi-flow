@echo off
rem Wrapper so the cleanup script runs even under a Restricted execution policy.
rem Usage: scripts\clean.cmd [junk^|debug^|all] [-DryRun]
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0clean.ps1" %*
