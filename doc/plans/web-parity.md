# web-parity - Work Plan

## TL;DR (For humans)
현재 7778의 Lead/Lane·방·기록을 유지하면서, 소유자가 작업 권한을 결정하고 결과를 검수하고 운영 상태를 확인할 수 있게 한다. 기존 허브를 그대로 사용한다. 원본과 API 이름이 같아도 브라우저에 실사용 경로가 없는 기능은 완료로 세지 않는다. 우선 OMP 도구 권한 요청부터 한 번 허용하거나 거부할 수 있게 한다. 위험도 높음(승인·지출·기록), 전체 규모 XL. 나머지 단계는 별도 완료 증거가 필요하다.

## Scope
### Affected user and ideal state
기준: CS50W b2951b4. 7778에서 게이트 연결과 방/입력/전송을 DOM으로 확인했다. 아래 나머지는 소스·허용 목록·원본 변경 이력 대조이며 모든 기능을 운영에서 실행한 결과가 아니다.

|ID | 현재 가능한 것 | 차이와 소비자에게 필요한 결과 |
|---|---|---|
|IS/GAP-1 승인·질문|웹 게시물 번호 선택은 됨. OMP 대화상자는 별개|실제 도구 승인/거부, OMP 선택·확인·입력·편집·복수 질문·허용 목록 폼, 취소와 만료. web.dialogs는 Lead 방 미지정, lane thread만 선택적으로 표기. 일반 CLI 답변 경로는 웹 정책을 모름. 민감 입력·비용 승인·영구 허용은 일반 카드로 제공하지 않는다.|
|IS/GAP-2 방·자료·복구|방 생성/전환, unread/older, 감지 가능한 스트리밍, 재시작·수동 재연결, 첨부 다운로드|인용 입력·원문 이동, 업로드(파일만 보내기 포함), 전용 자유답변, 추천 인덱스와 처리한 카드 갱신, 보류 원인·방 release와 불확실 Lead receipt 구별. 부재 복귀 요약과 알림 설정은 별개. secret.show 원문을 채팅/기록으로 옮기지 않는다.|
|IS/GAP-3 Lane/워커|Lead가 간접으로 Lane을 열고 기존 스레드에서 대화 가능|목록·상태별 작업 보드·보관 목록, 원문→워크트리→스레드, 출력/보고/자동 검사·사람 확인, 중단·복구·queue, 원격 작업자 상태. 브라우저에서 금지된 lane open 등은 일반 RPC 전체 개방 대신 출처가 검증된 소유자 흐름.|
|IS/GAP-4 운영·자동화|설정된 GitHub/PR·quota·health·pressure·메일/command·백업 등의 작업/알림이 해당 방에 게시됨|통합 알림·최근 이벤트·usage·mute, job list/enable/disable/dry run, 호스트/Lead/worker 진단·재확인, 모델/effort 선택과 전환 확인, 수신함·중단/재시작 복구. 온디맨드 이벤트 digest와 자동 부재 복귀 요약은 다름.|
|IS/GAP-5 음성|voice 모듈과 hub/gate transport 있음|사용자 동작으로만 마이크·통화 시작, 비용/한도·보류 표시, 재연결·교체, hangup·자원 해제·노트. OMP 로그인과 음성 키 구별. 실제 유료 음성 검증은 명시적 허가 필요.|
|IS/GAP-6 설치와 독립 운영|로컬 bundle, setup/migrate·서비스·CLI·Lead를 통한 일부 관리 있음|신규 시작 안내, 원격 pairing 안내 명령, 구성/확장·버전 진단, 업데이트 경로와 rollback 호환. 운영 privileged 동작과 물리 머신 초기 설정을 채팅 RPC로 노출하지 않는다. 독립 서명·배포키·설치 QA/CI와 Discord 전용 코드·테스트/문구 분리.|

