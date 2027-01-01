# DESIGN.md — Hushbox v2 (순수 Rust 데몬 + WebView 자식 분리)

- **개정일**: 2026-12-24 (현재 코드와 다른 곳 정리), 2026-12-23 (설정 창 추가, 12절), 2026-12-17 (v1 2026-12-16 대체)
- **상태**: 0.5.0 코드 기준 문서. 2-프로세스 구조를 채택한다.
- **근거**: 단일 Tauri 프로세스는 창 destroy 후에도 174~214MB가 남았다(GTK/Mesa 상주, WebKitNetworkProcess 잔류). 프로세스를 끝내는 것 말고는 이 메모리를 돌려받을 방법이 없다.
- **표기**: "검증 필요"는 아직 실측하지 않은 가정이다. 데몬 메모리의 25MB와 15MB는 목표이고, 실측값은 11절에 있다.

## 0. 판정 요약
1. 바이너리를 둘로 나눈다. 상주하는 `hushbox-daemon`은 GTK/WebKit/Mesa를 링크하지 않는 순수 Rust이고, `hushbox-viewer`(Tauri v2)는 필요할 때만 떠서 끝나면 프로세스째 종료한다.
2. 유예 타이머와 생명주기는 데몬이 소유한다. viewer는 시키는 대로 숨고, 동기화하고, 종료한다.
3. viewer는 동시에 최대 1개다. 계정 전환은 같은 viewer에서 `/mail/u/<N>/`로 이동하는 것이다(viewer를 다시 띄우지 않는다).
4. IPC는 Unix domain socket / Windows named pipe만 쓴다. loopback TCP는 쓰지 않는다.
5. 데몬은 쿠키를 메모리에만 둔다. 디스크 사본을 따로 만들지 않고, 데몬 재시작 때는 숨김 viewer로 다시 받아온다.
6. 계정은 공유 프로필 하나(`profiles/main`)의 Google 다중 로그인 세션에 들어 있다. 계정별 독립 프로필은 없앴다(아래 「공유 세션과 보안 절충」). Atom 피드 폴링 단일 경로, Safari 계열 UA, 원격 페이지 IPC 권한 없음은 그대로 유지한다.

## 1. 프로세스 경계

| | `hushbox-daemon` | `hushbox-viewer` |
|---|---|---|
| 수명 | 로그인 세션 동안 상주 | 열람·로그인·폴백 조회 때만. 끝나면 exit |
| 책임 | 트레이, 알림, Atom 폴링, 계정/설정, 상태 기계, viewer 실행·감시, IPC 서버 | Gmail WebView 창, 로그인, 내비게이션·다운로드 규칙, 쿠키 추출, 폴백 피드 조회 |
| 금지 | gtk, gdk, glib, webkit2gtk, tauri, tao, wry, winit 의존 | 트레이, 폴링, 알림, 타이머 판단 |
| 프로필 디렉터리 | 만들고 권한만 관리. 내용은 읽지 않는다 | 공유 프로필 `main` 하나만 사용 |

- 데몬은 같은 디렉터리의 `hushbox-viewer`를 `current_exe()` 기준으로 찾는다. 경로 재지정 환경변수는 debug 빌드에서만 허용한다.
- viewer는 데몬이 실행한 경우에만 동작한다. 인자 없이 직접 실행되면 데몬에 `Show`를 보내고 끝난다(데몬이 없으면 데몬을 먼저 띄운다).
- 같은 프로필을 두 프로세스가 동시에 열지 않는다(WebKit 데이터 디렉터리 충돌).
- `hushbox-daemon`은 모르는 옵션, 빠진 값, 빈 값이나 `-`로 시작하는 `--account`, 범위(1~86400) 밖의 `--grace-secs`를 받으면 이유를 표준 오류에 쓰고 종료 코드 2로 끝난다. 입력한 원문은 오류에 싣지 않는다. 업데이트 인계(`--after-update`)에서만 이전 버전이 넘긴 `--grace-secs` 숫자를 그대로 받는다. 거절하면 업데이트가 되돌아가기 때문이다.
- 고아 방지: viewer는 IPC 연결이 끊기면 즉시 종료한다. Linux는 viewer를 별도 프로세스 그룹으로 띄워 종료 시한을 넘기면 그룹째 SIGKILL, Windows는 Job Object(`KILL_ON_JOB_CLOSE`)에 넣는다.

### viewer 실행 모드
- `view --account main`: 창을 보여 준다. 로그인과 계정 추가(Gmail 계정 메뉴의 「다른 계정 추가」)도 이 모드다(별도 로그인 창 없음).
- `fetch --account main`: 창을 보이지 않고 Gmail 엔트리 페이지를 연 뒤 same-origin `fetch(feed, {credentials:'include'})`의 raw text와 쿠키를 데몬에 보내고 종료한다(same-origin fetch 방식. 피드 URL로 직접 이동하지 않는다). 제한 시간 45초.
- `settings --account settings`: 설정 창. Gmail viewer와 별개인 프로세스다(12절).

## 2. 트레이·알림·HTTP 크레이트

| 기능 | Linux | Windows | 비고 |
|---|---|---|---|
| 트레이 | `ksni` (StatusNotifierItem, D-Bus) | `tray-icon` + `muda` | `tray-icon`은 Linux에서 GTK를 끌어오므로 `cfg(windows)`에서만 의존 |
| 알림 | `notify-rust` (zbus 백엔드) | `notify-rust` (WinRT 토스트) | Linux는 `default` 액션으로 클릭 수신 |
| IPC | `tokio` Unix domain socket | `interprocess` named pipe (tokio) | |
| HTTP | `reqwest` (`rustls-tls-native-roots`, default-features 끔) | 동일 | OS 루트 인증서 저장소 사용(TLS 검사 프록시 환경 포함). OpenSSL 미사용 |
| 런타임 | `tokio` `current_thread` | 동일 + 메인 스레드는 Win32 메시지 펌프 | |
| 기타 | `roxmltree`, `serde`, `toml`, `directories`, `zeroize`, `libc` | `windows-sys` | |

- 트레이 메뉴(왼쪽 클릭 이벤트가 없어도 모두 조작 가능): `받은편지함`(왼쪽 클릭과 같다. Windows에서도 왼쪽 클릭은 받은편지함이고 메뉴는 오른쪽 클릭이며, 툴팁에 모든 계정의 안 읽은 수를 적는다), 로그인된 계정마다 `이메일 (안 읽은 수)` 항목(클릭 시 그 계정의 `/mail/u/<N>/`로 열거나 전환), 계정이 없거나 세션을 확인하지 못한 상태(재로그인 필요, 오프라인 등)면 `Gmail 열기`, `지금 확인`, 업데이트가 있으면 그 항목(11절), `설정`(12절), 상태 줄(`절전 중`/`열람 중`/`메일 확인 중`/`여는 중`/`정리 중`/`재로그인 필요`), `종료`. `계정 추가`·`삭제`는 없다. 계정 추가와 제거는 Gmail 자체 계정 메뉴(「다른 계정 추가」, 「로그아웃」)에서 한다. 트레이의 `삭제`는 뺐다. Google 다중 로그인에서는 한 계정만 로그아웃하는 공식 경로가 없고(「로그아웃」은 모든 계정을 로그아웃한다), 트레이에서만 지우면 다음 폴링에서 그 계정이 다시 나타나기 때문이다.
- 아이콘은 바이너리에 내장한 픽스맵 4종(평상시/안 읽음/재로그인 필요/오프라인)이다. 테마 아이콘에 기대지 않는다.
- GNOME에 StatusNotifierWatcher가 없으면(확장 꺼짐) 데몬은 트레이 없이 계속 돈다. 이때는 런처 재실행이 창을 연다.
- 새 메일 알림의 글은 `hushbox-core/src/preview.rs`가 폴링으로 이미 받은 Atom 피드에서 만든다. 추가 요청은 없다. 보낸 사람 40자, 제목 80자, 내용 120자에서 자르고, 한 번에 메일 3통까지 적는다. 내용은 태그와 제어 문자를 뺀 한 줄 글자다. Linux에서 알림 서버가 `body-markup`을 지원하면 본문을 이스케이프한다. 지원 여부는 처음 한 번만 묻는다.
- 알리는 새 메일이 한 통이면 알림을 누를 때 그 계정의 그 메일이 Gmail 창에 열리고(13절 「메일 열기」), 여러 통이면 받은편지함 창(13절)이 열린다. 메시지 id가 없거나 그 계정을 열 수 없으면 받은편지함을 연다. 재로그인 알림을 누르면 Gmail이 열린다.
- 뮤트한 발신자(13절 「발신자 뮤트」)의 메일은 알림을 만들기 전에 뺀다. 건수, 내용, 누를 때의 동작 모두에서 빠지고, 다 빠지면 알림이 없다. 안 읽은 수와 받은편지함 목록에는 남는다.
- 계정에 이름표(13절)가 있으면 알림 제목에 이메일 대신 이름표를 적는다. '내용 숨김'에서는 이름표도 적지 않는다.
- 데몬의 메인 루프는 일정한 간격으로 깨어나지 않는다. 다음 폴링, 유예 만료, viewer 시한, 업데이트 확인 가운데 가장 이른 시각까지 `sleep_until`로 기다리고(기한이 지난 것이 있으면 200ms 뒤, 길어도 60초), IPC·트레이·폴링 결과·자식 프로세스 종료가 오면 바로 깬다. Windows 트레이 스레드는 창 메시지나 데몬의 `WM_APP`이 올 때만 깬다(길어도 60초). Windows에서는 데몬이 시작할 때 AUMID를 등록한다. 토스트 본문을 누른 응답(`Default`)과 단추를 누른 응답(`default`)을 모두 누른 것으로 본다. 토스트 클릭 수신은 실기 검증이 필요하다.
- 데몬 메모리가 M0에서 25MB를 넘으면 순서대로 줄인다: `reqwest`→`ureq`, tokio 제거 후 `ksni` blocking API, 스레드 수 축소.

