---
slug: web-parity
status: approved
intent: clear
review_required: true
plan_path: doc/plans/web-parity.md
plan_sha256: 20e84cb772bfcf98b5a98771aa830614c585a9e8d4865cbc18fe2aa7e124791b
review_round_id: web-parity-r2
review_round_limit: null
pending-action: next tranche is safe OMP forms, posted questions, room references, files and recovery
review:
  plan_reviewer:
    status: approved
    workspace_root: /home/turing/project/cataly_app
    runtime_home: null
    target: doc/plans/web-parity.md
    round_id: web-parity-r2
    plan_sha256: 20e84cb772bfcf98b5a98771aa830614c585a9e8d4865cbc18fe2aa7e124791b
    launch_id: ParityClosure
    session: ParityClosure
    result: approved
approach: Keep the working web fork; port missing owner workflows with acceptance tests.
---

# Draft: web-parity

## Affected user and ideal state
IS-1: 소유자가 웹에서 대화·질문·권한 판단·작업 확인을 끝낸다. IS-2: Discord 계정·서비스·포럼 없이 알림·운영·통화·배포가 동작한다. IS-3: 실제 작업 세션, 권한, 기록과 지출 제한을 보존한다.
GAP-1: 채팅에 연결된 질문 선택지와 OMP 자체의 승인/폼은 서로 다른 경로다. GAP-2: 작업/운영/음성 API가 있어도 사용 가능한 화면이 아니다. GAP-3: 들어온 코드의 기준과 원본 최신 동작이 다르다.

## Components (topology ledger)
원문 인용·송수신 파일·방, 승인과 OMP 양식, 작업 스레드·검증, 운영/작업/워커/모델, 음성, 설정/배포/회귀, 상류 변경의 호환 여부를 각각 조사한다.

## Open assumptions (announced defaults)
운영 7778은 읽기만 한다. 테스트는 별도 포트·임시 상태·비과금 OMP로 한다. 운영 배포·푸시·크레딧 사용은 개발 착수에 포함하지 않는다.

