# 서버 적합성 시험

실행 중인 서버를 바깥에서(HTTP, WebSocket, `~/.padcoding` 파일) 확인합니다. Node 서버와 Rust 서버에 같은 시험을 돌려
전환 뒤에도 Android 앱과 로그인한 기기가 그대로 동작하는지 봅니다. Linux/macOS에서 실행합니다(셸 스크립트로 가짜 셸과 cloudflared를 만듭니다).

```sh
npm ci
npm test                                                               # server/server.js (먼저 server에서 npm ci)
PADCODING_TEST_CMD=../../target/debug/padcoding-server npm test        # Rust 서버
```