## 3. IPC와 쿠키 동기화

### 전송과 인증
- Linux: `$XDG_RUNTIME_DIR/hushbox/daemon.sock`. 디렉터리 0700, 소켓 0600, 접속마다 `SO_PEERCRED`로 uid 일치를 확인한다.
- Windows: `\\.\pipe\hushbox-<사용자 SID>`. 현재 사용자만 허용하는 DACL, `PIPE_REJECT_REMOTE_CLIENTS`, `FILE_FLAG_FIRST_PIPE_INSTANCE`. 클라이언트는 접속 뒤 파이프 서버 프로세스의 사용자 SID가 자기와 같은지 확인한다.
- 단일 인스턴스: 소켓/파이프를 잡은 쪽이 데몬이다. 두 번째 실행은 접속해서 `Show`만 보내고 끝난다.
- viewer 인증: 데몬이 실행마다 32바이트 난수 토큰을 만들어 viewer의 stdin으로 넘긴다(argv·환경변수 금지). viewer의 첫 메시지 `Hello`에 토큰이 맞지 않으면 연결을 끊는다. 토큰 없는 연결은 `Show`, `UpdateRequest`, `SettingsRequest`, `ComposeRequest`, `StopRequest`만 보낼 수 있다.
- 프레임: `u32 LE 길이 + JSON(serde)`, 최대 256KiB(길이 헤더로 할당 전에 거절), 프로토콜 버전 필드 포함. 버전이 다르면 거절한다.

### 메시지
```text
viewer → daemon
  Hello{proto, token, account_id, mode}
  Ready                              // mail.google.com 로드 완료
  CookieSync{cookies:[{name,value,domain,path,secure,http_only,expires}], from_fetch}
  WindowHidden | WindowShown
  FeedResult{Ok{xml} | NeedLogin | Error{kind}}
  Exiting{reason}
설정 창 → daemon                   // settings 모드로 인증된 연결만
  WindowHidden | WindowShown
  SettingsLoad | SettingsChange{change} | SettingsCheckUpdate | SettingsInstallUpdate
  SettingsTestNotification           // 가짜 메일로 만든 알림 하나. 인자 없음
  SettingsOpenReleasePage            // 직접 설치할 릴리스 페이지. 인자 없음, 주소는 데몬이 정한다
받은편지함 창 → daemon             // inbox 모드로 인증된 연결만
  InboxOpenMail{account, id} | InboxReply{account, id} | InboxOpenGmail | InboxCloseGmail | InboxRefresh | SettingsRequest
  InboxMute{account, id, domain}     // 그 메일의 발신자(또는 도메인) 알림 끄기. 주소는 데몬이 자기 목록에서 찾는다
daemon → 받은편지함 창
  InboxState{state}                  // 목록 전체. 바뀔 때마다
  Show | Shutdown
daemon → 설정 창
  SettingsState{state}               // 모든 요청의 답이자 값이 바뀔 때의 알림
  Show | Shutdown
daemon → viewer
  HelloAck                           // 토큰 확인 뒤. 설정 창에도 보낸다
  Show{url?}                         // url은 viewer가 허용 목록으로 다시 검증
  SyncCookies
  FetchFeed
  Hide                               // 창을 닫은 것처럼 숨긴다. 초안 창은 두고 앞으로 가져온다
  Shutdown{deadline_ms}
client(두 번째 실행) → daemon
  Show{account_id?}
  UpdateRequest                      // hushbox-daemon --update. 인자 없음, 트레이 업데이트 항목과 같은 동작
  SettingsRequest                    // hushbox-daemon --settings. 인자 없음, 트레이 설정 항목과 같은 동작
  StopRequest                        // hushbox-daemon --quit. 인자 없음, 트레이 종료 항목과 같은 동작
```

### 쿠키 규칙
- 추출 범위: `cookies_for_url("https://mail.google.com/mail/u/0/feed/atom")` 결과만. 다른 도메인 쿠키는 보내지 않는다.
- 추출 시점: `Ready` 직후, 열람 중 10분마다, `WindowHidden` 때, `Shutdown` 처리 직전, 데몬의 `SyncCookies` 요청 때.
- 데몬 보관: 세션 하나의 메모리 jar만. 값은 `zeroize` 래퍼에 담고 `Debug`/`Display`는 이름과 개수만 낸다. 폴링 응답의 `Set-Cookie`는 이 jar에만 반영하고 viewer 프로필에는 되쓰지 않는다.
- viewer는 `cookies_for_url`을 메인 스레드에서 부르지 않는다. Windows에서 이벤트 처리기(페이지 로드, 닫기) 안에서 부르면 WebView2 콜백을 기다리며 영영 돌아오지 않고, 뒤의 쿠키 읽기도 모두 그 뒤에 막힌다. IPC 읽기 스레드도 쿠키 읽기로 막지 않는다. 종료 전 동기화는 2초까지만 기다린다.
- 디스크: 데몬은 쿠키를 저장하지 않는다. OS 키링 암호화 저장은 아직 없다. 데몬이 재시작하면 `fetch` 모드를 한 번 실행해 다시 받는다.
- 프로세스 보호(Linux): 데몬 시작 시 `PR_SET_DUMPABLE=0`, `RLIMIT_CORE=0`.
- 로그: 쿠키·토큰·메일 제목/발신자·피드 본문을 남기지 않는다. 계정은 내부 id로만 적는다. IPC 프레임 덤프 금지.
- 공유 세션과 보안 절충: 모든 계정이 쿠키 저장소 하나(`profiles/main`)를 함께 쓴다. 예전에는 계정마다 프로필이 따로 있어 한 프로필이 새어도 다른 계정은 안전했다. 지금은 프로필 하나나 데몬 jar 하나가 새면 로그인된 모든 계정이 함께 노출된다. 한 계정 페이지의 스크립트도 같은 Google 세션 쿠키 아래에서 돈다(브라우저 다중 로그인과 같은 수준). 대신 계정 추가·전환이 Google 표준 흐름과 같아지고, WebView 프로세스와 디스크 프로필이 하나로 준다. 계정을 서로 격리해야 하면 OS 사용자를 나누는 것이 맞다.
- 남는 한계(숨기지 않는다): WebView(Linux WebKitGTK, Windows WebView2)는 프로필 안에 쿠키를 저장한다. 보호 수단은 사용자 전용 디렉터리(Linux 0700)뿐이며, 같은 사용자 권한의 악성 프로세스는 막지 못한다. 브라우저와 같은 수준이다.