## Findings (cited - path:lines)
- 기준: CS50W b2951b4, hub/NOTICE:4-8. [원본 비교](https://github.com/vntrevx/Cataly/compare/8ef1e22...a7dccb7): ahead 89, behind 1. 최신은 단순 추가가 아닌 분기. [변경 목록](https://github.com/vntrevx/Cataly/blob/a7dccb7/CHANGELOG.md#unreleased).
- 7778 직접 관찰: 연결됨, 방 선택·새 방·요청 입력·전송. crates/app/src/ui/events.rs:9-20,63-82. crates/app/src/rpc.rs:49-53,159-163은 방·글만 폴링한다.
- hub/src/relay/web/questions.rs:43-60의 Lead dialog에는 원본 방이 없다. Lane에는 thread가 있을 때만 room이 있다. 임의로 현재 방에 표시하지 않는다. hub/src/config/mod.rs:160-181의 remote_approvals 기본은 false. 브라우저 gate와 CLI 권한 차이를 검증해야 한다.
- crates/proto/src/web.rs:138-175,233-278에는 UI보다 넓은 허용 목록이 있다. 운영/음성/모델 실제 사용 가능 여부를 버튼과 허브 연계로 판정한다.

### 배포본 기능별 대조 (`b2951b4`, 이번 개발 이전)

| 사용자 동작 | 7778 화면 | 다른 경로와 남은 일 | 기준 소스 |
|---|---|---|---|
| 메시지를 보내고 기록을 이어 본다 | 방 생성·전환, 읽음, 이전 글, 초안·확정 답변, 재연결 가능 | 접수 불명은 자동 재전송하지 않는다. 같은 방·본문을 수동 재전송하면 기존 요청 ID 재사용 | `workspace.rs:116-164`, `rpc_send.rs:26-54`, `hub/tests/watch.rs` |
| 이전 글을 인용한다 | 인용 작성기·원문 이동 없음 | `web.send.reply_to`는 동일 방에서만 허용. Discord 전달 메시지의 외부 본문과 웹 내부 인용은 구분 | `hub/src/relay/web/mod.rs:194-215`, `crates/app/src/ops.rs:454-463` |
| 파일을 교환한다 | 수신 파일 다운로드만 | Lead가 보내는 파일은 있음. 브라우저 업로드·파일만 보내기·취소/한도가 없음 | `hub/src/relay/web/mod.rs:206-219,323-340`, `crates/app/src/transcript.rs:604-620` |
| 게시 질문에 답한다 | 번호 선택지 | `web.answer`에는 자유답변도 있으나 입력 UI 없음. 추천 번호 0/1 기준 및 답변 후 같은 ID 카드 재조회 확인 필요 | `hub/src/hub/tool.rs:401-418`, `crates/app/src/transcript.rs:624-644`, `crates/app/src/board.rs:111-114,810-815` |
| 진행 중 OMP가 질문·권한을 요청한다 | 기존에는 없음. 실제 fixture는 `live/blocked`인데 웹은 시작 명령을 안내 | `web.dialogs`는 원시 Lead/Lane 대화상자; 번호 선택형 게시 글과 다름. 허용/거절·입력·편집·복수/HTML 양식, 취소·종료·세션 교체별 계약 필요. Tern은 터미널에서, 비밀 입력 및 비용 판단은 별도 경로 | `hub/src/host/dialogs.rs:193-210,314-405,679-728`, `crates/app/src/ui/events.rs:9-21` |
| 부재 뒤 다시 들어온다 | 방별 미확인 건수 | `away`, `form_default_after`는 설정에 남지만 웹 인입에는 대응 트리거가 없음. 요청 시 `digest`는 허브 이벤트 요약이지 자동 복귀 요약이 아님. 추천/시간 경과를 권한 승인으로 쓰지 않음 | `hub/src/config/mod.rs:165-181`, `hub/src/relay/discord/away.rs`, `hub/src/hub/tool.rs:225-261` |
| 작업 스레드와 결과를 관리한다 | 기존 스레드 링크·방 대화만 | Lane list/read/pause/resume/interrupt/send/close와 기존 답변 경로는 UI와 별개. 생성/재개·park/abandon·claim/object·보고 이력·ceiling/우선순위·queue/slot·프로필은 Lead/CLI 권한과 데이터 보존을 전제로 설계 | `hub/src/lanes/record.rs:145-187`, `crates/proto/src/web.rs:233-278`, `hub/src/relay/web/threads.rs` |
| 장애 원인을 보고 복구한다 | 방에 도착한 공지·해제글은 읽을 수 있음 | `web.release`는 방 보류 해제, Lead confirm/release는 접수 불확실 정리. 서로 대체 불가. 보관 스레드 탐색, 전체 알림·mute·작업판, Lead 시작/중단·모델 불일치 복구 경로 없음 | `hub/src/relay/web/mod.rs:341-356`, `hub/src/hub/dispatch.rs:815-837`, `crates/app/src/ui.rs:277-303` |
| 호스트·할당량·서버·모델을 운영한다 | 현재 모델명만 표시 | RSS/디스크/부하·최근 이벤트·provider quota·실행 작업, worker list/check/doctor, Lead/Lane 모델 picker(모델·effort·검증된 live handle), fallback/idle 상태를 화면에 연결해야 함 | `hub/src/jobs/ops/render.rs`, `hub/src/hub/web_models.rs:1-9`, `hub/src/hub/web_ops.rs:49-80`, `crates/app/src/board.rs:44-118` |
| 감시 작업과 릴리스를 운영한다 | GitHub·PR·메일·백업·호스트·quota 알림을 해당 방에서 열람 | 설정 작업 list/enable/disable/dry run과 Lead 명령 출력 watch는 다름. PR 추적·설정 reload·재시작·업데이트 등은 원래 소유자 요청 검증 후에만. CLI 동작을 일괄 게이트 공개하지 않음 | `hub/src/jobs/ops/mod.rs:109-130`, `hub/src/hub/owner.rs:47-65`, `hub/src/hub/streams.rs`, `hub/src/hub/updater.rs` |
| 다른 PC에 작업을 맡긴다 | 직접 관리 UI 없음 | 원격 워커 enrol/init/호스트 키 고정·제거·버전 배포는 네이티브 관리. 단순 상태 조회/진단과 머신 권한 변경을 구분. 재접속 시 세션과 검수 자료 보존 확인 필요 | `hub/src/cli/worker.rs`, `hub/src/worker/{enrol,update}.rs`, `hub/src/lanes/remote.rs` |
| 음성으로 대화한다 | 마이크·통화 버튼 없음 | 브라우저 캡처/재생 및 voice.status/join/audio/leave/notes/restart가 존재. 설정 off/키 미비/비용 제한을 유지. 사용자가 시작해야 마이크·유료 자원 사용. voice.reply 및 파일 전사는 직접 브라우저 API 아님 | `crates/app/src/voice.rs:68-111,288-402`, `hub/src/cli/setup_voice.rs:193-230`, `hub/src/hub/voice.rs:426-460` |
| 신규 기기에서 설치·업데이트·롤백한다 | 브라우저 설치 마법사·관리 없음 | 소유자 온보딩은 Lead 경유, 네이티브 setup은 별도. 샘플 설정 변환은 Discord 이력 가져오기가 아님. 로컬 bundle ≠ 관리형 서명 설치. 설치기 신뢰 공개키 미설정, 독립 서명/배포 및 호환성 시험·CI가 남음 | `README.md:45-56`, `hub/src/hub/onboarding.rs:42-145`, `hub/install.sh:16-30`, `hub/scripts/release.sh`, `integrated/src/main.rs:11-46` |

**의도적 제외:** 단일 소유자 앱에는 길드, 봇 초대/권한, 서버 채널 감시 선택기, 외부 사용자 알림, Discord 핀·반응·presence를 그대로 복제하지 않는다. 필요한 의미는 방/스레드·확인/완료 상태·소유자 알림으로 대체한다. `hub/src/relay/mod.rs:9-16`에는 Discord 런타임이 없지만 `hub/src/relay/discord/`와 구 테스트가 저장소에 남아 있다. 전체 허브 테스트가 현재 통과한다고 보지 않는다.

## Decisions (with rationale)
작업을 막는 소유자 승인부터. 출처를 증명할 수 없는 작업은 명확한 소유자 전용 경로에서만 처리. 비밀/결제/영구 승인 자동화 금지. 원본 자체가 없앤 기능을 무조건 복제하지 않는다.

## Scope IN
현 웹 제품의 기능 차이, 최신 원본의 별도 차이, 순서와 판정 기준, 결정 뒤 첫 개발 단위.

## Scope OUT (Must NOT have)
Discord API·토큰·서버 재도입, 권한 우회, 유료 호출 테스트, 운영 DB 수정.

## Open questions
해결: 사용자가 web-compatible을 선택했다. 기존 저장 데이터·설정·Lead/Lane 동작을 유지한다.

## Approval gate
status: approved
1차 검토(ParityPlanCheck, a58ea27ebd86a8377786f99fdd7b6061c805236d3c2421d9eb2fb1d2e0760f7c)는 일반 답변 우회/원시 폼·다른 조회/교체된 요청 및 중복/터미널 경계를 지적했다. 계획 검증 조건에 반영했다. 2차 검토(ParityClosure)는 위 해시에 대해 승인했다. 이는 제품 기능 통과 판정이 아니다.

## 개발 적용 기록 — 1단계

- 구현: 소유자 승인함에서 로컬 헤드리스 Lead/Lane의 안전하게 표시 가능한 `eval`·`bash` 권한 요청을 1회 허용하거나 거부한다. 원시 CLI 답변·대화상자 조회는 웹으로 전달하지 않는다. 세션별로 새로 열린 건에만 유효한 표식을 사용한다. Tern·원격 워커·일반 OMP 양식은 이번 대상이 아니다.
- 검증: `cargo test --offline --locked -p proto web::tests` 3개, `-p gate --lib serve::tests` 21개, `-p app --bin app` 20개, `hub`의 `cargo test --offline --lib --test web_approvals approval` 12개, `--test watch -- --skip idle_rss_by_rooms` 5개 통과. 마지막 항목은 채팅 회귀 검사이며 성능 측정은 하지 않았다.
- 실제 배포 형식의 WASM과 허브 릴리스 바이너리로 별도 포트에서 확인했다. 두 Chromium 탭에 보이던 동일 요청을 처리한 뒤 fixture가 받은 프레임은 한 건이었다. 이어진 별도 요청에서도 거부 한 건을 수신했다. 최종 응답 목록은 `Approve`, `Deny`였고 새로고침 후 남은 카드는 0건이었다. HTML 태그를 포함한 명령은 글자로 보였고 엘리먼트가 생성되지 않았다. 승인 off 인스턴스는 CLI에서 `live/blocked`였지만 웹의 결정 버튼과 OMP 응답은 모두 0건이었다.
- 모바일 390×844와 데스크톱 1200×820에서 승인함을 확인했다. 운영 7778과 제공사 계정은 시험에 사용하지 않았다. 원본의 변경을 자동 병합하지 않았고 커밋·푸시·운영 재배포도 하지 않았다.
