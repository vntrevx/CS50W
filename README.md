# Cataly Web

Cataly의 Lead와 브라우저에서 대화하는 독립 웹앱입니다. 브라우저는 웹 게이트의 같은 주소에서 접속하고, 게이트는 이 컴퓨터의 [Cataly](https://github.com/vntrevx/Cataly) 허브에 Unix 소켓으로 연결합니다. Discord 계정, 서버, 봇 토큰은 필요하지 않습니다. OMP 실행과 모델 인증은 기존 Cataly 호스트에서 담당합니다.

## 시작하기

1. Cataly와 OMP가 설치된 컴퓨터에서 Cataly 설정 파일(`~/.config/cataly/config.toml` 또는 `$XDG_CONFIG_HOME/cataly/config.toml`)에 `[lead]`의 `model`을 현재 사용 중인 OMP의 `provider/id`로 설정합니다. 필요하면 `cwd`도 작업할 절대 경로로 지정합니다. 웹 전용 설정에는 채팅 릴레이 항목을 추가하지 않아도 됩니다. `cataly config check`로 검증한 뒤 `cataly hub`를 실행하세요. Lead 자동 시작을 끈 경우 `cataly lead start`로 시작합니다.
2. 이 저장소 루트에서 Dioxus CLI 0.7.10과 `wasm32-unknown-unknown` 타깃으로 웹앱을 빌드합니다.

   ```sh
   dx build --package app --web --release
   cargo run -p gate -- pair
   cargo run -p gate -- serve --local --web-dir target/dx/app/release/web/public
   ```

3. 같은 컴퓨터의 브라우저에서 `http://127.0.0.1:7778/`을 열고 `gate pair`가 출력한 코드를 입력합니다. 연결이 확인되면 요청을 보내고 Lead의 최근 메시지를 읽을 수 있습니다. `CATALY_SOCKET`을 지정해서 허브를 실행했다면 게이트에도 같은 값을 지정합니다.

다른 기기에서 사용하려면 `--local` 대신 `--login <Tailscale 로그인>`으로 게이트를 실행하고, Tailscale Serve로 게이트의 루프백 주소를 **tailnet 내부**에 HTTPS로 프록시합니다. 이 모드는 등록된 Tailscale 로그인과 연결 코드를 모두 확인합니다. 게이트를 일반 네트워크에 직접 노출하지 마세요.

웹 화면은 Lead 대화에 집중합니다. 전송을 확인한 요청은 브라우저 탭에 표시하고, 답변은 허브의 최근 세션 이벤트에서 가져옵니다. 새로고침 후에는 허브가 보관 중인 답변만 다시 불러옵니다. 음성, 알림 패널, Lane 관리, 대화상자 승인은 웹 화면에서 제공하지 않습니다.