## 4. 상태 기계와 다중 계정

### viewer 슬롯(데몬에 1개)
| 상태 | 이벤트 | 다음 상태 / 동작 |
|---|---|---|
| `Idle`(절전) | 열기 요청(트레이·알림·두 번째 실행) | `Spawning(a)`: viewer `view` 실행, 토큰 전달 |
| `Idle` | 폴백 필요 | `Fetching(a)`: viewer `fetch` 실행 |
| `Spawning(a)` | `Hello` 정상 | `Visible(a)` |
| `Spawning(a)` | 15초 내 `Hello` 없음 / 조기 종료 | kill → `Idle`, 오류 알림 1회 |
| `Visible(a)` | `WindowHidden` | `Grace(a)`: 유예 타이머 시작(기본 10초, 설정 가능) |
| `Visible(a)` / `Grace(a)` | 열기 요청(어느 계정이든) | `Show{url: /mail/u/<N>/}` 전송 → `Visible(a)`, 타이머 취소. 슬롯의 `a`는 늘 공유 프로필 `main`이다 |
| `Grace(a)` | 유예 만료 | `Stopping(a)` |
| `Stopping(a, next?)` | 진입 시 | `Shutdown{5000}` 전송. viewer는 `CookieSync` 후 exit |
| `Stopping` | 종료 확인 | `next` 있으면 `Spawning(next)`, 없으면 `Idle` |
| `Stopping` | 시한 초과 | 프로세스 그룹 kill → 위와 동일 |
| `Fetching(a)` | `FeedResult` 또는 45초 초과 | 결과 반영, 종료 확인 → `Idle`. 대기 중인 열기 요청이 있으면 바로 처리 |
| 모든 상태 | viewer 예기치 않은 종료 | `Idle`. 자동 재실행은 하지 않는다 |
| 모든 상태 | `종료` 메뉴 | viewer에 `Shutdown` → 데몬 exit |

- viewer는 창 닫기(X, `Ctrl+W`)를 종료로 처리하지 않고 창만 숨긴 뒤 `WindowHidden`을 보낸다. 스스로 타이머를 돌리지 않는다.
- 최소화한 창은 열린 창으로 본다. 페이지를 잃지 않고, 최소화 여부를 알려 주지 않는 Wayland에서도 다른 환경과 똑같이 동작한다. 창 상태는 1초마다 확인해 바뀌면 바로 보내고, 15초마다 다시 보낸다. 메시지 하나를 놓쳐도 열린 창이 유예 타이머에 남지 않는다. 데몬은 상태를 바꾸지 않는 반복 메시지를 무시한다. 열려 있는 창은 어떤 타이머로도 숨기거나 끝내지 않는다.
- 열기 요청은 폴백 조회보다 항상 우선한다. `Fetching` 중에 열기 요청이 오면 조회를 끊고 연다.

### 세션 폴링 상태와 계정 찾기
세션(쿠키 jar 하나) 상태: `NoCookies` → `Ok` ↔ `Offline`(네트워크 오류, 지수 백오프 최대 10분) / `Stale`(401·로그인 리다이렉트, 폴백 대기) → `NeedLogin`.
- 폴링 한 번: `/mail/u/0/feed/atom`이 세션 상태(쿠키, 폴백, 오프라인)를 정한다. 이어서 `u/1`, `u/2` …를 차례로 읽는다. 피드 제목의 이메일로 계정을 구분한다. 이미 본 이메일이 다시 나오거나(Gmail은 마지막 계정 뒤 번호에 `u/0` 피드를 준다. 2026-12-21 실측), 로그인 응답이나 HTTP 오류가 나오면 끝이다. 최대 `u/9`까지 본다.
- 끝까지 본 폴링에서 나오지 않은 계정은 Gmail에서 로그아웃된 것으로 보고 트레이에서 뺀다. 네트워크 오류로 중간에 멈춘 폴링에서는 아무 계정도 빼지 않는다.
- 쿠키 동기화가 오면(viewer는 페이지 로드마다 보낸다) 2초 안에 폴링한다. 그래서 Gmail에서 추가한 계정이 곧바로 트레이에 나타난다.
- 주기 기본 60초(설정). 계정마다 첫 성공 폴링은 기준선만 잡고 알리지 않는다. 처음 보는 `entry id`만 알린다. 단, 직전 피드가 20개로 꽉 찼고 그 가장 오래된 항목보다 이전이거나 같은 초의 메일이면 읽은 메일 자리에 올라온 옛 메일로 보고 알리지 않는다. 늦게 도착해 순서가 뒤바뀐 메일은 알린다. 피드 응답은 1MiB까지만 읽고 그보다 크면 실패로 본다. 한 번에 20개가 차면 "새 메일 20개 이상"으로 묶는다.
- `Stale`이 되면: viewer가 살아 있으면 `SyncCookies`/`FetchFeed`를 시키고, 슬롯이 `Idle`이면 `fetch` 모드를 실행한다. 슬롯이 바쁘면 끝날 때까지 미룬다. 폴백(`fetch`)은 `u/0`만 읽는다. 다른 계정은 그 뒤 HTTP 폴링에서 다시 찾는다.
- 폴백은 세션 단위로 최소 15분 간격이다. HTTP 폴링이 되살아나지 않으면 간격을 15분 → 30분 → 60분으로 늘리고, 그 뒤는 60분마다다. HTTP 폴링이 한 번 성공하면 15분으로 되돌린다. 폴백 조회가 연속 3회 실패하면(쿠키 동기화나 HTTP 로그인 응답으로 실패 횟수를 되돌리지 않는다) `NeedLogin`으로 두고 폴링을 멈추며 알림을 1회 낸다. 조용히 실패하지 않는다.
- 계정 이메일은 피드 제목에서 읽는다. 페이지를 긁는 스크립트를 넣지 않는다.

### 계정 관리
- 추가: Gmail 창의 계정 메뉴 → 「다른 계정 추가」. `accounts.google.com/AddSession`과 로그인 흐름은 허용 목록 안이라 앱 안에서 진행된다(2026-12-21 실기에서 AddSession 로그인 페이지가 앱 안에 열림을 확인). 로그인이 끝나 Gmail이 `/mail/u/<N>/`을 열면 쿠키 동기화 → 폴링으로 트레이에 나타난다.
- 제거: Gmail에서 로그아웃하면 다음 폴링에서 트레이에서 빠진다. 트레이에는 추가·삭제 메뉴가 없다.
- 데몬은 계정 목록을 저장하지 않는다. 매번 세션에서 찾는다. 로그에는 이메일 대신 `u/<N>`만 적는다.
- 이전(마이그레이션): 계정별 프로필을 쓰던 설치는 처음 시작할 때 설정의 첫 계정 프로필을 `profiles/main`으로 복사한다. 그 계정은 다시 로그인하지 않아도 된다. 다른 계정은 한 번 「다른 계정 추가」로 다시 로그인해야 한다. 서로 다른 프로필의 Google 로그인 쿠키는 하나의 다중 로그인 세션으로 합칠 수 없기 때문이다. 예전 프로필 폴더는 지우지 않고 `profiles/old/<id>`로 옮긴다. 설정 파일에서 `[[accounts]]`를 지운다.
- 경로: 설정 `~/.config/hushbox/config.toml`(주기, 유예 시간, 업데이트 확인, 알림, 뮤트한 발신자 `mute`, 계정 이름표 `[labels]`. 비밀 없음), 창 위치와 크기 `~/.local/share/hushbox/window.toml`(숫자만), 프로필 `~/.local/share/hushbox/profiles/main/`. Windows는 둘 다 `%APPDATA%\hushbox` 아래다. 개발용 `profiles/`는 계속 `.gitignore` 대상이다.

