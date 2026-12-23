@echo off
chcp 65001 >nul
setlocal EnableExtensions
cd /d "%~dp0"

echo ==========================================================
echo   YiXinScope 编译（桌面端 + CLI + 交易节点，release + CTP）
echo ==========================================================
echo.

set "EXE=src-tauri\target\release\yixin-scope-desktop.exe"
set "CLI_EXE=target\release\yixin-scope.exe"
set "NODE_EXE=target\release\yixin-scope-node.exe"
set "RELEASE_DIR=src-tauri\target\release"
set "CLI_RELEASE_DIR=target\release"
rem 与 YiXinShared/crates/gateway-ctp/build.rs 的默认探测顺序保持一致：
rem %USERPROFILE%\ctp\v6.7.7 -> third_party\ctp
set "CTP_DEFAULT_DIR=%USERPROFILE%\ctp\v6.7.7"
set "CTP_LOCAL_DIR=third_party\ctp"

rem ---- 0. 工具与依赖 ----
where npm >nul 2>&1
if errorlevel 1 (
    echo [错误] 未找到 npm，请先安装 Node.js 18+ 并加入 PATH。
    goto failed
)
where cargo >nul 2>&1
if errorlevel 1 (
    echo [错误] 未找到 cargo，请先安装 Rust 工具链并加入 PATH。
    goto failed
)
rem 前端构建前 sync-shared 需要 YiXinShared 的 ui/src
set "SHARED_UI_ROOT="
if defined YIXIN_SHARED_UI if exist "%YIXIN_SHARED_UI%\registry.ts" set "SHARED_UI_ROOT=%YIXIN_SHARED_UI%"
if not defined SHARED_UI_ROOT if exist "..\YiXinShared\ui\src\registry.ts" set "SHARED_UI_ROOT=..\YiXinShared\ui\src"
if not defined SHARED_UI_ROOT if exist "ui\.shared\ui\src\registry.ts" set "SHARED_UI_ROOT=ui\.shared\ui\src"
if not defined SHARED_UI_ROOT (
    echo [错误] 未找到共享 UI 源码，需要 YiXinShared 的 ui/src。
    echo        请把 YiXinShared 检出到本仓库的上级目录，或设置 YIXIN_SHARED_UI 指向 YiXinShared\ui\src。
    goto failed
)
if not exist "node_modules\.bin\tauri.cmd" (
    echo [准备] 安装根目录依赖 ...
    call npm install
    if errorlevel 1 goto failed
)
if not exist "ui\node_modules\.bin\vite.cmd" (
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

rem ---- 2. CTP SDK：环境变量优先，否则按 build.rs 的默认路径探测 ----
echo [2/6] 检查 CTP SDK ...
if not defined CTP_SDK_INCLUDE if exist "%CTP_DEFAULT_DIR%\." set "CTP_SDK_INCLUDE=%CTP_DEFAULT_DIR%"
if not defined CTP_SDK_INCLUDE if exist "%CTP_LOCAL_DIR%\." set "CTP_SDK_INCLUDE=%CTP_LOCAL_DIR%"
if not defined CTP_SDK_INCLUDE set "CTP_SDK_INCLUDE=%CTP_DEFAULT_DIR%"
if not defined CTP_SDK_LIB_DIR if exist "%CTP_DEFAULT_DIR%\." set "CTP_SDK_LIB_DIR=%CTP_DEFAULT_DIR%"
if not defined CTP_SDK_LIB_DIR if exist "%CTP_LOCAL_DIR%\." set "CTP_SDK_LIB_DIR=%CTP_LOCAL_DIR%"
if not defined CTP_SDK_LIB_DIR set "CTP_SDK_LIB_DIR=%CTP_DEFAULT_DIR%"
if not defined CTP_TRADE_SDK_INCLUDE set "CTP_TRADE_SDK_INCLUDE=%CTP_SDK_INCLUDE%"
if not defined CTP_TRADE_SDK_LIB_DIR set "CTP_TRADE_SDK_LIB_DIR=%CTP_SDK_LIB_DIR%"

rem 库名与 DLL 名同样允许用环境变量覆盖，默认取官方 _se 版本（与 build.rs 一致）
set "CTP_MD_LIB_NAME=thostmduserapi_se"
if defined CTP_SDK_LIB_NAME set "CTP_MD_LIB_NAME=%CTP_SDK_LIB_NAME%"
set "CTP_TRADE_LIB_NAME=thosttraderapi_se"
if defined CTP_TRADE_SDK_LIB_NAME set "CTP_TRADE_LIB_NAME=%CTP_TRADE_SDK_LIB_NAME%"
set "CTP_MD_DLL_NAME=%CTP_MD_LIB_NAME%.dll"
if defined CTP_SDK_DLL_NAME set "CTP_MD_DLL_NAME=%CTP_SDK_DLL_NAME%"
set "CTP_TRADE_DLL_NAME=%CTP_TRADE_LIB_NAME%.dll"
if defined CTP_TRADE_SDK_DLL_NAME set "CTP_TRADE_DLL_NAME=%CTP_TRADE_SDK_DLL_NAME%"

echo        行情 include: %CTP_SDK_INCLUDE%
echo        行情 lib    : %CTP_SDK_LIB_DIR%\%CTP_MD_LIB_NAME%.lib
echo        交易 include: %CTP_TRADE_SDK_INCLUDE%
echo        交易 lib    : %CTP_TRADE_SDK_LIB_DIR%\%CTP_TRADE_LIB_NAME%.lib

if not exist "%CTP_SDK_INCLUDE%\ThostFtdcMdApi.h" (
    echo.
    echo [错误] 行情头文件目录缺少 ThostFtdcMdApi.h：%CTP_SDK_INCLUDE%
    echo        请检查 CTP_SDK_INCLUDE。
    goto failed
)
if not exist "%CTP_TRADE_SDK_INCLUDE%\ThostFtdcTraderApi.h" (
    echo.
    echo [错误] 交易头文件目录缺少 ThostFtdcTraderApi.h：%CTP_TRADE_SDK_INCLUDE%
    echo        行情与交易是两套 SDK，头文件同名但内容不同，需分别指定 CTP_TRADE_SDK_INCLUDE。
    goto failed
)
if not exist "%CTP_SDK_LIB_DIR%\%CTP_MD_LIB_NAME%.lib" (
    echo.
    echo [错误] 未找到行情库：%CTP_SDK_LIB_DIR%\%CTP_MD_LIB_NAME%.lib
    echo        请检查 CTP_SDK_LIB_DIR / CTP_SDK_LIB_NAME。
    goto failed
)
if not exist "%CTP_TRADE_SDK_LIB_DIR%\%CTP_TRADE_LIB_NAME%.lib" (
    echo.
    echo [错误] 未找到交易库：%CTP_TRADE_SDK_LIB_DIR%\%CTP_TRADE_LIB_NAME%.lib
    echo        请检查 CTP_TRADE_SDK_LIB_DIR / CTP_TRADE_SDK_LIB_NAME。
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
if not exist "%RELEASE_DIR%\%CTP_MD_DLL_NAME%" set "DLL_MISSING=1"
if not exist "%RELEASE_DIR%\%CTP_TRADE_DLL_NAME%" set "DLL_MISSING=1"
if not exist "%CLI_RELEASE_DIR%\%CTP_MD_DLL_NAME%" set "DLL_MISSING=1"
if not exist "%CLI_RELEASE_DIR%\%CTP_TRADE_DLL_NAME%" set "DLL_MISSING=1"
if defined DLL_MISSING (
    echo   [警告] 未在产物目录找到完整 CTP DLL，请检查 build.rs 的拷贝日志。
) else (
    echo   CTP DLL   : %CTP_MD_DLL_NAME% / %CTP_TRADE_DLL_NAME%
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
pause
endlocal
exit /b 1

:end
echo.
pause
endlocal
exit /b 0
