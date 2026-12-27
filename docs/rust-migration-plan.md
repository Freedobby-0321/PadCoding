# PadCoding Rust 전환: 타당성 검토와 설계

작성일: 2026-12-27 · 기준 커밋: `eccfa12` · 상태: **0~4단계 구현, 5단계(전환) 전**

## 0. 진행 상황

범위는 서버와 트레이 앱, 배포는 GitHub Releases로 정했습니다.

| 단계 | 상태 | 확인한 방법 |
|---|---|---|
| 0. 적합성 시험 | 완료 | `tests/conformance`. Node 서버와 Rust 서버가 같은 시험을 통과 |
| 1. 실기 확인 | Windows 완료, **실제 태블릿 남음** | CI의 Windows에서 PowerShell과 Claude Code 첫 화면 확인. Linux의 proot 안에서 적합성 시험 전부 통과 |
| 2. `padcoding-core` | 완료 | 적합성 시험, 단위 시험 |
| 3. CLI와 Termux | 완료, **태블릿 설치 시험 남음** | Linux x64·arm64, Windows x64 빌드와 시험 |
| 4. Tauri 트레이 앱 | 완료 | `tests/desktop`: CI의 Windows에서 Electron 1.0 설치본 위에 설치. 로그인, 터널 토큰, 자동 시작이 넘어오고 창과 터미널이 동작 |
| 5. 전환 | 남음 | 써 본 뒤 Node/Electron 코드 제거 |

아래는 처음 설계입니다. 구현하면서 달라진 점은 이렇습니다.
- 폴더 정렬은 `icu_collator` 대신 짧은 정렬 규칙을 직접 썼습니다(기호, 숫자, 한글, 영문 순, 대소문자 무시, 숨김 폴더는 뒤).
- 재생 버퍼 상한은 바이트가 아니라 전과 같은 UTF-16 단위로 셉니다.
- "10분에 5번 오류면 종료" 규칙은 없앴습니다. Rust에서는 오류가 그 연결이나 세션 하나에서 끝납니다.
- `portable-pty`는 Windows에서 커서 위치를 묻고 답을 기다립니다. 보는 화면이 없으면 멈추므로 서버가 직접 답합니다.
- 자동 시작, 암호화, 메시지 상자는 Tauri 플러그인 대신 Windows API를 직접 씁니다(이전 등록을 넘겨받기 위해).
- 창을 닫으면 숨기지 않고 없앱니다. 트레이에만 있을 때 WebView2 프로세스가 남지 않습니다.
- 웹 화면은 5단계 전까지 `server/public`에 두고 두 서버가 함께 씁니다.

크기는 설치 파일이 약 136 MB에서 6 MB로 줄었습니다(CI에서 만든 파일 기준).

## 1. 결론

**서버와 Windows 트레이 앱은 Rust로 전부 옮길 수 있고, 옮길 이득도 있습니다. 화면(JS)과 Android 앱(Kotlin)은 그대로 두는 것을 권장합니다.**

| 영역 | 현재 | 줄 수 | 판정 | 전환 후 |
|---|---|---:|---|---|
| 서버 (`server/server.js`, `server/lib/`) | Node.js | 1,574 | 전환 | Rust 라이브러리 + CLI |
| 트레이 앱 (`desktop/main.js`, `preload.cjs`) | Electron | 451 | 전환 | Tauri 2 |
| 빌드 스크립트 (`desktop/scripts/`) | Node.js | 165 | 대부분 제거 | Cargo / Tauri 번들러 |
| 웹 화면 (`server/public/app.js`), 트레이 화면 (`desktop/ui/renderer.js`) | JS | 797 | **유지** | 그대로 (트레이는 연결 코드만 교체) |
| Android 앱 (`app/`) | Kotlin | 812 | **유지** | 그대로 |

**유지를 권장하는 이유**
- **웹 화면**: 핵심이 xterm.js이고, 브라우저에서 이를 대신할 검증된 Rust 터미널이 없습니다. WASM으로 옮겨도 xterm.js를 JS로 불러야 합니다.
- **Android 앱**: 거의 전부가 Android API 호출입니다(WebView, 키스토어, 포그라운드 서비스, 알림, ML Kit QR 스캔). Rust로 써도 JNI나 Kotlin 플러그인이 다시 필요해서 언어만 하나 늘어납니다. Rust로 뺄 만한 순수 로직은 `ServerStore.kt`의 주소 판별 정도이고, 이미 단위 테스트가 있습니다.