### Must have
사용자가 선택한 web-compatible. [기준 원본](https://github.com/vntrevx/Cataly/tree/8ef1e22), [비교](https://github.com/vntrevx/Cataly/compare/8ef1e22...a7dccb7), [최신 변경표](https://github.com/vntrevx/Cataly/blob/a7dccb7/CHANGELOG.md). 최신 쪽 89, 기존 쪽 1 커밋 분기. 최신의 검증 카드·작업 끝말·출처·중지/재개·불확실 전달 중복 방지를 선별한다. chat/work 이름 전환, OMP memory/profile 이관, 기존 요청/질문 원장 폐기, slots/transcribe/감시 축소, 압력 기준 및 음성 기본값 변경, status/events/OMP usage 통합은 이번 호환 릴리스에 그대로 합치지 않는다. 기존 기록을 보존하고 선택적 마이그레이션은 별도 결정한다.
헤드리스 모델 불일치 hold와 기존 Lane 자원 상한도 유지한다. 설정 파일에 이미 명시한 `[web] remote_approvals = true`는 한 번의 권한 결정을 사용자가 직접 할 수 있다는 뜻이지 포괄 승인이나 비용 승인이 아니다.
### Must NOT have (guardrails, anti-slop, scope boundaries)
Discord 봇·서버·채널 선택기·핀·타인 메시지 감시·Discord 과거 대화 가져오기는 단일 소유자 웹 제품 요구가 아니다. Telegram/Slack은 독립 선택지다. 자격증명·서명 비밀키는 로컬 OS에서만; 리셋 쿠폰·크레딧·결제를 자동 승인하지 않는다. 테스트용 fallback을 제품에 넣지 않는다. 게이트의 Host/Origin·로컬 UID·세션 배제·원격 페어링 유지.

## Verification strategy
격리된 임시 HOME, 실제 Rust 허브/게이트·WASM, fake-omp RPC fixture, 별도 포트. 승인 off/on, refresh, stale session, 두 방/두 탭, desktop/mobile, 네트워크 종료; 실제 7778에서 테스트 메시지·설정 변경 금지. 기능별 핵심 assertion은 아래 표. 탐색 기준: README.md:39-56; crates/app/index.html, src/ui/events.rs:9-82, src/rpc.rs:49-53,159-163; crates/proto/src/web.rs:138-277; hub/src/relay/web/questions.rs:43-60; hub/src/config/mod.rs:160-181.
**1단계 검토 반영:** 헤드리스 권한에 한정하고 Tern은 터미널 소유로 남긴다. 웹에서 기존 `lead.answer`, `lane answer`, 원시 `web.dialogs`를 차단한다. CLI에는 영향이 없어야 한다. 다른 상태/이벤트/작업 조회에도 원시 dialog HTML이 유출되지 않게 한다. 안전한 목록에 표시한 각 요청 인스턴스에 1회 식별자를 부여한다. 동일 OMP ID가 교체되어도 이전 클릭은 무효이고 동시 탭·로컬 CLI 중 먼저 소비한 한 건만 전달돼야 한다. 거부·취소·재시작·불확실한 쓰기에 재전송하지 않는다. 원문을 안전하게 표시할 수 없는 승인, 비밀 및 지출 제안은 일반 승인 버튼으로 처리하지 않는다. 안내 문자열은 HTML로 해석하지 않는다.

## Execution strategy
### Parallel execution waves
권한/폼 및 업로드는 서버가 입력을 검증한 뒤 UI를 노출한다. 공통 Board/연결 루프의 작성자 한 명. 음성과 설치 경로 조사는 독립적이나 실제 배포는 마지막. 이 요청은 조사·순서 확정·개발 착수이며 일괄 배포가 아니다.
### Dependency matrix
1→2: 같은 소유자 판단 및 stale 응답 처리; 2→3: 방/첨부/복구 공통 요소; 3→4: 작업과 진단의 공유 식별자; 5는 인증만 공유; 6은 출시할 기능을 포함해야 한다.

## Todos
- [x] 1. 소유자 웹 권한 승인: OMP permission 요청의 표시와 1회 허용/거부. 안전한 전용 브라우저 목록·응답, 설정 off/지출 거부, 최신 세션+dialog+주체와 대조, 텍스트만 렌더링, 일반 CLI 답변은 로컬로 남김. 명확하지 않은 Lead 출처는 현재 방인 척하지 말고 소유자 전용 승인함으로 명시. gate/dispatch/relay, host/lead, lanes, app UI/RPC. **통과:** 실제 격리 브라우저에서 허용/거부가 fixture에 올바른 답으로 한 번 도착, 원래 요청 종료, 재연결 후 stale 재승인 없음. off/잘못된 세션·다른 lane·영구 허용 거부.
- [x] 2. OMP ask·안전한 데이터 폼과 게시 질문 수정, 방 인용·첨부·복구·복귀 요약. hub/src/relay/web/{questions,form,delivery}.rs, store/web.rs, crates/app/src/{board,transcript,rpc_send}.rs. **통과:** 두 방/같은 본문에서 원문·인용·답변 연결, 파일 크기·이름·예산 제한과 취소, 만료된 카드 및 비밀 폼 거부, 재접속 중복 없음. 추천 자동 선택은 명시적 opt-in인 일반 질문만, 권한/비용 제외.
- [x] 3. Lane 관리·검수·워커: hub/src/lanes, hub/src/worker, crates/app/src/{board,ops}.rs. **통과:** 요청 출처로 연 작업을 스레드에서 추적, 검사 실패 후 같은 세션에서 보완, 중단/재개와 오프라인 워커 회복 시 같은 작업 확인. 다른 방·다른 revision 조작 거부.
- [x] 4. 운영/모델: hub/src/jobs/ops, hub/src/hub/{web_ops,web_models,owner}.rs. **통과:** fixture 알림→해제→읽음, mute 종료, dry run과 실변경 구분, worker doctor/가벼운 진단 구분, 정확한 live handle과 session에만 모델 변경, quota 조회 자체는 과금 동작 아님.
- [x] 5. 웹 통화: crates/app/src/voice.rs, hub/src/hub/voice.rs, hub/crates/voice. **통과:** 미설정/마이크 거부/한도/통화 교체·종료에 올바른 메시지, 격리 fixture에서 양방향 오디오·노트, 종료 후 마이크 트랙/소켓 해제.
- [~] 6. 독립 운영/출시: hub/src/{cli,config}, hub/{install.sh,scripts/release.sh}, scripts/build-web-release. **통과 기준:** 깨끗한 환경에 Discord 데이터 없이 설치/업데이트/rollback, 원본 설정 백업·해시 검증, 기능별 계약 테스트는 폐기한 Discord 픽스처 없이 빌드, CI에서 지정 플랫폼 검증. 실제 서명·원격 발행·워커 등록은 별도 권한 필요. **현재:** 구현과 Linux x64 로컬 검증 통과. Linux ARM64·macOS Intel/ARM64 네이티브 CI 결과 대기. 워크플로는 아직 로컬에만 있고 검사기 통과는 러너 실행을 대신하지 않는다.

## Final verification wave
- [ ] F1. 원본 사용자 시나리오-기능-브라우저 증거 추적.
- [ ] F2. 권한 경계·제한·오류 경로 검토.
- [ ] F3. 격리된 허브로 desktop/mobile 실사용, 과금 없음.
- [ ] F4. 설치·기존 상태 호환·회귀 확인.

## Commit strategy
현재 요청에는 커밋·푸시·운영 배포가 없다. 이 문서의 체크는 실제 통과 이후만 갱신한다.

## Success criteria
IS-1↔1/2(승인 및 재접속), IS-2↔2(자료·인용), IS-3↔3(작업 증거), IS-4↔4(실제 운영 시나리오), IS-5↔5(비과금 통화 검증), IS-6↔6(클린 설치·롤백). 검증을 안 한 분야를 완료로 간주하지 않는다.
