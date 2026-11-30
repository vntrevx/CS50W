//! `gate`: the PC side of the Cataly mobile app. It bridges the app's WebSocket (reached over the
//! tailnet through `tailscale serve`) to the local Cataly hub control socket.

mod hub;
mod pair;
mod serve;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage:
  gate status                                  print the hub status
  gate pair                                    issue a pairing token for one phone
  gate serve --login LOGIN [--listen ADDR]     bridge the app to the hub (ADDR defaults to 127.0.0.1:7778)";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["status"] => status().await,
        ["pair"] => issue_token(),
        ["serve", rest @ ..] => match serve_args(rest) {
            Ok((listen, login)) => serve(listen, login).await,
            Err(e) => fail(&format!("{e}\n{USAGE}"), 2),
        },
        _ => fail(USAGE, 2),
    }
}

fn fail(message: &str, code: u8) -> ExitCode {
    eprintln!("gate: {message}");
    ExitCode::from(code)
}

fn socket() -> PathBuf {
    hub::socket_path(
        |key| std::env::var_os(key),
        rustix::process::getuid().as_raw(),
    )
}

async fn status() -> ExitCode {
    let socket = socket();
    match hub::call(&socket, "status", serde_json::json!({})).await {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e.to_string(), 1),
        },
        Err(e) => fail(&format!("{e} ({})", socket.display()), 1),
    }
}

fn issue_token() -> ExitCode {
    let Some(path) = pair::tokens_path(|key| std::env::var_os(key)) else {
        return fail("HOME is not set", 1);
    };
    match pair::issue(&path) {
        Ok(token) => {
            println!("{token}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&format!("{}: {e}", path.display()), 1),
    }
}

fn serve_args(rest: &[&str]) -> Result<(SocketAddr, String), String> {
    let mut listen = SocketAddr::from(([127, 0, 0, 1], 7778));
    let mut login = None;
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(format!("{flag} needs a value"))?;
        match *flag {
            "--listen" => {
                listen = value
                    .parse()
                    .map_err(|e| format!("--listen {value}: {e}"))?;
            }
            "--login" => login = Some((*value).to_owned()),
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    // The login header is only trustworthy when `tailscale serve` is the one connecting.
    if !listen.ip().is_loopback() {
        return Err(format!("--listen {listen}: must be a loopback address"));
    }
    Ok((listen, login.ok_or("--login is required")?))
}

async fn serve(listen: SocketAddr, login: String) -> ExitCode {
    let Some(tokens) = pair::tokens_path(|key| std::env::var_os(key)) else {
        return fail("HOME is not set", 1);
    };
    let config = serve::Config {
        login,
        socket: socket(),
        tokens,
    };
    eprintln!(
        "gate: listening on {listen}, hub {}, tokens {}",
        config.socket.display(),
        config.tokens.display()
    );
    match serve::run(listen, config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&format!("{listen}: {e}"), 1),
    }
}
