//! `gate` bridges the app's WebSocket to the local Cataly hub socket, either on this machine
//! or through `tailscale serve`.

mod access;
mod hub;
mod pair;
mod serve;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage:
  gate status                                             print the hub status
  gate pair                                               issue a pairing token
  gate serve --login LOGIN [--web-dir DIR] [--listen ADDR] serve through tailscale serve
  gate serve --local --web-dir DIR [--listen ADDR]         serve the web app and bridge it locally
  ADDR defaults to 127.0.0.1:7778";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["status"] => status().await,
        ["pair"] => issue_token(),
        ["serve", rest @ ..] => match serve_args(rest) {
            Ok((listen, mode)) => serve(listen, mode).await,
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

fn serve_args(rest: &[&str]) -> Result<(SocketAddr, serve::Mode), String> {
    let mut listen = SocketAddr::from(([127, 0, 0, 1], 7778));
    let mut local = false;
    let mut login = None;
    let mut web_dir = None;
    let mut it = rest.iter().copied();
    while let Some(flag) = it.next() {
        match flag {
            "--local" => local = true,
            "--listen" => {
                let value = it.next().ok_or("--listen needs an address")?;
                listen = value
                    .parse()
                    .map_err(|e| format!("--listen {value}: {e}"))?;
            }
            "--login" => {
                let value = it.next().ok_or("--login needs a login")?;
                if value.is_empty() || value.starts_with("--") {
                    return Err("--login needs a login".into());
                }
                login = Some(value.to_owned());
            }
            "--web-dir" => {
                let value = it.next().ok_or("--web-dir needs a directory")?;
                if value.is_empty() || value.starts_with("--") {
                    return Err("--web-dir needs a directory".into());
                }
                web_dir = Some(PathBuf::from(value));
            }
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    // The local app is not exposed to the network, and Tailnet mode trusts its local proxy.
    if !listen.ip().is_loopback() {
        return Err(format!("--listen {listen}: must be a loopback address"));
    }
    let mode = match (local, login, web_dir) {
        (true, Some(_), _) => return Err("--local and --login are mutually exclusive".into()),
        (true, None, Some(dir)) => serve::Mode::Local(dir),
        (true, None, None) => return Err("--local requires --web-dir".into()),
        (false, Some(owner), web_dir) => serve::Mode::Tailnet { owner, web_dir },
        (false, None, _) => return Err("either --login or --local is required".into()),
    };
    Ok((listen, mode))
}

async fn serve(listen: SocketAddr, mode: serve::Mode) -> ExitCode {
    let Some(tokens) = pair::tokens_path(|key| std::env::var_os(key)) else {
        return fail("HOME is not set", 1);
    };
    let config = serve::Config {
        socket: socket(),
        tokens,
    };
    match serve::run(listen, config, mode).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&format!("{listen}: {e}"), 1),
    }
}

#[cfg(test)]
#[test]
fn serve_requires_one_mode_and_a_loopback_listener() -> Result<(), String> {
    for args in [
        &[][..],
        &["--local"],
        &["--web-dir", "public"],
        &["--local", "--web-dir", "public", "--login", "owner"],
        &["--local", "--web-dir", "public", "--listen", "0.0.0.0:7778"],
        &["--login", "owner", "--listen", "[::]:7778"],
    ] {
        assert!(serve_args(args).is_err(), "{args:?}");
    }

    let (listen, mode) = serve_args(&["--local", "--web-dir", "public"])?;
    assert_eq!(listen, SocketAddr::from(([127, 0, 0, 1], 7778)));
    assert!(
        matches!(&mode, serve::Mode::Local(dir) if dir.as_path() == std::path::Path::new("public"))
    );
    let (listen, mode) = serve_args(&["--listen", "[::1]:8000", "--login", "owner"])?;
    assert_eq!(
        listen,
        SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 8000))
    );
    assert!(matches!(&mode, serve::Mode::Tailnet { owner, web_dir: None } if owner == "owner"));
    let (_, mode) = serve_args(&["--login", "owner", "--web-dir", "public"])?;
    assert!(
        matches!(&mode, serve::Mode::Tailnet { owner, web_dir: Some(dir) }
            if owner == "owner" && dir.as_path() == std::path::Path::new("public"))
    );
    Ok(())
}
