@echo off
rem Build xinput1_3.dll and xinput1_4.dll and sync to assets\proxy\
setlocal
cl /nologo /utf-8 /O2 /MT /LD /W4 /GS- /D_CRT_SECURE_NO_WARNINGS ^
   xinput1_3.c /Fo:xinput1_3.obj /link /DEF:xinput1_3.def /OUT:xinput1_3.dll kernel32.lib user32.lib
if errorlevel 1 exit /b 1

cl /nologo /utf-8 /O2 /MT /LD /W4 /GS- /D_CRT_SECURE_NO_WARNINGS /DPROXY_IS_1_4 ^
   xinput1_3.c /Fo:xinput1_4.obj /link /DEF:xinput1_4.def /OUT:xinput1_4.dll kernel32.lib user32.lib
if errorlevel 1 exit /b 1

del /q xinput1_3.obj xinput1_4.obj xinput1_3.lib xinput1_3.exp xinput1_4.lib xinput1_4.exp 2>nul

copy /y xinput1_3.dll ..\..\assets\proxy\xinput1_3.dll >nul
if errorlevel 1 exit /b 1
copy /y xinput1_4.dll ..\..\assets\proxy\xinput1_4.dll >nul
if errorlevel 1 exit /b 1

echo built and synced: xinput1_3.dll, xinput1_4.dll
