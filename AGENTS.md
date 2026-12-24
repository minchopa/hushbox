# Hushbox에서 일하는 에이전트에게

Hushbox는 Rust 상주 데몬(`crates/hushbox-daemon`)과 필요할 때만 뜨는 Tauri 뷰어(`src-tauri`)로 된 데스크톱 웹메일 앱이다.

## 고치기 전에 읽을 것
- [docs/PRODUCT.md](docs/PRODUCT.md): 무엇을 지키고 무엇을 하지 않는가
- [docs/DESIGN.md](docs/DESIGN.md): 화면, 트레이, 알림, 문구의 원칙
- [docs/SECURITY.md](docs/SECURITY.md): 위협 모델
- [DESIGN.md](DESIGN.md): 구조와 동작 명세(프로세스, IPC, 상태 기계, 업데이트)

## 끝내기 전에 할 것
[.claude/skills/verify/SKILL.md](.claude/skills/verify/SKILL.md)를 읽고 그 절차대로 확인한다. Claude Code에서는 `/verify`로 부르고, 다른 에이전트는 파일을 열어 그대로 따른다.

## 조심할 것
- 이 컴퓨터에 설치된 Hushbox에는 실제 로그인 세션이 있을 수 있다. 앱은 verify 스킬처럼 격리해서만 실행한다.
- 실제 계정으로 메일을 보내거나 지우지 않는다.
- 쿠키, 토큰, 이메일 주소, 메일 내용을 로그·커밋·보고에 넣지 않는다.