## 5. viewer 내부 규칙 (v1 유지)
- **UA**: 창은 엔진의 기본 UA를 쓴다(Linux WebKitGTK, Windows WebView2). 버전을 고정하지 않는다. 고정한 `Version/17.0`이 오래되자 Gmail 서버가 「지원되지 않는 브라우저」 띠를 띄웠고, WebKit은 `accounts.google.com`에서 고정값을 무시해 호스트마다 UA가 달랐다. 데몬의 피드 조회만 고정된 Safari 계열 UA를 쓴다. Chrome 위장 금지.
- **IPC 격리**: Gmail 창의 `capabilities`에 권한·`remote.urls` 없음. Gmail 프로세스는 명령을 등록하지도 않는다. 설정 명령은 설정 창의 내장 페이지에만 준다(12절). 원격 페이지는 Tauri 명령을 하나도 부르지 못한다(S3에서 ACL 거부 확인). 데몬과의 통신은 Rust 쪽에서만 한다.
- **주입 스크립트**: 웹 `Notification` 차단 한 가지(중복 알림 방지).
- **내비게이션 허용 목록**: HTTPS이고 명시 목록에 있는 호스트만 앱 안에서 연다. 목록은 `mail.google.com`, `accounts.google.com`, 로그인 리다이렉트용 Google 호스트, Google 국가 도메인의 `accounts.google.<국가>`(패턴이 아닌 명시 목록)다. 나머지와 평문 HTTP는 메일 호스트라도 기본 브라우저로 연다. 예외는 debug 빌드가 쓰는 loopback 모의 서버의 페이지뿐이고, scheme·host·port가 모두 같아야 한다. `google.com/url?q=`는 `q`를 꺼내 외부로.
- **회사 로그인(SAML·OIDC)**: 허용 목록의 예외다. `sign_in.rs`의 상태 기계가 정한다. 상태는 믿지 않음(기본), 시작함(앱이 주소를 열었고 아직 페이지가 뜨지 않음, 60초), 메일 위에서 시작함(같지만 믿지 않는 페이지가 아직 떠 있음, 60초), Google 로그인, 회사 로그인(15분)이다. 앱이 직접 연 주소에서 이어진 상태에서 로그인 요청 주소로 갈 때만 회사 로그인이 되고, 이때 HTTPS는 모두 앱 안에서 연다. 상태를 되돌리는 것은 실제로 뜬 페이지(`PageLoadEvent::Started`)다. Linux의 탐색 콜백은 iframe에도 불려서 기준으로 쓸 수 없다. Gmail에서 시작했거나 메일 위에서 시작한 로그인은 `about:blank`로 이전 페이지를 없앤 뒤 고정된 계정 추가 주소로 다시 연다. 로그아웃된 프로필에서 Google이 로그인 대신 소개 페이지(`workspace.google.com`)로 보낼 때도 같은 방법으로 한 번만 다시 연다(`Gate`). 폴백 조회는 예외를 쓰지 않고, 회사나 소개 페이지로 넘어가면 로그인 필요로 처리하며, 새 창과 바깥 브라우저는 언제나 열지 않는다. 열리고 닫히는 조건은 [docs/SECURITY.md](docs/SECURITY.md)에 있다.
- **첫 화면 판정**: 로드가 끝난 페이지는 첫 화면과 scheme·host·port가 모두 같을 때만 메일 화면으로 보고 `Ready`를 보낸다. 폴백 조회에서 다르면 로그인 필요로 처리한다. 열린 창에서 피드를 읽을 때(`FetchFeed`)는 시작부터 끝까지 첫 화면 출처에 머물렀을 때만 결과를 쓰고, 아니면 `not_on_gmail` 오류로 보낸다.
- **새 창**: 페이지는 별도 창을 열지 못한다. 기본 팝업 창에는 내비게이션·다운로드 처리기가 붙지 않기 때문이다. 앱 안 대상은 메인 창에서 열고, 그 외는 링크 클릭과 같은 규칙(외부 브라우저 또는 거부)을 따른다.
- **메일 링크(`mailto:`)**: `hushbox-daemon mailto:...`이 `ComposeRequest`로 데몬에 넘기고, 데몬이 검사한 Gmail 작성 주소를 `Compose`로 viewer에 보낸다. viewer는 초안마다 창을 하나 연다(최대 10개). 메인 창은 숨은 채로 두거나 보던 화면 그대로 둔다. 초안 창이 화면에 있으면 viewer는 보이는 상태다. 마지막 창이 닫히면 유예가 시작된다. 로그인이 필요하면 초안 창을 닫고 메인 창에서 로그인한 뒤 한 번만 다시 연다.
- **창 크기**: Gmail 창과 받은편지함 창은 닫을 때의 크기를 `window.toml`에 남기고 다음에 그 크기로 연다(13절 「창 위치와 크기」). 초안 창과 설정 창은 남기지 않는다.
- **첨부**: 다운로드는 기본 다운로드 폴더. 파일 이름에서 경로 구분자, `:`, 예약 장치 이름, 제어문자를 거르고, 같은 이름이 있으면 `이름 (1).확장자`로 저장해 덮어쓰지 않는다. 업로드는 네이티브 선택기. `dragDropEnabled=false`.
- **단축키**: Gmail 단축키는 건드리지 않는다. 창의 X 버튼은 숨김이다. Linux에서 앱이 직접 처리하는 단축키: `Ctrl+R` 새로고침, `Ctrl+±/0` 확대, `Ctrl+W`와 `Ctrl+Q`는 숨김(`Ctrl+X`는 잘라내기 그대로). 창에서 앱을 끝내지 않는다. Windows는 WebView2의 확대(`Ctrl+±/0`, `Ctrl`+휠)를 켠다.
- **Wayland**: 기본 실행은 그대로 두고 앱이 `WEBKIT_DISABLE_DMABUF_RENDERER`를 정하지 않는다. 이 값을 1로 두면 활성 메모리가 약 35MB 차이 난다.

## 6. 디렉터리 구조
```text
Cargo.toml                    workspace
crates/hushbox-core/            GUI 의존 0: IPC 메시지 타입·프레임, atom 파서, 새 메일 판정, 내비게이션과 회사 로그인 규칙, 설정·경로, 쿠키 타입
crates/hushbox-daemon/
  src/main.rs                 조립, 단일 인스턴스, 프로세스 보호
  src/slot.rs                 viewer 슬롯 상태 기계, 실행·감시·kill
  src/poller.rs               세션 폴링 상태, 계정 찾기(u/N), 백오프
  src/viewer.rs               viewer 프로세스 실행, 토큰 전달, Job Object
  src/ipc.rs                  서버, 피어 확인, 토큰
  src/jar.rs                  메모리 쿠키 jar
  src/notify.rs               알림, AUMID 등록
  src/mock.rs                 `--mock`용 loopback 모의 피드 서버
  src/tray/{mod,linux,windows}.rs
  src/settings.rs             설정 창 프로세스의 실행·종료, 설정 변경 적용
  src/autostart.rs            로그인할 때 시작(Windows Run 값, Linux autostart 파일)
  src/update.rs               업데이터 연결: 확인 시점, 트레이·알림, 새 데몬에 넘기는 순서
crates/hushbox-update/          GUI 의존 0: 버전 비교, 릴리스 확인, 서명·체크섬 검증, 두 파일 교체·롤백·복구(11절)
src-tauri/                    hushbox-viewer (Tauri v2 WebView 호스트)
  src/main.rs                 모드 분기(view/fetch/settings), 창, 내비게이션 적용, 쿠키 추출, 폴백 조회
  src/ipc_client.rs           데몬 연결
  src/open_ext.rs             외부 브라우저 열기, 다운로드 이름과 위치
  src/settings.rs             설정 창과 그 명령
  src/webview_js.rs           WebView 스크립트 결과 해석
  capabilities/{default,settings}.json, inject/gmail.js
dist/                         설정 창 페이지(settings.html, settings.css, settings.js)
packaging/linux/              메뉴 항목(mailto 처리기 포함), 사용자용 install.sh
packaging/windows/hushbox.iss Windows 사용자용 설치 프로그램(Inno Setup). 설치·제거 전에 `--quit`을 먼저 시도한다. 제거할 때 로그인 정보와 설정을 지울지 묻는다(기본 예, 무인 제거는 남긴다)
scripts/build_deb.sh          Debian·Ubuntu 패키지
scripts/measure_idle.sh       프로세스 트리 PSS 측정
.github/workflows/build.yml   Linux 빌드·테스트·의존성 검사, Windows 빌드
.github/workflows/release.yml 태그 푸시로 서명된 베타(GitHub pre-release) 게시(수동 실행은 게시 없는 시험)
scripts/release_*.sh          버전 일치 검사, 릴리스 파일 조립, 서명
```

