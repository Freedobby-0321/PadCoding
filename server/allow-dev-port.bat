@echo off
chcp 65001 >nul
:: 관리자 권한으로 실행하세요 (우클릭 > 관리자 권한으로 실행)
:: 사용법:  allow-dev-port.bat 3000        (개발 서버 포트 하나를 엽니다)
::         allow-dev-port.bat 3000 remove (그 규칙을 지웁니다)
:: 태블릿이 PC의 개발 서버(웹/API 등)를 열어 볼 수 있도록 Windows 방화벽에서 포트를 엽니다.
:: allow-firewall.bat(7681)과 같은 범위(같은 서브넷, Tailscale 대역 100.64.0.0/10)에서 온 접속만 받습니다.
if "%~1"=="" (echo 사용법: allow-dev-port.bat 포트번호 [remove] & pause & exit /b 1)
echo %~1| findstr /r "^[0-9][0-9]*$" >nul || (echo 포트는 숫자여야 합니다. & pause & exit /b 1)
netsh advfirewall firewall delete rule name="PadCoding dev %~1" >nul 2>&1
if /i "%~2"=="remove" (echo %~1 포트 규칙을 지웠습니다. & pause & exit /b 0)
netsh advfirewall firewall add rule name="PadCoding dev %~1" dir=in action=allow protocol=TCP localport=%~1 profile=private,domain remoteip=localsubnet,100.64.0.0/10
if errorlevel 1 (echo 실패: 관리자 권한으로 다시 실행하세요.) else (echo %~1 포트를 열었습니다. 다 쓴 뒤에는 "allow-dev-port.bat %~1 remove"로 닫으세요.)
pause
