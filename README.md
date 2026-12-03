# Cataly Web

Cataly의 Lead와 브라우저에서 대화하는 독립 웹앱입니다. 웹 게이트를 [Cataly](https://github.com/vntrevx/Cataly) 허브와 한 프로세스에서 실행하거나, 이미 실행 중인 허브에 Unix 소켓으로 연결할 수 있습니다. Discord 계정, 서버, 봇 토큰은 필요하지 않습니다. OMP 실행과 모델 인증은 기존 Cataly 호스트에서 담당합니다.

## 시작하기

1. Cataly와 OMP가 설치된 컴퓨터에서 Cataly 설정 파일(`~/.config/cataly/config.toml` 또는 `$XDG_CONFIG_HOME/cataly/config.toml`)에 `[lead]`의 `model`을 현재 사용 중인 OMP의 `provider/id`로 설정합니다. 필요하면 `cwd`도 작업할 절대 경로로 지정합니다. 웹 전용 설정에는 채팅 릴레이 항목을 추가하지 않아도 됩니다. `cataly config check`로 검증한 뒤 `cataly hub`를 실행하세요. Lead 자동 시작을 끈 경우 `cataly lead start`로 시작합니다.
2. 이 저장소 루트에서 Dioxus CLI 0.7.10과 `wasm32-unknown-unknown` 타깃으로 웹앱을 빌드합니다.

   ```sh
   release=$(mktemp -d)
   scripts/build-web-release "$release/web"
   cargo run -p gate -- serve --local --web-dir "$release/web/public"
   ```

   배포용 디렉터리는 매번 새로 만듭니다. Rust 컴파일 캐시는 재사용하지만 이전 버전의 JS·Wasm 파일은 새 릴리스에 복사하지 않습니다.

3. 같은 Linux 계정의 브라우저에서 `http://127.0.0.1:7778/`을 열면 코드 입력 없이 채팅할 수 있습니다. 게이트는 연결을 연 브라우저 소켓의 소유자를 확인합니다. Linux가 아닌 호스트에서는 `gate pair`를 사용합니다. `CATALY_SOCKET`을 지정해서 허브를 실행했다면 게이트에도 같은 값을 지정합니다.

대화 사이의 RAM 사용량을 줄이려면 Cataly 설정의 기존 `[lead]`에 `idle_sleep = "5m"`을 지정합니다(기본값 `2h`). 작업·승인·활성 Lane 등이 남아 있으면 재우지 않습니다. 완전히 유휴인 Lead는 OMP를 종료하고 다음 입력에서 같은 세션을 재개합니다. 재개 직후의 첫 응답에는 프로세스 시작 시간이 추가되며, 대화 중인 OMP의 사용량을 줄이는 옵션은 아닙니다.

### 허브와 게이트를 한 프로세스에서 실행하기

`cataly::run_with_gateway`를 제공하는 Cataly 소스가 필요합니다. 이 모드는 기존 허브에 붙는 것이 아니라 **허브 자체를 시작**하므로 같은 상태 디렉터리를 사용하는 `cataly hub`나 같은 포트의 `gate serve`를 동시에 띄우지 마세요. 위와 같은 Lead 설정과 웹앱 빌드를 사용합니다.

```sh
# 최초 한 번: 웹앱과 함께 검증한 허브 커밋을 받습니다.
git clone --branch feat/lead-event-stream --single-branch https://github.com/vntrevx/Cataly.git integrated/upstream
git -C integrated/upstream switch --detach 8ef1e227cb66b63e7e272b2bf2555bb1e8965cb0
cargo build --manifest-path integrated/Cargo.toml --locked --release
cargo run --manifest-path integrated/Cargo.toml --locked --release -- web --local --web-dir "$release/web/public"
```

브라우저 주소와 접속 방법은 분리 모드와 같습니다. 통합 모드의 Lead 이벤트는 중간 Unix 소켓 없이 웹 연결의 출력 큐로 전달됩니다. 다른 제어 요청과 기존 CLI는 허브의 제어 소켓을 계속 사용합니다.

다른 기기에서 사용하려면 `--local` 대신 `--login <Tailscale 로그인>`으로 게이트를 실행하고, Tailscale Serve로 게이트의 루프백 주소를 **tailnet 내부**에 HTTPS로 프록시합니다. 이 모드는 등록된 Tailscale 로그인과 연결 코드를 모두 확인합니다. 게이트를 일반 네트워크에 직접 노출하지 마세요.

보내기를 누르면 내 메시지가 즉시 `전송 중`으로 표시되고, 허브가 접수하면 같은 말풍선에서 표시가 사라집니다. 접수 여부를 확인할 수 없을 때는 `접수 확인 불가`로 남으며 자동으로 재전송하지 않습니다. 스트리밍을 지원하는 허브에서는 답변의 첫 텍스트부터 같은 말풍선에 이어 표시하고 완료 시 최종 답변으로 확정합니다. 중간 텍스트를 보내지 않는 허브나 모델은 완성된 답변만 표시합니다. 생성 중인 텍스트는 별도 대화 기록으로 저장하지 않습니다.

웹 화면은 Lead 대화에 집중합니다. 음성, 알림 패널, Lane 관리, 대화상자 승인은 웹 화면에서 제공하지 않습니다.

### Cataly에만 OMP 요청 준비 최적화 적용하기

`patches/omp-v19.4.2-prelude-listing.patch`는 OMP가 모델에 도구 목록을 보낼 때 브라우저 도움말 본문을 불필요하게 만드는 작업을 제거합니다. [OMP 소스](https://github.com/can1357/oh-my-pi/tree/v19.4.2)의 `v19.4.2` 전용이며, 웹앱만 빌드해서는 적용되지 않습니다.

1. 깨끗한 OMP `v19.4.2` 체크아웃에서 `git apply --check /absolute/path/to/cataly_app/patches/omp-v19.4.2-prelude-listing.patch`로 확인한 뒤 같은 명령에서 `--check`를 빼고 적용합니다.
   이어서 같은 방식으로 `patches/omp-v19.4.2-stable-tools.patch`를 확인하고 적용합니다. 두 번째 패치는 변경되지 않은 도구 목록의 재생성을 피합니다. 도구·설정 변경 감지와 절전 방지 동작은 유지합니다.
   Linux에서 같은 OMP 프로세스의 여러 턴이 겹칠 때는 `patches/omp-v19.4.2-linux-idle-lease.patch`도 같은 방식으로 적용할 수 있습니다. 같은 사유의 유휴 절전 방지 잠금만 공유합니다. 단독 턴의 첫 잠금, 마지막 턴의 해제, 화면·시스템 절전 설정은 그대로입니다.
   `patches/omp-v19.4.2-lazy-model-selection.patch`는 `--model 공급자/모델`처럼 속도 접미사가 없는 선택에서 전체 모델 목록을 만들지 않습니다. 전체 목록을 요청하거나 속도 접미사와 실제 모델 이름을 구분해야 할 때는 기존 조회를 유지합니다.
2. OMP의 빌드 절차에 따라 해당 버전의 네이티브 애드온과 의존성을 준비하고, `packages/coding-agent`에서 `bun run build`로 `dist/omp`를 만듭니다.
3. Cataly 설정의 `[omp] path`를 빌드한 실행 파일의 절대 경로로 지정합니다. 기존 대화가 끝난 뒤 허브와 Lead를 다시 시작하면 새 프로세스에서 적용됩니다. 시스템 공용 `omp`는 교체할 필요가 없습니다.
   Linux에서 대화 중 메모리를 줄이려면 `install -m755 /absolute/path/to/cataly_app/scripts/omp-low-memory /path/to/dist/omp-low-memory`로 실행기를 `omp` 옆에 설치한 뒤, `[omp] path`를 이 실행기의 절대 경로로 지정합니다. Bun 1.4.5의 가비지 컬렉터에 작은 메모리 환경을 가정하도록 하는 설정이며, 256 MiB의 메모리 상한을 거는 것은 아닙니다. 긴 대화나 큰 도구 결과에서는 수집 비용이 늘 수 있습니다. 원래 `omp` 경로를 지정하면 되돌릴 수 있습니다.