## 7. 마일스톤 (앞 단계가 통과해야 다음으로)
- **M0 메모리 관문**: workspace 분리, 데몬 뼈대(트레이 + 모의 서버 폴링 2계정 + 알림). 통과 조건은 아래 완료 기준 1·2번. 미달이면 2절의 축소 순서를 적용하고, 그래도 25MB를 넘으면 멈추고 보고한다.
- **M1 생명주기**: IPC, 토큰, 슬롯 상태 기계, 유예, 강제 종료, 두 번째 실행. 통과 조건은 완료 기준 3번.
- **M2 쿠키·폴링**: `CookieSync`, 실제 피드 폴링, `fetch` 폴백, `NeedLogin`. 실제 계정 로그인이 필요하다(아래 결정 사항 1).
- **M3 다중 계정**: 계정 찾기와 전환. 추가와 제거는 Gmail에서 하며, 계정별 격리는 없앴다(3절).
- **M4 viewer 기능**: 5절 이관과 확인.
- **M5 마감**: `.desktop`, CI, 24시간 연속 동작, Windows 빌드.

## 8. 완료 기준 (Ubuntu 26.04 Wayland 실측, PSS는 프로세스 트리 합계)
1. 절전 상태(viewer 종료 10분 뒤, 2계정 폴링 중) PSS 25MB 이하. 15MB 이하는 희망 목표.
2. `cargo tree -p hushbox-daemon`에 gtk/gdk/glib/webkit2gtk/tauri/tao/wry 없음. `ldd hushbox-daemon`에 gtk·webkit·gallium·LLVM 없음. CI에서 검사한다.
3. 유예 만료 뒤 5초 안에 viewer와 WebKit 보조 프로세스(WebProcess, NetworkProcess, glycin, bwrap)가 0개. 데몬을 강제 종료해도 viewer가 남지 않는다.
4. 절전 상태에서 새 메일 도착 후 폴링 주기 + 30초 안에 알림, 중복 0건, 24시간 연속 동작. 그동안 폴백 실행 횟수를 함께 보고한다.
5. 절전에서 열기 요청 후 받은편지함 표시까지 걸린 시간을 보고한다(목표 5초, viewer를 새로 띄우므로 검증 필요). 재로그인은 없어야 한다.
6. 공유 프로필 하나만 쓴다(계정 간 격리는 없다. 3절 쿠키 규칙의 「공유 세션과 보안 절충」). 로그·저장소·설정 파일에 쿠키/토큰 없음. 프로필·런타임 디렉터리 0700, 소켓 0600. 다른 uid의 접속과 토큰 틀린 `Hello`가 거절된다(테스트 포함).
7. 활성 1계정 메모리는 같은 PC의 Chrome Gmail 앱 실측치와 나란히 보고한다(목표치 없음. S3 기준 미로그인 화면에서 약 390~424MB).
8. 외부 링크, 첨부 다운로드·끌어다 놓기 업로드, Gmail 단축키 정상.
9. 단위 테스트: 프레임 인코딩·크기 제한, 슬롯 상태 전이 전부, 폴링 상태 전이, atom 파서, 새 메일 판정, 허용 목록.
10. Windows: CI에서 두 바이너리 빌드 성공. 실기 동작은 약속하지 않고 스모크 결과만 보고한다.

## 9. 아직 넣지 않은 것
IMAP 옵션, 라벨별 알림, 페이지 내 찾기, 쿠키 키링 저장, Windows 코드 서명, 네이버메일 등 타 서비스 어댑터(단, `hushbox-core`의 서비스 관련 상수는 한 모듈에 모아 둔다).

## 10. 검증되지 않은 것과 결정 필요 사항
1. **실제 Gmail 계정 로그인 검증이 필요하다.** 2단계 인증 통과, 실제 쿠키로 Atom 피드 200 응답, 데몬 요청이 WebView 세션을 깨지 않는지는 실제 계정 로그인으로 확인해야 한다. 여기서 실패하면 폴백(`fetch` 모드)을 기본 경로로 바꾸고, 그 경우 폴링 때마다 viewer가 잠깐 뜨므로 주기를 5분 이상으로 늘려야 한다.
2. (2026-12-17 결정) 알림 지연은 기본 60초 폴링으로 충분하다. IMAP 옵션은 앞당기지 않는다.
3. (2026-12-17 결정) 기능 기준은 "표준 화면 기능 유지, Chrome 전용 기능(오프라인 메일, Gmail 내 Meet 통화) 제외"다.
4. `mailto` 링크를 실제 Gmail 작성 화면(`/mail/u/0/?extsrc=mailto&url=`)으로 여는 것은 실제 계정으로 확인해야 한다. 시험은 가짜 Gmail로만 했다.
5. Windows 실기 동작(트레이 메시지 펌프, 토스트 클릭, named pipe DACL)은 추가 검증이 필요하다.

## 11. 자동 업데이트

### 범위
- 데몬이 하루 한 번 GitHub의 최신 릴리스를 확인해 알리고, 사용자가 누르면 두 바이너리를 한 쌍으로 바꾸고 재시작한다. 내려받기·교체·재시작은 사용자가 누른 뒤에만 한다.
- 교체는 모든 창을 닫으므로, 검증까지 끝났을 때 Gmail이나 초안 창을 쓰는 중이면(슬롯이 `Visible`, 열람용 `Spawning`, 다음 열기가 있는 `Stopping`) 기다린다. 트레이와 설정 창에 「Gmail 창을 닫으면 설치합니다」를 보이고 알림을 한 번 낸다. 창을 닫고 유예가 지나 슬롯이 `Idle`이 되면 교체한다. 기다리는 중에 끝내면 받은 파일을 지우고, 다음에 다시 제안한다.
- 하지 않는 것: 자동 설치, 권한 상승(sudo/UAC), 프리릴리스 채널(베타는 릴리스 페이지에서 직접 받는다), 델타 업데이트, 이전 버전으로 되돌리는 메뉴, x86_64 외 아키텍처, 코드 서명 인증서. 설치 프로그램과 패키지는 처음 설치할 때만 쓰고 업데이터는 받지 않는다.
- 업데이터는 아카이브를 풀지 않는다. 릴리스에 따로 올린 바이너리 원본 2개만 받는다. 그래서 압축 해제 코드와 경로 탈출 문제가 없다.

### 확인
- `GET https://api.github.com/repos/minchopa/hushbox/releases/latest`. 토큰·쿠키·Referer를 보내지 않는다. 응답에서는 `tag_name`, `draft`, `prerelease`만 쓰고 내려받을 주소는 상수로 조립한다.
- 태그를 올리면 먼저 베타(GitHub pre-release)로 공개한다. `releases/latest`는 pre-release를 돌려주지 않으므로 설치된 앱에 제안되지 않는다. 써 보고 괜찮으면 `gh release edit vX.Y.Z --prerelease=false --latest`로 같은 파일을 정식으로 바꾸고, 그때부터 제안된다. 베타를 고치면 버전 번호를 올린다.
- API가 거절하거나 실패하면 `https://github.com/minchopa/hushbox/releases/latest`가 어느 태그로 넘기는지 본다. API는 IP마다 한 시간에 60번만 받아서, 여럿이 한 주소를 쓰는 회사에서는 막힐 수 있다. 이 주소도 pre-release는 돌려주지 않는다.
- Windows에서는 시스템 프록시를 WinHTTP로 찾아 쓴다(`proxy.rs`: 고정 주소, 예외 목록, PAC, 자동 검색). 확인할 때마다 다시 찾는다. 메일 폴링도 같은 코드를 쓰고, 시작할 때와 네트워크 오류 뒤에 다시 찾으며 5초까지만 기다린다. 프록시 환경 변수가 있으면 그것을 쓴다. 로그인을 요구하는 프록시(NTLM 등)는 지원하지 않는다.
- 시작 2분 뒤 첫 확인, 그 뒤 24시간마다. 시각·ETag·알린 버전은 `<데이터 폴더>/update.json`(0600)에 둔다. 재시작해도 24시간 안에는 다시 묻지 않고, 이미 찾은 새 버전은 파일에서 바로 보여 준다.
- 실패하면 1시간부터 두 배씩 최대 24시간까지 미루고 알림은 띄우지 않는다. 설정 창에는 이유와 릴리스 페이지 버튼이 나온다. 403/429의 한도 헤더를 따른다. 릴리스가 하나도 없는 404는 새 버전 없음으로 본다.
- `v숫자.숫자.숫자` 태그이고 draft·prerelease가 아니며 현재보다 클 때만 새 버전이다. 앞자리 0(`v01.2.3`)도 거부한다. 릴리스가 철회되면 제안도 거둔다.
- `update_check = false`와 `--mock`에서는 요청을 하나도 보내지 않는다. `--update`나 설정 창으로 요청해도 마찬가지다.

