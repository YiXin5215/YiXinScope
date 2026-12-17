@echo off
chcp 65001 >nul
setlocal EnableExtensions
cd /d "%~dp0"

echo ==========================================================
echo   YiXinScope 编译（桌面端 + CLI + 交易节点，release + CTP）
echo ==========================================================
echo.

rem ---- 0. 工具与依赖 ----
where npm >nul 2>&1
if errorlevel 1 (
    echo [错误] 未找到 npm，请先安装 Node.js 18+ 并加入 PATH。
    goto failed
)
if not exist "node_modules\@tauri-apps\cli" (
    echo [准备] 安装根目录依赖 ...
    call npm install
    if errorlevel 1 goto failed
)
if not exist "ui\node_modules" (
    echo [准备] 安装前端依赖 ...
    call npm --prefix ui install
    if errorlevel 1 goto failed
)

rem ---- 1. 先关掉正在运行的程序，避免 exe 被占用导致链接失败 ----
echo [1/6] 关闭正在运行的程序 ...
taskkill /IM yixin-scope-desktop.exe /F >nul 2>&1
taskkill /IM yixin-scope.exe /F >nul 2>&1
taskkill /IM yixin-scope-node.exe /F >nul 2>&1
ping -n 2 127.0.0.1 >nul

rem ---- 2. CTP SDK 路径：已设置环境变量则以你的为准 ----
if not defined CTP_SDK_INCLUDE set "CTP_SDK_INCLUDE=%USERPROFILE%\ctp\v6.7.7"
if not defined CTP_SDK_LIB_DIR set "CTP_SDK_LIB_DIR=%USERPROFILE%\ctp\v6.7.7"
if not defined CTP_TRADE_SDK_INCLUDE set "CTP_TRADE_SDK_INCLUDE=%CTP_SDK_INCLUDE%"
if not defined CTP_TRADE_SDK_LIB_DIR set "CTP_TRADE_SDK_LIB_DIR=%CTP_SDK_LIB_DIR%"

echo [2/6] CTP SDK
echo        行情 include: %CTP_SDK_INCLUDE%
echo        行情 lib    : %CTP_SDK_LIB_DIR%
echo        交易 include: %CTP_TRADE_SDK_INCLUDE%
echo        交易 lib    : %CTP_TRADE_SDK_LIB_DIR%

set "CTP_MISSING="
if not exist "%CTP_SDK_INCLUDE%\ThostFtdcMdApi.h" set "CTP_MISSING=1"
if not exist "%CTP_TRADE_SDK_INCLUDE%\ThostFtdcTraderApi.h" set "CTP_MISSING=1"
if not exist "%CTP_SDK_LIB_DIR%\thostmduserapi_se.lib" set "CTP_MISSING=1"
if not exist "%CTP_TRADE_SDK_LIB_DIR%\thosttraderapi_se.lib" set "CTP_MISSING=1"
if defined CTP_MISSING (
    echo.
    echo [错误] CTP SDK 文件不完整。
    echo        请把 CTP 6.7.7 SDK 放到 %USERPROFILE%\ctp\v6.7.7，
    echo        或在运行前设置 CTP_SDK_INCLUDE / CTP_SDK_LIB_DIR /
    echo        CTP_TRADE_SDK_INCLUDE / CTP_TRADE_SDK_LIB_DIR 环境变量。
    goto failed
)

rem ---- 3. 编译前端 + release 可执行文件（--no-bundle 不打包安装包）----
echo [3/6] 开始编译桌面端（首次或依赖变更时较慢）...
call npm run build -- --no-bundle --features custom-protocol,ctp
if errorlevel 1 goto failed

rem ---- 4. 编译命令行（根工作区独立 target，不影响桌面端）----
echo [4/6] 编译命令行 yixin-scope ...
cargo build --release -p yixin-scope-cli
if errorlevel 1 goto failed

rem ---- 5. 编译交易节点（同一份 CTP SDK；拷到节点机单独运行）----
echo [5/6] 编译交易节点 yixin-scope-node ...
cargo build --release -p yixin-scope-node --features ctp
if errorlevel 1 goto failed

rem ---- 6. 校验产物 ----
set "OUT=src-tauri\target\release"
set "EXE=%OUT%\yixin-scope-desktop.exe"
set "CLI_EXE=target\release\yixin-scope.exe"
set "NODE_EXE=target\release\yixin-scope-node.exe"
if not exist "%EXE%" (
    echo [错误] 编译结束但未找到 %EXE%
    goto failed
)
if not exist "%CLI_EXE%" (
    echo [错误] 编译结束但未找到 %CLI_EXE%
    goto failed
)
if not exist "%NODE_EXE%" (
    echo [错误] 编译结束但未找到 %NODE_EXE%
    goto failed
)

echo.
echo [6/6] 编译产物
for %%f in ("%EXE%") do (
    echo   桌面端    : %%~ff
    echo   生成时间  : %%~tf   大小: %%~zf 字节
)
for %%f in ("%CLI_EXE%") do (
    echo   命令行    : %%~ff
    echo   生成时间  : %%~tf   大小: %%~zf 字节
)
for %%f in ("%NODE_EXE%") do (
    echo   交易节点  : %%~ff
    echo   生成时间  : %%~tf   大小: %%~zf 字节
)
set "DLL_MISSING="
if not exist "%OUT%\thostmduserapi_se.dll" set "DLL_MISSING=1"
if not exist "%OUT%\thosttraderapi_se.dll" set "DLL_MISSING=1"
if defined DLL_MISSING (
    echo   [警告] 未在产物目录找到完整 CTP DLL，请检查 build.rs 的拷贝日志。
) else (
    echo   CTP DLL   : thostmduserapi_se.dll / thosttraderapi_se.dll
)

echo.
echo ==========================================================
echo   编译完成
echo ==========================================================
goto end

:failed
echo.
echo ==========================================================
echo   编译失败，请查看上面的错误信息。
echo ==========================================================

:end
echo.
pause
endlocal
