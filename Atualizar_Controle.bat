@echo off
cd /d "%~dp0"

:: Verifica se esta rodando como Administrador
net session >nul 2>&1
if %errorlevel% neq 0 (
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    exit /b
)

echo Fechando ControleAndroidTV_Rust.exe...
taskkill /F /IM ControleAndroidTV_Rust.exe >nul 2>&1
timeout /t 1 /nobreak >nul

echo Atualizando executavel...
copy /Y "target\release\controle-android-tv.exe" "ControleAndroidTV_Rust.exe"

if %errorlevel% equ 0 (
    echo.
    echo Executavel atualizado com sucesso! Abrindo aplicativo...
    start "" "ControleAndroidTV_Rust.exe"
) else (
    echo.
    echo Falha ao copiar o executavel. Verifique se o build release existe.
)

timeout /t 2 /nobreak >nul