### 내려받기와 검증
- 순서: `SHA256SUMS`와 서명 받기 → 내장 공개키로 서명 확인 → 엄격 해석 → 두 파일을 받으며 SHA-256 계산 → fsync, 0755 → `--version` 실행(60초 제한. 백신이 처음 보는 파일을 검사하느라 늦을 수 있다)으로 버전 확인. 하나라도 틀리면 받은 파일을 지우고 끝낸다. 설치된 파일은 그대로다.
- HTTPS만, 리다이렉트는 최대 3회이고 허용 호스트 네 곳(`api.github.com`, `github.com`, `release-assets.githubusercontent.com`, `objects.githubusercontent.com`)으로만 따라간다. 크기 상한은 API 1MiB, `SHA256SUMS` 64KiB, 서명 4KiB, 바이너리 100MiB다.
- 서명은 minisign Ed25519(prehashed)다. minisign 2의 기본 키인 SLH-DSA는 서명이 약 10KiB라 상한을 넘으므로 받지 않는다.
- 공개키는 `crates/hushbox-update/src/sig.rs`의 `PRODUCTION_PUBKEY` 한 곳이다. 비어 있거나 형식이 틀리면 수동 모드가 된다. 검증을 건너뛰는 경로는 없다(내려받기 함수가 해석된 키를 인자로 요구한다).
- 시험용 주소와 키(`HUSHBOX_UPDATE_BASE_URL`, `HUSHBOX_UPDATE_PUBKEY`)는 debug 빌드에서만 읽고 주소는 loopback만 받는다. release 바이너리에는 이 변수 이름 자체가 없다.

### 실패 안내
- 업데이터의 이유는 정확한 영어 문장이라 로그와 설정 창의 「오류 내용」에 그대로 쓴다. 사용자에게는 `reason.rs`의 `explain`이 고른 한국어 문장을 먼저 보여 준다.
- 설정 창에는 「직접 설치」 줄과 릴리스 페이지 버튼이 나온다. 알림을 눌러도 같은 페이지가 열린다.

### 수동 모드
스스로 교체할 수 없으면 알림과 트레이 항목이 릴리스 페이지 열기로 바뀐다. 조건: 공개키 없음, 설치 폴더에 쓸 수 없음, 폴더나 파일이 다른 사용자 소유, 폴더에 누구나 쓸 수 있음, 두 바이너리가 나란히 없거나 링크임, `.cargo-lock`이 있는 빌드 폴더, 지원하지 않는 플랫폼.

### 교체와 인계
작업 폴더는 `<설치 폴더>/.hushbox-update/`(0700)다. 같은 파일시스템이라 rename이 원자적이다. `new/`는 받은 파일, `old/`는 이전 파일, `journal.json`은 진행 단계, `lock`은 교체 중 잠금이다.

1. 옛 데몬이 `lock`을 잡고 viewer를 끝낸다. 저널 `swapping`.
2. viewer, 데몬 순서로 바꾼다. Unix는 `old/`에 하드링크를 남기고 새 파일을 rename으로 덮는다(파일이 없는 순간이 없다). Windows는 실행 중인 exe를 덮을 수 없으므로 옛 파일을 `old/`로 옮긴 뒤 새 파일을 옮긴다. 백신이 새 파일을 잠시 잡고 있을 수 있어, Windows는 rename·실행·표식 쓰기를 200ms 간격으로 50회(약 10초)까지 시도한다. Unix의 rename은 5회다. 파일이 없다는 오류에는 다시 시도하지 않는다. 저널 `swapped`.
3. 트레이와 IPC 리스너를 닫고 새 데몬을 `--after-update <이전 버전>`으로 띄운다. 리스너가 살아 있으면 새 데몬이 두 번째 실행으로 판단하기 때문이다.
4. 새 데몬은 바인드를 5초까지 다시 시도하고, `ready`까지 간 뒤에만 저널을 `committed`로 바꾼다.
5. 옛 데몬은 60초까지 기다린다. `committed`면 종료하고, 새 데몬이 죽거나 시간이 지나면 새 프로세스를 끝내고 파일을 되돌린 뒤 리스너와 트레이를 다시 올리고 알린다.

- 되돌리기 전에 저널을 `rolling_back`으로 바꾸고(이미 `committed`였어도), 두 파일이 모두 돌아온 뒤에만 `rolled_back`으로 닫는다. `rolling_back`을 디스크에 기록하지 못하면 어떤 파일도 되돌리지 않고 오류를 낸다. 이때 저널이 `committed`로 남아도 실행 중인 이전 버전은 `old/`를 지우지 않으며, 다시 시도하면 되돌리기부터 한다. 새 버전으로 재시작하면 두 파일이 모두 새 버전이므로 업데이트가 유지된다. 한 파일이라도 되돌리지 못하면 저널이 열린 채 남고, 그동안에는 새 교체와 `old/` 삭제를 하지 않는다. 다시 시도하면 내려받기 전에 되돌리기부터 끝낸다. 교체 함수도 잠금 안에서 같은 검사를 먼저 하며, 되돌리기를 끝냈으면 교체하지 않고 다시 시도하라는 오류를 낸다. 읽을 수 없는 저널도 `old/`에 파일이 있으면 열린 것으로 본다.
- 시간 초과와 늦은 `committed`가 겹치지 않도록 두 데몬은 표식 파일 `handover.pending`을 서로 다른 이름으로 rename한다. 먼저 바꾼 쪽만 이긴다.
- 새 데몬은 옛 데몬이 `lock`을 놓은 뒤에야 `old/`를 지운다. 그래서 `committed` 직후 새 데몬이 죽어도 되돌릴 파일이 남아 있다.
- 인계가 끝난 옛 데몬은 소켓 파일을 지우지 않는다. 그 경로는 이미 새 데몬의 것이다.
- 교체 중 종료 요청은 끝날 때까지 미루고, 성공했으면 새 데몬도 끝낸다. 내려받는 중이거나 Gmail이 닫히기를 기다리는 중이면 취소하고 끝낸다.

### 중단된 교체의 복구
`--after-update` 없이 시작한 데몬은 바인드 전에 저널을 본다. `swapping`, `swapped`, `rolling_back`이면 잠금이 풀리기를 최대 80초 기다린 뒤 `recovery_plan`대로 고친다.

| 실행 중인 데몬 | 파일 상태 | 처리 |
|---|---|---|
| 이전 버전 | 무엇이든 | `old/`에 있는 파일을 되돌리고 `rolled_back` |
| 새 버전 | 저널이 `rolling_back`이고 `old/`에 데몬이 있음 | `old/`에 있는 파일을 되돌리고 이전 데몬을 띄운 뒤 종료 |
| 새 버전 | viewer도 새 버전 | `committed` |
| 새 버전 | viewer가 다르고 `old/`에 데몬이 있으며, viewer는 `old/`에 있거나 이미 이전 버전 | 둘 다 되돌리고 이전 데몬을 띄운 뒤 종료 |
| 그 밖 | | 파일을 건드리지 않고 `rolled_back`으로 닫음 |

