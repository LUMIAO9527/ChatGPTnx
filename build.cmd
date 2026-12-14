@echo off
setlocal
cd /d "%~dp0"
if not exist tools\build.py (
  echo Run this script inside the ChatGPTnx project root.
  exit /b 1
)
if not defined NX_PYTHON (
  if exist .venv\Scripts\python.exe (set "NX_PYTHON=.venv\Scripts\python.exe") else (set "NX_PYTHON=py")
)
if not defined NX_BUILD_ROOT set "NX_BUILD_ROOT=%CD%\_wip\build"
set "BUILD_ROOT=%NX_BUILD_ROOT%"
set "PYINSTALLER_CONFIG_DIR=%BUILD_ROOT%\cache"
set "TEMP=%BUILD_ROOT%\temp"
set "TMP=%TEMP%"
if not exist "%TEMP%" mkdir "%TEMP%"

"%NX_PYTHON%" -B tools\check_build_dependencies.py
if errorlevel 1 exit /b 1
"%NX_PYTHON%" -B tools\build.py
if errorlevel 1 exit /b 1
"%NX_PYTHON%" -B tools\build_explorer.py
if errorlevel 1 exit /b 1
set RTC=
if exist "%BUILD_ROOT%\resources\nx-webrtc.exe" set RTC=--add-data "%BUILD_ROOT%\resources\nx-webrtc.exe;."
set CAPTURE=
if exist "%BUILD_ROOT%\resources\nx_capture.dll" set CAPTURE=--add-binary "%BUILD_ROOT%\resources\nx_capture.dll;."
"%NX_PYTHON%" -B -c "import PyInstaller" 1>%SystemRoot%\System32\NUL 2>&1
if errorlevel 1 (
  echo PyInstaller is missing. Install requirements-dev.txt first.
  exit /b 1
)
"%NX_PYTHON%" -B -m PyInstaller --noconfirm --clean --onedir --noconsole ^
  --name ChatGPTnx.Core --icon "%BUILD_ROOT%\resources\nx.ico" ^
  --version-file "%BUILD_ROOT%\resources\version.txt" ^
  --paths "%CD%\src" ^
  --additional-hooks-dir "%CD%\tools\hooks" ^
  --add-data "%BUILD_ROOT%\resources\panel.html;." ^
  --add-data "%BUILD_ROOT%\resources\nx.ico;." ^
  --add-data "%BUILD_ROOT%\resources\nx-light.ico;." ^
  --add-data "%BUILD_ROOT%\resources\nx-dark.ico;." ^
  --add-data "%BUILD_ROOT%\resources\switch_account.ps1;." ^
  --add-data "%BUILD_ROOT%\resources\remote-mobile;remote-mobile" ^
  --add-data "%BUILD_ROOT%\resources\continue_in_desktop.ps1;." ^
  --add-data "%BUILD_ROOT%\resources\uninstall.ps1;." ^
  --add-data "%BUILD_ROOT%\resources\ChatGPTnx.Update.exe;." ^
  --add-data "%BUILD_ROOT%\resources\ChatGPTnx.Backdrop.dll;." ^
  %CAPTURE% %RTC% --hidden-import websockets.speedups ^
  --distpath "%BUILD_ROOT%\dist" --workpath "%BUILD_ROOT%\work" ^
  --specpath "%BUILD_ROOT%\spec" src\chatgptnx.py
if errorlevel 1 exit /b 1
"%NX_PYTHON%" -B tools\build_wrapper.py
if errorlevel 1 exit /b 1
if defined NX_KEEP_EXE_IN_BUILD exit /b 0
copy /Y "%BUILD_ROOT%\dist\ChatGPTnx.exe" "ChatGPTnx.exe" 1>%SystemRoot%\System32\NUL 2>&1
if errorlevel 1 (
  echo New EXE built at _wip\build\dist\ChatGPTnx.exe, but the running formal EXE is locked and was not replaced.
  echo After replacement, launch start.cmd or double-click ChatGPTnx.exe.
  exit /b 2
)
echo Built ChatGPTnx.exe. Temporary build files are under _wip\build.
