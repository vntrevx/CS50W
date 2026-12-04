//! The normal Cataly CLI plus an authenticated web gateway inside the hub runtime.
use std::process::ExitCode;

const WEB_USAGE: &str = "Usage: cataly-web [web [--local | --login LOGIN] --web-dir DIR [--listen LOOPBACK:PORT]]
       cataly-web pair
       cataly-web help

With no arguments, serve the adjacent public/ directory at http://127.0.0.1:7778/.
Use `help` for hub, session, and worker commands.";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let flags: Vec<String> = match args.next().as_deref() {
        Some("pair") if args.len() == 0 => return gate::issue_pairing_token(),
        Some("web") if args.len() > 0 => {
            let flags: Vec<String> = args.collect();
            if flags.len() == 1 && matches!(flags[0].as_str(), "--help" | "-h") {
                println!("{WEB_USAGE}");
                return ExitCode::SUCCESS;
            }
            flags
        }
        None | Some("web") | Some("hub") if args.len() == 0 => {
            // The generated user service invokes `hub`; resolve assets relative
            // to the installed binary rather than the service's working directory.
            let public = match std::env::current_exe() {
                Ok(exe) => exe.with_file_name("public"),
                Err(error) => {
                    eprintln!("cataly-web: cannot locate installed assets: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let Ok(public) = public.into_os_string().into_string() else {
                eprintln!("cataly-web: the installed asset path is not valid UTF-8");
                return ExitCode::FAILURE;
            };
            vec!["--local".into(), "--web-dir".into(), public]
        }
        _ => return cataly::run(),
    };
    cataly::run_with_gateway(move |hub| async move {
        let flags: Vec<_> = flags.iter().map(String::as_str).collect();
        gate::embedded::serve(
            &flags,
            hub.socket_path().to_owned(),
            move |id, params, out| {
                let hub = hub.clone();
                async move { hub.follow(id, params, out).await }
            },
        )
        .await
    })
}
