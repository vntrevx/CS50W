# Cataly Web

Cataly 허브와 웹 게이트를 한 프로세스로 실행하는 로컬 웹앱입니다. `hub/`에는 [Cataly 원본](https://github.com/vntrevx/Cataly/tree/8ef1e227cb66b63e7e272b2bf2555bb1e8965cb0)에서 가져온 허브·CLI·OMP 확장이 들어 있습니다. 소스 라이선스와 저작권 고지는 `hub/LICENSE`, `hub/NOTICE`에 있습니다.

## 시작하기

1. OMP에서 사용할 모델을 인증해 둡니다. 웹 채팅에는 Discord 계정·서버·봇 토큰이 필요 없습니다. OMP 로그인과 음성 공급자 키는 서로 다른 설정입니다.
2. 저장소 루트에서 Dioxus CLI 0.7.10과 `wasm32-unknown-unknown` 타깃으로 소스 번들을 만듭니다. 다음은 백업·사용자 서비스를 켜지 않는 최초 수동 설치 예시입니다.

   ```sh
   release="$HOME/.local/share/cataly-web-source"
   mkdir -p "$release"
   scripts/build-web-release "$release/web"
   # 새 설치에서만: OMP가 이 빌드의 확장을 찾도록 연결합니다. 기존 링크를 덮어쓰지 않습니다.
   extensions="${PI_CODING_AGENT_DIR:-$HOME/.omp/agent}/extensions"
   mkdir -p "$extensions"
   ln -s "$release/web/cataly.ts" "$extensions/cataly.ts"
   export PATH="$release/web:$PATH"  # 이 릴리스의 cataly CLI를 사용
   # provider/id 대신 OMP에서 인증한 실제 모델 이름을 입력합니다.
   cataly setup --lead-model provider/id --backup off --service off --approvals off
   cataly doctor
   "$release/web/cataly-web"
   ```

   실행 파일과 `public/`을 같은 릴리스 디렉터리에 두세요. 인자 없이 실행하면 자기 옆의 자산을 사용해 `127.0.0.1:7778`에 바인딩합니다. 빌드 스크립트는 기존 릴리스 디렉터리를 덮어쓰지 않습니다.

3. 같은 Linux 계정의 브라우저에서 `http://127.0.0.1:7778/`을 열면 코드 입력 없이 채팅할 수 있습니다. 게이트는 연결을 연 브라우저 소켓의 소유자를 확인합니다. 페어링이 필요한 환경에서는 `"$release/web/cataly-web" pair`로 접속 코드를 발급합니다.

대화 사이의 RAM 사용량을 줄이려면 Cataly 설정의 기존 `[lead]`에 `idle_sleep = "5m"`을 지정합니다(기본값 `2h`). 작업·승인·활성 Lane 등이 남아 있으면 재우지 않습니다. 완전히 유휴인 Lead는 OMP를 종료하고 다음 입력에서 같은 세션을 재개합니다. 재개 직후의 첫 응답에는 프로세스 시작 시간이 추가되며, 대화 중인 OMP의 사용량을 줄이는 옵션은 아닙니다.

### 설치 점검, 업데이트와 롤백

`cataly doctor --json`은 버전·대상 플랫폼, `public/index.html`, 현재 버전의 OMP 확장 링크, 설정 파일, Lead 모델 설정과 OMP 실행 파일을 확인합니다. 서버나 모델을 시작하지 않고 파일도 수정하지 않습니다. `ok: false`이면 실패한 항목부터 확인하세요. 공급자 로그인이나 원격 계정 상태까지 확인하는 명령은 아닙니다.

서명 배포본의 설치기는 `hub/install.sh`입니다. **신뢰할 수 있는 설치기와 독립적으로 확인한 릴리스 공개 키**, Ed25519를 지원하는 OpenSSL 3 이상이 필요합니다(macOS의 기본 LibreSSL과 다릅니다). 공개 배포 키가 내장되지 않은 소스 스냅샷만 있다면 위 소스 빌드 경로를 사용하세요. 다운로드한 파일 안의 키를 그대로 신뢰하지 마세요.

```sh
# 서명 배포판만: 현재 호스트용 자산·체크섬·서명 파일이 들어 있는 디렉터리
sh hub/install.sh "$assets"
cataly status --install --json
cataly update --from "$new_assets"
cataly rollback --expect "$previous_version"
```

설치기는 서비스를 시작하지 않습니다. 관리형 업데이트와 롤백은 실행 중인 허브를 재시작할 수 있습니다. 파일만 전환하려면 `--no-restart`를 사용하세요. 롤백은 프로그램·확장·웹 자산을 이전 버전으로 되돌리는 동작이지 대화 DB나 설정을 과거 시점으로 덮어쓰는 동작이 아닙니다. 자체 소스 번들은 새 디렉터리에 빌드하고, 이전 디렉터리를 보존하세요. 관리형 설치의 버전 기록이 없는 소스 번들에 `cataly rollback`을 사용하지 마세요.

### 포트나 웹 자산 경로를 직접 지정하기

이 모드는 저장소의 `hub/`를 빌드해 **허브 자체를 시작**합니다. 별도의 Cataly 체크아웃은 필요하지 않습니다. 같은 상태 디렉터리를 쓰는 허브를 두 개 띄우지 마세요.

```sh
"$release/web/cataly-web" web --local --listen 127.0.0.1:7778 --web-dir "$release/web/public"
```

Lead 이벤트는 허브에서 브라우저 연결로 직접 스트리밍합니다. CLI와 다른 제어 요청은 허브의 Unix 소켓을 사용합니다.

다른 기기에서 사용하려면 `--local` 대신 `--login <Tailscale 로그인>`으로 게이트를 실행하고, Tailscale Serve로 게이트의 루프백 주소를 **tailnet 내부**에 HTTPS로 프록시합니다. 이 모드는 등록된 Tailscale 로그인과 연결 코드를 모두 확인합니다. 게이트를 일반 네트워크에 직접 노출하지 마세요.

이 앱은 한 사람이 신뢰하는 로컬 계정에서 쓰는 도구입니다. Linux에서는 게이트가 연결을 열 때 소켓 소유자와 프로세스를 확인하며, 허브가 실행 중인 Lead·Lane에서 온 것으로 확인한 연결은 거부합니다. 이 검사는 같은 OS 계정의 프로그램을 서로 격리하는 샌드박스가 아닙니다. 신뢰하지 않는 프로그램에 소유자 계정이나 페어링 파일을 공유하지 마세요. Linux 밖에서는 같은 방식으로 소켓 소유자를 확인할 수 없어 페어링 토큰이 필요합니다.

보내기를 누르면 내 메시지가 즉시 `전송 중`으로 표시되고, 허브가 접수하면 같은 말풍선에서 표시가 사라집니다. 접수 여부를 확인할 수 없을 때는 `접수 확인 불가`로 남으며 자동으로 재전송하지 않습니다. 스트리밍을 지원하는 허브에서는 답변의 첫 텍스트부터 같은 말풍선에 이어 표시하고 완료 시 최종 답변으로 확정합니다. 중간 텍스트를 보내지 않는 허브나 모델은 완성된 답변만 표시합니다. 생성 중인 텍스트는 별도 대화 기록으로 저장하지 않습니다.

**승인·질문함**은 현재 대화방이 아닌 소유자 전체의 목록입니다. 로컬 헤드리스 Lead·Lane이 보낸 일반 질문은 이곳에서 답하거나 취소할 수 있습니다. `[web] remote_approvals = true`를 설정하면 안전하게 표시 가능한 `eval`·`bash` 권한 요청도 한 번 허용하거나 거부할 수 있습니다. 비밀 입력, 지출, 영구 권한, 해석할 수 없는 양식은 브라우저로 넘기지 않습니다. Tern과 원격 워커의 대화상자는 해당 세션에서 확인하세요.

대화방 메시지의 **인용**을 누르면 원문을 지정해 보낼 수 있습니다. **첨부**는 메시지당 최대 4개, 합계 448 KiB이며 글 없이 파일만 보내도 됩니다. 전달이 불확실하면 먼저 원래 대화를 확인하세요. **전달 복구**에서 방 보류를 해제하는 것은 다음 대기 요청을 진행하는 동작이고, Lead의 **미도착 · 다시 전달**은 선택한 메시지를 다시 보내는 동작입니다.

**이 요청에서 Lane 열기**는 내 메시지를 원문으로 삼아 별도 작업을 시작합니다. `[lanes].model`과 `[lanes].cwd`를 설정하거나, `[lanes.repos]`에 `product = "/내/저장소"`처럼 등록한 체크아웃을 선택하세요. Git 저장소에서는 현재 커밋을 기준으로 작업 전용 워크트리를 만듭니다. 완료 조건에는 새로 만들어질 파일의 상대 경로를 적습니다. 자동 검사가 확인하는 것은 그 파일의 존재이지 내용의 품질이 아닙니다. **Lane 작업**에서 검사 결과와 보고를 확인한 뒤 보완을 지시하거나 검수를 승인하세요.

**운영**에서는 작업을 시험 실행하거나 보류하고, 알림의 발생·해제와 읽음 상태를 구별하며, 실행 중인 Lead 또는 Lane의 모델·effort를 검토한 뒤 바꿀 수 있습니다. 사용량은 저장된 값만 보여줍니다. **음성 통화**는 공급자·단가·한도를 확인하고 동의해야 마이크를 엽니다. 창을 닫으면 통화도 끝나며, 노트는 다시 열어 확인할 수 있습니다.

전체 기능의 이전 범위는 [기능 대조표](doc/drafts/web-parity.md#배포본-기능별-대조-b2951b4-이번-개발-이전)와 [단계별 완료 기준](doc/plans/web-parity.md)에 있습니다.

### 기존 허브 설정 옮기기

기존 파일에 `[discord]` 또는 `kind = "discord"`가 있으면 새 허브는 그대로 시작하지 않습니다. 새 릴리스의 `cataly`로 변환 내용을 먼저 확인하세요. 첫 명령은 파일을 변경하지 않습니다.

```sh
"$release/web/cataly" config migrate --file "$config" --json
# 위 결과의 before 값을 확인한 뒤, 같은 파일에 적용할 때만:
"$release/web/cataly" config migrate --file "$config" --write --expect "$before"
"$release/web/cataly" config check --file "$config"
```

`config`에는 옮길 파일 경로를, `before`에는 미리보기에서 확인한 해시를 지정합니다. 원본은 같은 디렉터리의 `<파일명>.pre-web`에 보관합니다. 어떤 웹 방으로 옮길지 알 수 없는 메모나 충돌하는 설정이 있으면 변환하지 않습니다. 이 명령은 설정만 옮기며 Discord 서버의 과거 메시지를 다운로드하지 않습니다.

### Cataly에만 OMP 요청 준비 최적화 적용하기

`patches/omp-v19.4.2-prelude-listing.patch`는 OMP가 모델에 도구 목록을 보낼 때 브라우저 도움말 본문을 불필요하게 만드는 작업을 제거합니다. [OMP 소스](https://github.com/can1357/oh-my-pi/tree/v19.4.2)의 `v19.4.2` 전용이며, 웹앱만 빌드해서는 적용되지 않습니다.

1. 깨끗한 OMP `v19.4.2` 체크아웃에서 `git apply --check /absolute/path/to/cataly_app/patches/omp-v19.4.2-prelude-listing.patch`로 확인한 뒤 같은 명령에서 `--check`를 빼고 적용합니다.
   이어서 같은 방식으로 `patches/omp-v19.4.2-stable-tools.patch`를 확인하고 적용합니다. 두 번째 패치는 변경되지 않은 도구 목록의 재생성을 피합니다. 도구·설정 변경 감지와 절전 방지 동작은 유지합니다.
   Linux에서 같은 OMP 프로세스의 여러 턴이 겹칠 때는 `patches/omp-v19.4.2-linux-idle-lease.patch`도 같은 방식으로 적용할 수 있습니다. 같은 사유의 유휴 절전 방지 잠금만 공유합니다. 단독 턴의 첫 잠금, 마지막 턴의 해제, 화면·시스템 절전 설정은 그대로입니다.
   `patches/omp-v19.4.2-lazy-model-selection.patch`는 `--model 공급자/모델`처럼 속도 접미사가 없는 선택에서 전체 모델 목록을 만들지 않습니다. 전체 목록을 요청하거나 속도 접미사와 실제 모델 이름을 구분해야 할 때는 기존 조회를 유지합니다.
2. OMP의 빌드 절차에 따라 해당 버전의 네이티브 애드온과 의존성을 준비하고, `packages/coding-agent`에서 `bun run build`로 `dist/omp`를 만듭니다.
3. Cataly 설정의 `[omp] path`를 빌드한 실행 파일의 절대 경로로 지정합니다. 기존 대화가 끝난 뒤 허브와 Lead를 다시 시작하면 새 프로세스에서 적용됩니다. 시스템 공용 `omp`는 교체할 필요가 없습니다.
   Linux에서 대화 중 메모리를 줄이려면 `install -m755 /absolute/path/to/cataly_app/scripts/omp-low-memory /path/to/dist/omp-low-memory`로 실행기를 `omp` 옆에 설치한 뒤, `[omp] path`를 이 실행기의 절대 경로로 지정합니다. Bun 1.4.5의 가비지 컬렉터에 작은 메모리 환경을 가정하도록 하는 설정이며, 256 MiB의 메모리 상한을 거는 것은 아닙니다. 긴 대화나 큰 도구 결과에서는 수집 비용이 늘 수 있습니다. 원래 `omp` 경로를 지정하면 되돌릴 수 있습니다.