**얻는 것**
- Termux 설치에서 Node.js, `build-essential`, `python3`, node-pty 직접 빌드가 빠집니다. 지금 가장 깨지기 쉬운 단계입니다.
- PC에서 `node_modules`와 Node 설치가 필요 없습니다. CLI가 파일 하나가 됩니다.
- 트레이 앱에서 Chromium과 Node가 빠집니다(Windows의 WebView2 사용).

**얻지 못하는 것**: 터미널 반응 속도는 거의 그대로일 것입니다. 병목은 네트워크와 xterm.js 렌더링입니다.

## 2. 확인한 것과 확인하지 못한 것

저장소 밖에 작은 시험 프로그램(axum + portable-pty)을 만들어 확인했습니다.

| 항목 | 결과 |
|---|---|
| PTY 실행, 크기 변경, 종료 코드 전달 | 통과 (Linux x64) |
| 7바이트씩 읽어 한글이 중간에 잘리는 상황 | 200줄 모두 정상, 깨진 글자 없음 |
| 다시 연결할 때 화면 재생 | 원본과 일치 |
| WebSocket 응답의 `Set-Cookie`, 종료 코드 `4000` | 통과 |
| TOTP 계산 | RFC 4226 시험값 1개 일치 |
| 정적 단일 파일 빌드 | x64 2.1 MB, arm64 1.9 MB (화면 에셋 제외) |
| 시작 직후 메모리(RSS) | 시험 프로그램 2.1 MB, 현재 Node 서버 63.7 MB (**기능 차이가 커서 참고용**) |
| Windows 타깃 컴파일 검사 (PTY, Tauri 2 트레이·알림·자동 시작·단일 실행) | 통과 (**컴파일만**) |

**아직 확인하지 못한 것** (Windows PC나 태블릿 필요)
- Windows ConPTY에서 PowerShell과 Claude Code의 실제 동작
- Termux(proot) 안에서 arm64 바이너리 실행
- Electron이 암호화한 터널 토큰을 Rust에서 읽기
- 기존 설치본 위에 새 설치본을 올리는 동작

첫 번째가 실패하면 계획 전체가 흔들리므로 **1단계에서 먼저 확인합니다.**

## 3. 목표 구조

```
Cargo.toml                    워크스페이스
crates/
  padcoding-core/             서버 본체 (UI·콘솔을 모름)
    src/lib.rs                PadServer: start / stop / lan_urls / is_busy / 이벤트 구독
    src/http.rs               라우팅, 보안 헤더, 로그인 화면, 정적 파일
    src/origin.rs             외부 접속 판별, 클라이언트 IP, Origin 검사 (순수 함수)
    src/ws.rs  src/sse.rs     터미널 스트림, 알림 스트림
    src/session.rs            PTY, 재생 버퍼, 작업 완료 감지
    src/osc.rs                OSC 9/777, 벨 판별 (순수 함수)
    src/auth.rs  src/totp.rs  토큰, 기기, 2단계 인증, 무차별 대입 차단
    src/tunnel.rs             cloudflared 관리
    src/store.rs              원자적 저장, 손상 파일 보관
    web/                      index.html, app.js, style.css, vendor/ (바이너리에 포함)
  padcoding-server/           CLI (server.js 대체)
desktop/
  src-tauri/                  트레이 앱 (main.js 대체, core를 직접 링크)
  ui/                         기존 화면 + pad-bridge.js (preload.cjs 대체)
tests/conformance/            Node와 Rust 서버에 똑같이 돌리는 블랙박스 시험
app/                          변경 없음
```

### 라이브러리

| 현재 | 전환 후 |
|---|---|
| `http`, `ws` | `axum` 0.8 (hyper, tokio) |
| `node-pty` | `portable-pty` 0.9 |
| `qrcode` | `qrcode` 0.15 |
| `crypto` | `sha2`, `hmac`, `sha1`, `subtle`, `getrandom` |
| Electron | `tauri` **2.x** + single-instance, notification, autostart, dialog 플러그인 |
| `powerSaveBlocker` | Windows 전원 API (`windows` 크레이트) |
| `safeStorage` | DPAPI 직접 호출 (`windows` 크레이트) |

