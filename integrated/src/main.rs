//! The normal Cataly CLI plus an authenticated web gateway inside the hub runtime.
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("web") {
        // Includes internal CLI invocations and the extension used by hosted sessions.
        return cataly::run();
    }
    let flags: Vec<_> = args.collect();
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