### 답장
- 창은 계정과 id만 보낸다. 데몬이 그 메일의 보낸 사람 주소와 `Re: 제목`으로 그 계정의 초안을 연다. 보내지는 않는다.
- 피드에 원래 메일의 Message-ID가 없어 대화에 이어지지 않는다. 이어서 답하려면 Gmail에서 연다.
- 주소가 없거나 두 개 이상으로 읽힐 수 있으면(`is_address`) 초안 대신 메일을 연다.

### Linux 실측 (2026-12-22, debug 빌드 0.1.0 → 0.2.0, loopback 서버)
- 이때의 준비 제한은 20초였다(0.6.1부터 60초).
- 정상 교체: 두 파일이 릴리스 해시와 같아졌고, 새 데몬이 `committed`를 쓰고 이어받았다. 옛 데몬이 인계를 확인하기까지 102ms.
- 새 데몬이 시작하다 죽은 경우 110ms, 준비되지 않은 경우 20.1초 뒤에 되돌렸다. 두 경우 모두 해시가 교체 전과 같고 옛 데몬이 두 번째 실행 요청을 다시 받았다.
- release 데몬 유휴 메모리(`--mock`)는 추가 전 8.16~8.29MB, 추가 후 8.56~8.79MB, 실제 확인 1회 뒤 10.23MB다. 데몬은 `smaps_rollup`을 읽을 수 없게 막아 두어 PSS 대신 그보다 크거나 같은 RSS로 잰 값이다.

