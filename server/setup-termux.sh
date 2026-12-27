#!/data/data/com.termux/files/usr/bin/bash
# PadCoding: 태블릿 안에서 Claude Code를 실행하기 위한 1회 설치 스크립트 (Termux에서 실행)
#
# Claude Code는 Android용 빌드가 없어서, Termux 안에 Ubuntu(proot-distro)를 깔고
# 그 안에서 Claude Code와 PadCoding 서버를 실행합니다.
set -e
SRC="$(cd "$(dirname "$0")" && pwd)"

echo "== 1/3 Termux 패키지 설치 =="
export DEBIAN_FRONTEND=noninteractive
APT_OPTS="-o Dpkg::Options::=--force-confnew -o Dpkg::Options::=--force-confdef"
pkg update -y
pkg upgrade -y $APT_OPTS
pkg install -y $APT_OPTS proot-distro

echo "== 2/3 Ubuntu 설치 (몇 분 걸립니다) =="
if proot-distro login ubuntu -- true >/dev/null 2>&1; then
  echo "(Ubuntu가 이미 설치되어 있습니다)"
else
  proot-distro install ubuntu
fi

echo "== 3/3 Ubuntu 안에 Claude Code, PadCoding 서버 설치 =="
# 서버는 GitHub Releases에서 받은 실행 파일 하나입니다 (체크섬 확인).
#   PADCODING_VERSION=v1.1.0   특정 버전을 받습니다 (기본: 최신)
#   PADCODING_BUILD=1          받지 않고 이 저장소의 코드로 직접 빌드합니다 (Rust 설치, 오래 걸림)
proot-distro login ubuntu --bind "$SRC/..:/mnt/padcoding-src" -- env \
  PADCODING_VERSION="${PADCODING_VERSION:-}" PADCODING_BUILD="${PADCODING_BUILD:-}" bash -e -c '
  export DEBIAN_FRONTEND=noninteractive
  apt-get update
  apt-get install -y curl ca-certificates git locales
  mkdir -p /opt/padcoding
  work=$(mktemp -d)
  trap "rm -rf \"$work\"" EXIT

  if [ -n "$PADCODING_BUILD" ]; then
    apt-get install -y build-essential
    [ -x "$HOME/.cargo/bin/cargo" ] || curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
    "$HOME/.cargo/bin/cargo" build --locked --release -p padcoding-server \
      --manifest-path /mnt/padcoding-src/Cargo.toml --target-dir "$HOME/.cache/padcoding-target"
    cp "$HOME/.cache/padcoding-target/release/padcoding-server" "$work/new"
  else
    case "$(uname -m)" in
      aarch64) name=padcoding-server-linux-arm64 ;;
      x86_64) name=padcoding-server-linux-x64 ;;
      *) echo "이 기기($(uname -m))용 실행 파일이 없습니다. PADCODING_BUILD=1 로 다시 실행하세요."; exit 1 ;;
    esac
    base=https://github.com/WindowHyun/PadCoding/releases
    if [ -n "$PADCODING_VERSION" ]; then url="$base/download/$PADCODING_VERSION"; else url="$base/latest/download"; fi
    if ! curl -fsSL "$url/$name" -o "$work/$name" || ! curl -fsSL "$url/SHA256SUMS" -o "$work/SHA256SUMS"; then
      echo "서버를 내려받지 못했습니다 ($url). 인터넷 연결을 확인하거나 PADCODING_BUILD=1 로 다시 실행하세요."
      exit 1
    fi
    (cd "$work" && grep " $name\$" SHA256SUMS | sha256sum -c -) || { echo "내려받은 파일이 손상되었습니다."; exit 1; }
    mv "$work/$name" "$work/new"
  fi
  chmod 755 "$work/new"
  "$work/new" --version
  mv -f "$work/new" /opt/padcoding/padcoding-server
  # 이전(Node.js) 버전이 두고 간 파일
  rm -rf /opt/padcoding/node_modules /opt/padcoding/lib /opt/padcoding/public
  rm -f /opt/padcoding/server.js /opt/padcoding/package.json /opt/padcoding/package-lock.json

  if ! command -v claude >/dev/null && [ ! -x "$HOME/.local/bin/claude" ]; then
    curl -fsSL https://claude.ai/install.sh | bash
  fi
  grep -q "local/bin" ~/.bashrc 2>/dev/null || echo "export PATH=\"\$HOME/.local/bin:\$PATH\"" >> ~/.bashrc
  grep -q "local/bin" ~/.profile 2>/dev/null || echo "export PATH=\"\$HOME/.local/bin:\$PATH\"" >> ~/.profile
'

cp "$SRC/start-termux.sh" "$HOME/padcoding-start.sh"
chmod +x "$HOME/padcoding-start.sh"
echo
echo "설치가 끝났습니다. 서버를 켜려면:  ~/padcoding-start.sh"