Tauri 3은 현재 알파라서 쓰지 않습니다. `Cargo.lock`은 커밋합니다.

### 동시성
- 세션마다 PTY 읽기 스레드 1개, 종료 대기 스레드 1개를 둡니다. 나머지는 tokio 작업입니다.
- 재생 버퍼 추가와 전송은 같은 잠금 안에서 합니다. 새 접속도 같은 잠금 안에서 버퍼 복사와 구독을 함께 해서 출력이 빠지거나 겹치지 않습니다.
- **느린 클라이언트**: 전송 대기열에 상한을 둡니다. 넘치면 출력을 건너뛰지 않고 `4000`이 아닌 코드로 끊습니다. 클라이언트가 다시 연결하며 버퍼 전체를 재생하므로 화면이 깨지지 않습니다. (지금은 메모리에 무제한으로 쌓입니다.)
- 인증 상태는 잠금 하나로 보호하고, 디스크 쓰기 중에 비동기 작업을 막지 않게 합니다.
- 기기 해제는 해당 연결의 취소 토큰을 직접 부릅니다. 유실될 수 있는 이벤트 채널에 맡기지 않습니다.

## 4. 바뀌면 안 되는 것

기존 Android 앱과 로그인한 기기가 업데이트 없이 계속 동작해야 합니다.

- **HTTP**: 경로, 상태 코드, JSON 필드 이름, `/?token=` 로그인과 303 이동, 쿠키 이름 `pc_sid_<포트>`와 속성, 보안 헤더
- **WebSocket**: `/ws?session=`, 메시지 `i` `r` `o` `x`, 종료 코드 `4000`, 최대 256 KB, 30초 ping
- **SSE**: `notify`, `sessions` 이벤트, 25초 ping
- **파일** (`~/.padcoding`): `token`, `devices.json`, `totp.json`, `desktop.json`, `audit.log`, `public-url`, `tunnel-<포트>.pid`
- **환경 변수와 인자**: README의 표 전부
- **보안 규칙**: 외부 접속 판별, 터널이 켜진 동안의 2단계 인증, 차단 횟수와 시간, 코드 재사용 거부, Origin 검사

## 5. 옮길 때 틀리기 쉬운 곳

| 곳 | 문제 | 대응 |
|---|---|---|
| ConPTY 종료 감지 | Windows에서는 셸이 끝나도 읽기가 끝나지 않을 수 있음 | 프로세스 종료를 따로 기다림. 남은 출력을 잠시 받은 뒤 닫음 |
| Unix 종료 감지 | 백그라운드 자식이 PTY를 잡고 있으면 읽기가 안 끝남 | 남은 출력을 기다리는 시간에 상한 |
| 정규식 | Rust `regex`에는 전방 탐색 `(?!…)`이 없음 (OSC, 터널 주소에서 사용) | 작은 파서로 작성하고 단위 시험 |
| 글자 수 | JS 길이는 UTF-16 단위, Rust는 바이트 | 버퍼 상한을 바이트로 새로 정의. 자를 때 글자 경계 확인 |
| 폴더 정렬 | `localeCompare`의 한글·대소문자 순서 | `icu_collator`로 비교 |
| Windows 경로 | `canonicalize`가 `\\?\C:\…`를 돌려줌 | `std::path::absolute` 사용 |
| 큰 요청 거부 | 413을 보내기 전에 끊으면 클라이언트는 연결 끊김만 봄 | 지금처럼 일부를 읽어 버린 뒤 닫음. 적합성 시험에 포함 |
| 예외 처리 | 지금은 예외가 나도 세션을 살려 둠 | `panic = "unwind"` 유지, 작업 단위로 격리, 10분에 5번이면 종료 |
| cloudflared 종료 | Rust의 `kill()`은 Unix에서 SIGKILL | SIGTERM 먼저 |
| 콘솔 창 | 트레이 앱에서 자식 실행 시 검은 창이 뜸 | `CREATE_NO_WINDOW` |
| 절전 방지 | `SetThreadExecutionState`는 호출한 스레드에 묶임 | 전용 스레드 또는 `PowerCreateRequest` |
| 남은 터널 정리 | 부모 이름을 `node\|electron\|padcoding`으로 확인 | 새 실행 파일 이름도 `padcoding`으로 시작. 전환기에는 이전 이름도 인정 |

