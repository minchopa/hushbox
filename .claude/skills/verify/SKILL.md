---
name: verify
description: Hushbox가 실제로 동작하는지 확인한다. 빌드하고, 격리해서 실행하고, 이상한 입력·중단·경계값으로 망가뜨려 본 뒤 결과를 보고한다. 코드를 고친 뒤, 커밋이나 완료 보고 전에 쓴다.
---

# Hushbox 확인

목표는 "테스트가 통과했다"가 아니라 "실행해 보니 된다"를 보이는 것이다. 확인하다 찾은 버그는 고치지 말고 보고한다(고치라는 요청이면 고친 뒤 처음부터 다시 한다). 명령은 저장소 루트, Linux 기준이다.

## 안전
- 앱은 아래 스크립트로 실행한다. 임시 폴더, 가짜 메일, 별도 화면을 쓰므로 설치된 Hushbox와 실제 메일에 닿지 않는다.
- `hushbox-viewer`나 `hushbox-daemon`을 그냥 실행하지 않는다. 실제 설정과 로그인 세션을 쓴다.
- 프로세스는 기록해 둔 PID로만 끝낸다. `pkill -f hushbox`는 이 폴더에서 도는 다른 작업까지 끝낸다.

## 1. 빌드와 테스트
다른 무거운 빌드가 돌고 있으면 끝난 뒤에 한다. 이 컴퓨터에 빌드용 공용 잠금이 있으면 그것을 쓴다.

```bash
cargo test --workspace --locked -j 2
cargo build --workspace --locked -j 2            # 창 확인용 debug
cargo build --release --workspace --locked -j 2  # 배포되는 것과 같은 빌드
```

데몬에 GUI 라이브러리가 섞이지 않았는지 본다. 두 명령 모두 아무것도 출력하지 않아야 한다.

```bash
cargo tree -p hushbox-daemon | grep -Ei '(^|[ /])(gtk|gdk|glib|webkit2gtk|tauri|tao|wry)(-| |$)'
ldd target/release/hushbox-daemon | grep -Ei 'gtk|webkit|gallium|LLVM'
```

## 2. 실행하고 망가뜨리기
서로 독립이라 동시에 돌려도 된다. 각각 1분 안에 끝난다.

```bash
.claude/skills/verify/smoke.sh          # release 데몬: 실행, 메모리, 이상한 IPC 입력, 강제 종료, 잘못된 설정
.claude/skills/verify/windows.sh        # debug 창: 열기, 닫기, 메모리 회수, 강제 종료, 설정 창, 메일 링크
.claude/skills/verify/notify.py         # debug: 새 메일 알림 내용, 알림 클릭, 받은편지함 창, 설정의 시험 단추
.claude/skills/verify/inbox.sh          # GNOME Wayland: 받은편지함 창의 시간과 메모리, 독, 강제 종료, 멈춘 데몬
.claude/skills/verify/look.py 폴더      # debug: 모든 창의 그림(어두운·밝은 테마, 좁은·넓은 창, 새 메일, 빈 목록)
.claude/skills/verify/signin.py         # release 창: 가짜 Google과 가짜 회사 로그인, 메일 링크로 악용
```

- `FAIL`이 하나라도 있으면 원인을 찾아 보고한다.
- `windows.sh`, `notify.py`, `look.py`가 마지막에 알려 주는 임시 폴더의 그림을 직접 열어 본다. 오류 화면이 뜨거나 글자가 깨져도 스크립트는 통과한다. 본 뒤 지운다.
- `Xvnc`나 `python3-gi`가 없으면 `windows.sh`와 `notify.py`는, `Xvnc`나 `bwrap`이 없으면 `signin.py`는, `gnome-shell`이 없으면 `inbox.sh`는 돌지 않는다. 실제 화면으로 대신하지 말고 "확인하지 못함"에 적는다.

## 3. 바꾼 곳을 직접 망가뜨리기
스크립트는 늘 같은 것만 본다. 이번에 바꾼 동작마다 아래에서 맞는 것을 골라 하나 이상 새로 해 본다. 스크립트의 격리 방법(임시 폴더, `--mock`)을 그대로 쓴다.

- **이상한 입력:** 빈 값, 아주 긴 값, 한글과 제어문자, 틀린 형식, 순서가 뒤바뀐 메시지
- **중단:** 저장·내려받기·창 열기 도중에 `kill -9`, 같은 동작 두 번 연속, 네트워크 끊김
- **경계값:** 0, 1, 최댓값과 그 하나 위, 계정 0개·1개·10개

업데이트 코드를 바꿨으면 `cargo test -p hushbox-update --locked -j 2`가 교체와 되돌리기 중단을 다룬다. 실제 릴리스 서버로 시험하지 않는다.

## 4. 보고
네 가지를 모두 적는다. 실행하지 않은 것을 된다고 쓰지 않는다.

1. **실행한 것:** 명령과 결과(테스트 수, 메모리, 실패 수)
2. **망가뜨려 본 것:** 무엇을 했고 앱이 어떻게 반응했는지
3. **찾은 문제:** 다시 일으키는 방법, 기대한 것, 실제로 일어난 것
4. **확인하지 못한 것과 이유:** 보통 실제 Google 로그인과 메일, 실제 트레이와 알림 클릭, Windows, 실제 업데이트 설치