### 남는 한계
- 정상 신호는 시작 직후까지만 본다. 며칠 뒤 드러나는 결함은 되돌리지 못한다.
- Windows에서 데몬 파일의 두 rename 사이에 전원이 끊기면 설치 폴더에 데몬이 없다. `.hushbox-update\old\`에서 손으로 되돌려야 한다. Unix에는 이 구간이 없다.
- 서명 비밀키가 새면 막지 못한다. 비밀키를 잃으면 새 공개키가 든 버전을 손으로 한 번 설치해야 한다.
- 데몬을 systemd 사용자 유닛으로 돌리면 옛 프로세스가 끝날 때 유닛이 새 데몬도 끝낼 수 있다. 유닛은 제공하지 않는다.
- Windows 동작은 Wine에서만 확인했다(2026-12-29: 실행 중 exe 교체, 잡힌 파일 재시도, 프록시·PAC 찾기, 0.4.0 → 0.6.1과 0.6.1 → 0.6.2 전체 교체). 실제 Windows의 V3 간섭, 회사 프록시, 토스트 클릭은 확인이 필요하다.
- 고친 업데이터는 그 버전을 설치한 뒤부터 쓰인다. 0.6.0 이하에서 업데이트가 안 되면 한 번은 직접 설치해야 한다.

## 12. 설정 창

### 프로세스와 생명주기
- 설정 창은 `hushbox-viewer settings`라는 별도 프로세스다. viewer 슬롯(4절)을 쓰지 않는다. Gmail viewer 안에 두 번째 창으로 두면 유예가 끝날 때 설정 창이 함께 닫히거나, 설정 창 때문에 Gmail의 메모리를 비우지 못한다.
- WebView 프로필은 `profiles/settings`다. Gmail 쿠키가 들어 있는 `profiles/main`을 열지 않는다.
- 창을 닫으면 프로세스가 바로 끝난다. 최소화한 창은 그대로 둔다.
- 데몬 종료와 업데이트 교체 전에 설정 창을 먼저 끝낸다. 업데이트 때 창이 보였으면 새 데몬이 `--settings`로 다시 연다.

### 권한
- 설정 명령 7개는 `src-tauri/build.rs`의 앱 권한 목록에 올리고 `capabilities/settings.json`에서 `settings` 창의 내장 페이지에만 준다. 목록에 올리지 않으면 내장 페이지를 연 모든 창이 부를 수 있다.
- 설정 창은 `settings.html` 밖으로 이동하지 못하고 새 창과 내려받기도 막는다.
- 데몬은 설정 창의 토큰을 Gmail viewer의 토큰과 따로 둔다. 설정 메시지는 `settings`로 인증된 연결에서만 받는다. Gmail viewer가 보내면 연결을 끊는다.

### 저장과 적용
- `config.toml`은 데몬만 쓴다. 바꿀 때마다 파일을 다시 읽어 한 값만 바꾸고 저장한 뒤 적용한다. 그래서 `--grace-secs` 같은 실행 인자 값이 파일에 섞이지 않는다. 해석할 수 없는 파일은 덮어쓰지 않고 오류를 보여 준다.
- `mute`는 설정 창에서 지우거나 받은편지함의 메뉴로 더한다(최대 500개). `[labels]`는 파일에 손으로만 적는다(`"주소" = "이름표"`, 12자까지 보임). 손으로 고친 값은 다시 시작하거나 다음 설정 변경 때 적용된다.
- 파일에 손으로 적은 `poll_secs`와 `grace_secs`는 0보다 큰 부호 없는 64비트 정수면 받는다. 그보다 큰 수는 해석할 수 없어 시작할 때 이유를 쓰고 끝난다. 기다리는 시간은 100년까지로 계산해 시각 계산이 넘치지 않는다.
- 모든 항목이 재시작 없이 적용된다. 유예 시간을 바꾸면 이미 숨은 Gmail 창은 새 시간으로 처음부터 다시 기다린다.
- 로그인할 때 시작은 파일에 두지 않고 Run 값을 직접 읽고 쓴다. 작업 관리자에서 끈 상태(`StartupApproved`)도 꺼짐으로 본다. Linux에서는 `~/.config/autostart/hushbox.desktop`이고, 데스크톱 설정에서 끈 상태(`Hidden`, `X-GNOME-Autostart-enabled=false`)도 꺼짐으로 본다.
- `--mock`은 `config-mock.toml`을 쓴다. 실제 설정을 바꾸지 않는다.
- 업데이트 확인과 설치는 다른 메시지다. 확인을 두 번 눌러도 설치되지 않는다.

## 13. 받은편지함 창

평소에 열어 두는 창이다. Gmail을 띄워 두면 200MB가 넘고, 끝내면 독에서 사라지고 다시 열 때 처음부터 불러온다. 그래서 목록만 가벼운 창으로 늘 두고 Gmail은 필요할 때만 띄운다(2026-12-28 결정).

### 프로세스와 생명주기
- `hushbox-viewer inbox`라는 별도 프로세스다. WebView와 Tauri를 쓰지 않는다. Linux는 GTK 3, Windows는 Win32 컨트롤을 쓴다.
- 실행 파일을 새로 만들지 않는다. 0.5.0까지의 업데이터는 파일 두 개만 교체하므로, 세 번째 파일이 있으면 그 버전에서 올라온 사용자에게는 없는 파일이 된다. 대신 Linux에서는 쓰지 않는 WebKit 라이브러리가 함께 올라와 약 9MB를 더 쓴다.
- 앱 실행, 트레이의 `받은편지함`, 새 메일 알림이 이 창을 연다. 로그인할 때 시작하면 창 없이 트레이에만 있다. `--gmail`은 Gmail을 바로 연다.
- 목록과 본문 사이의 경계는 끌어서 옮긴다. 목록은 300px, 본문은 340px보다 좁아지지 않는다.
- X, `Ctrl+W`, `Ctrl+Q`는 최소화다. 독과 작업 표시줄에 남고, 누르면 네트워크나 데몬을 기다리지 않고 돌아온다. 창에서 앱을 끝내지 않는다. 알림과 열린 초안까지 사라지기 때문이다. 끝내려면 트레이의 `종료`나 `hushbox-daemon --quit`을 쓴다.
- 단축키는 두 시스템이 `inbox/model.rs`의 표를 함께 쓴다: `J`/`K` 다음·이전 메일, `Enter`/`O` 열기, `R` 답장, `/`·`Ctrl+F` 검색, `1`~`9` 그 번호의 계정, `0` 모든 계정, `F5`·`Ctrl+R` 새로고침, `Esc`는 검색을 지우고 지울 것이 없으면 최소화. 검색 칸에서는 글자 키가 그대로 입력된다. `Alt`와 함께 누른 키(AltGr 포함)는 처리하지 않는다. Windows는 검색 칸 밖에서 입력기를 끄므로 한글 상태에서도 단축키가 된다.
- Windows에서 창을 떠났다가 돌아오면 키보드는 쓰던 자리로 돌아간다. 미리보기는 오른쪽 클릭으로도 키보드를 받는다. 색과 글꼴은 그것을 바꾸는 설정 변경에만 다시 읽는다.
- 이미 뜬 창을 다시 부르는 요청은 데몬의 메인 루프를 거치지 않고 바로 전달한다(`inbox.rs`의 `Door`). 메인 루프는 폴링 응답을 기다리느라 몇 초 멈출 수 있다.
- 창을 띄우지 못하면 Gmail을 대신 연다. 업데이트 때 떠 있었으면 새 데몬이 `--show`로 다시 연다.
- 독 아이콘: Linux는 app id를 `hushbox`(`hushbox.desktop`의 이름)로, Windows는 AppUserModelID를 시작 메뉴 항목과 같은 `Hushbox.Daemon`으로 둔다.

### 목록
- 폴링으로 받은 Atom 피드에서 만든다. 추가 요청은 없다. 피드에는 받은편지함의 읽지 않은 메일만 최대 20통이 들어 있다. 그래서 읽은 메일은 다음 폴링에서 목록에서 빠진다.
- 새로 온 메일 표시(`arrived`)는 창이 두 상태를 비교해 정한다: 앞 상태에 없고, 마지막 확인 10분 전보다 늦게 받은 메일. 다시 로그인한 계정의 옛 메일은 표시하지 않는다. 데몬에는 저장하지 않는다.
- 화면의 상태(고른 계정, 검색어, 고른 메일, 새 메일 표시)와 창 너비에 따른 배치는 두 시스템이 `inbox/model.rs`를 함께 쓴다. 너비 960px부터 3단, 700px부터 계정과 목록, 그보다 좁으면 목록만 보인다.
- 고른 메일이 목록에서 빠지면 그 자리에 온 메일을 고른다. 고른 계정이 없어지면 전체로 돌아간다.
- 안 읽은 수는 피드의 `fullcount`다. 목록보다 많으면 제목 옆에 「최근 N통」이라고 적는다. 검색은 목록에 있는 메일에서만 한다.
- 검색어는 빈칸으로 나눠 모두 맞는 메일을 남긴다. `from:`은 보낸 사람의 이름과 주소에서만, `account:`는 받은 계정의 주소와 이름표에서만 찾는다.
- 계정에 이름표가 있으면 계정 목록, 계정 메뉴, 목록의 줄, 본문의 「받은 계정」에 이름표를 적는다. 본문에는 주소도 함께 적는다.
- Windows는 컨트롤을 직접 그린다(owner-draw). 그리기는 Direct2D와 DirectWrite가 맡고(`inbox/canvas.rs`), 그래픽 카드 메모리를 쓰지 않도록 소프트웨어 방식으로 돈다. 검색 칸의 글자만 시스템 컨트롤이 그린다. 줄 높이는 컨트롤 한계인 255px까지다.
- Windows 목록에는 시스템 스크롤바가 없다. 창이 목록 옆에 얇은 막대를 그리고, 휠과 끌기를 받아 한 줄씩 옮긴다(`inbox/mark.rs`의 `Bar`).
- Windows 본문은 글자 컨트롤(`STATIC`) 위에 직접 그린다. 끌기, 두 번 누르기, `Ctrl+A`, `Ctrl+C`로 표시하고 복사한다. 키보드로 일부만 표시할 수는 없다.
- 계정 메뉴의 어두운 색은 공개되지 않은 `uxtheme.dll` 135·136번으로 켠다. Windows 10 1809(빌드 17763)보다 낮거나 번호가 없으면 밝은 메뉴가 뜬다.
- 데몬 메모리에만 두고 파일에 쓰지 않는다. 계정마다 최대 20통, 창에는 모든 계정을 합쳐 최신 100통이다. 글은 알림과 같은 규칙으로 한 줄 글자로 바꾸되 더 길게 둔다(제목 150자, 내용 250자).
- 목록이 비면 가운데에 이유와 할 일을 쓴다(`empty_text`): 메일 없음, 로그인 필요, 확인 중, 연결 실패. 그 아래에 「Gmail 열기」 버튼을 하나 더 둔다.
- 계정이 로그아웃되면 그 계정의 목록을, 세션이 끊기거나 쿠키가 비면 전체 목록을 지운다. 다른 계정이 그 번호를 차지하면 다시 확인될 때까지 비운다. 네트워크 오류에는 지우지 않는다.

### 발신자 뮤트
- 목록의 메일을 오른쪽 클릭(키보드는 메뉴 키)하면 「이 발신자 알림 끄기」와 그 도메인 전체 끄기가 나온다. 창은 계정과 메시지 id만 보내고, 데몬이 자기 목록에서 주소를 찾아 `config.toml`의 `mute`에 적는다. 주소는 `name@host`, 도메인은 `@host`이고 도메인은 하위 도메인도 포함한다.
- 뮤트는 알림만 끈다. 목록과 안 읽은 수는 그대로이고, 본문에 「이 발신자 알림 꺼짐」이라고 적는다. 다시 켜는 것은 설정 창의 「알림을 끈 발신자」에서 한다.

### 창 위치와 크기
- `window.toml`에 받은편지함 창과 Gmail 창의 크기·최대화 여부, 받은편지함의 목록 너비를 숫자로만 남긴다. 창마다 자기 부분만 다시 써서 두 프로세스가 서로의 값을 지우지 않는다. 깨졌거나 말이 안 되는 값은 없는 것으로 본다.
- Windows는 `GetWindowPlacement`/`SetWindowPlacement`로 위치까지 되돌린다. 저장한 자리의 제목 줄이 어느 화면에도 없으면(`MonitorFromRect`) 기본 자리에 연다. Linux는 크기와 최대화만 되돌린다. Wayland에서는 프로그램이 창 위치를 정할 수 없다.

### 최소화한 창 다시 부르기
- Wayland는 다른 앱의 요청으로 창을 앞으로 가져오는 것을 거절할 수 있다. 0.1초 뒤에도 앞에 없으면 창을 숨겼다가 다시 보인다. 페이지는 그대로다. 받은편지함, Gmail, 초안, 설정 창이 모두 같다(`inbox/linux.rs`의 `insist`).

### 「Gmail 닫기」
- 데몬은 `Hide`만 보내고, 숨겨졌다는 viewer의 `WindowHidden`을 받은 뒤 유예 타이머를 시작한다.
- 초안 창에는 아직 저장되지 않은 글이 있을 수 있다. 닫지 않고 앞으로 가져온다. 초안 창을 닫아야 메모리를 비운다.

### 메일 열기
- 창은 계정과 메시지 id만 보낸다. 주소는 데몬이 만든다: `https://mail.google.com/mail/u/<N>/#all/<id>`. 피드의 링크는 호스트와 경로를 확인한 뒤 16진수 id만 꺼내 쓴다. 링크에 든 이메일 주소가 실행 인자로 남지 않는다.
- `<N>`은 이름 있는 계정을 여는 규칙(4절)으로 정한다. 지금 확인된 번호가 없으면 다음 폴링을 기다린다.
- 이 주소 형식이 실제 Gmail에서 해당 메일을 여는지는 실제 계정으로 확인해야 한다. 열지 못해도 그 계정의 Gmail이 뜬다.

### Linux 실측 (2026-12-28, 격리한 GNOME Wayland, 모의 메일)
| 항목 | 결과 |
|---|---|
| 데몬(RSS)과 받은편지함 창(PSS), release | 36~46MB |
| 독을 눌러 최소화한 창이 다시 뜨기까지 | 약 10ms, 데몬이 멈춰 있어도 같다 |
| 앱을 다시 실행해 창이 앞으로 오기까지 | 약 0.14초 |
| 꺼진 상태에서 처음 뜨기까지 | 약 0.3초 |
| Gmail까지 열었을 때 전체, debug | 약 260MB |
| Gmail을 닫고 유예가 지난 뒤, debug | 63MB |

`.claude/skills/verify/inbox.sh`가 같은 항목을 다시 잰다. Windows의 메모리와 시간은 재지 못했다.