## 6. 단계

각 단계는 따로 병합할 수 있고, 5단계 전까지 Node/Electron 버전이 계속 정식 버전입니다.

**0단계: 적합성 시험.** 지금 서버에는 자동 시험이 없습니다. 4장의 동작을 HTTP/WebSocket으로만 확인하는 시험을 만들고 **현재 Node 서버에서 먼저 통과**시킵니다. 인증, 차단, 외부 접속 판별을 가장 촘촘히 다룹니다.
- 완료 기준: Node 서버에서 전부 통과, CI에서 자동 실행

**1단계: Windows·Termux 실기 확인.** PTY만 있는 작은 프로그램으로 ConPTY(PowerShell, Claude Code, 한글, 크기 변경, 종료)와 proot 실행을 확인합니다.
- 완료 기준: 두 환경에서 Claude Code 대화가 정상. **실패하면 여기서 멈추고 PTY 라이브러리를 다시 고릅니다.**

**2단계: `padcoding-core`.** 순서는 `totp`/`osc`/`origin` → `store`/`auth` → `session` → `http`/`ws`/`sse` → `tunnel`. 순수 함수는 Node와 결과를 대조합니다.
- 완료 기준: 0단계 시험을 Rust 서버가 통과. Node가 만든 `~/.padcoding`을 그대로 읽어 기존 로그인 유지

**3단계: CLI와 Termux.** `padcoding-server`를 만들고 GitHub Actions에서 Windows x64, Linux x64, Linux arm64(정적)를 빌드합니다. `setup-termux.sh`는 체크섬을 확인한 바이너리를 받게 바꿉니다. `start-pc*.bat`도 바꿉니다.
- 완료 기준: 새 태블릿에서 Node 없이 설치 성공

**4단계: Tauri 트레이 앱.** `pad-bridge.js`가 지금과 같은 `window.pad` 함수를 제공해서 `renderer.js`를 거의 그대로 씁니다. Tauri 권한은 필요한 명령만 엽니다. Windows 러너에서 설치 파일을 빌드합니다.
- 완료 기준: 아래 7장의 업그레이드 시험과 트레이 기능 목록 통과

**5단계: 전환.** 시험판을 써 본 뒤 정식으로 바꾸고, 다음 릴리스에서 Node/Electron 코드를 지우고 README를 고칩니다.
- 되돌리기: 파일 형식이 같으므로 이전 버전을 다시 설치하면 됩니다. 새 형식의 터널 토큰만 다시 입력해야 합니다.

## 7. 트레이 앱 업그레이드

- **고정 터널 토큰**: Electron은 이 값을 순수 DPAPI가 아니라, 앱 데이터의 `Local State`에 있는 키로 암호화하는 것으로 알고 있습니다(실기 확인 필요). 한 번 변환을 시도하고, 안 되면 이미 있는 "토큰을 다시 입력하세요" 흐름을 씁니다. 임시 주소로 조용히 바꾸지 않는 규칙은 지킵니다. 새 값은 별도 필드에 저장해 이전 값을 덮지 않습니다.
- **자동 시작**: 이전 Electron 등록을 지우고 새로 등록합니다. 둘 다 남으면 포트가 충돌합니다.
- **이전 설치본**: 설치 프로그램이 달라 자동으로 교체되지 않습니다. 새 설치 프로그램이 이전 버전을 찾아 제거를 안내합니다.
- **WebView2**: Windows 11에는 있습니다. 없는 Windows 10에는 설치 프로그램이 내려받습니다.
- **알림 이름**: 앱 ID `com.padcoding.desktop`을 유지합니다.
- **SmartScreen 경고**: 서명이 없으면 지금처럼 뜹니다. Rust 전환과는 무관합니다.

## 8. 결정한 것

1. **범위**: 서버와 트레이 앱. Android 앱은 Kotlin 그대로.
2. **4단계까지 진행**: Electron이 Rust 서버를 띄우는 중간 단계는 만들지 않습니다.
3. **Termux 배포**: GitHub Releases. 직접 빌드(`PADCODING_BUILD=1`)도 됩니다.
