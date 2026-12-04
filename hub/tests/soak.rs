//! Soak runs of the release hub against the fakes, in compressed time (ignored by default):
//! `cargo test --release --test soak -- --ignored --nocapture --test-threads=1`. Every few
//! iterations the hub's resident memory (total, anonymous, file-backed), open descriptors, threads
//! and live tokio tasks are sampled; the report gives each one's slope after the warm-up. Memory
//! that levels off is caches filling; growth with every iteration is retained memory.
//! `CATALY_SOAK_ITER` sets the iterations (default 2000). For bisection, `CATALY_SOAK_SKIP` leaves
//! parts out (comma list of `web`, `send`, `restarts`, `lanes`, `jobs`), and the
//! allocator's `MALLOC_*` and `GLIBC_TUNABLES` variables and `LD_PRELOAD` (a heap sampler, see
//! `docs/measurements.md`) are passed to the hub.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_precision_loss,
    clippy::print_stdout
)]

mod support;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::TestHub;
use support::web::{HOME, Sent, Web};

const WAIT: Duration = Duration::from_secs(30);
/// The web room the ops panel and job notices go to.
const OPS: &str = "ops";

/// One reading of the hub process.
#[derive(Debug, Clone, Copy)]
struct Sample {
    iteration: usize,
    rss_kib: u64,
    anon_kib: u64,
    file_kib: u64,
    fds: u64,
    threads: u64,
    tasks: u64,
}

fn status_field(text: &str, name: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|rest| rest.trim_start_matches(':').split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn sample(hub: &TestHub, iteration: usize) -> Sample {
    let pid = hub.pid();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .count() as u64;
    // A hub built before `tasks` was reported reads 0.
    let tasks = hub.json(&["stats", "--json"])["tasks"]
        .as_u64()
        .unwrap_or(0);
    Sample {
        iteration,
        rss_kib: status_field(&status, "VmRSS"),
        anon_kib: status_field(&status, "RssAnon"),
        file_kib: status_field(&status, "RssFile"),
        fds,
        threads: status_field(&status, "Threads"),
        tasks,
    }
}

/// Least-squares slope of `value` per 1000 iterations over the samples after the warm-up (the first
/// quarter of the run).
fn slope(samples: &[Sample], value: impl Fn(&Sample) -> u64) -> f64 {
    let warm = samples.len() / 4;
    let tail = &samples[warm..];
    let n = tail.len() as f64;
    let mx = tail.iter().map(|s| s.iteration as f64).sum::<f64>() / n;
    let my = tail.iter().map(|s| value(s) as f64).sum::<f64>() / n;
    let (mut num, mut den) = (0.0, 0.0);
    for s in tail {
        let dx = s.iteration as f64 - mx;
        num += dx * (value(s) as f64 - my);
        den += dx * dx;
    }
    if den == 0.0 { 0.0 } else { num / den * 1000.0 }
}

fn report(name: &str, samples: &[Sample]) {
    println!("SOAK {name}: samples (iteration, rss KiB, anon KiB, file KiB, fds, threads, tasks):");
    for s in samples {
        println!(
            "  {} {} {} {} {} {} {}",
            s.iteration, s.rss_kib, s.anon_kib, s.file_kib, s.fds, s.threads, s.tasks
        );
    }
    println!(
        "SOAK {name}: slope per 1000 iterations after warm-up: rss {:.1} KiB, anon {:.1} KiB, \
         file {:.1} KiB, fds {:.2}, threads {:.2}, tasks {:.2}",
        slope(samples, |s| s.rss_kib),
        slope(samples, |s| s.anon_kib),
        slope(samples, |s| s.file_kib),
        slope(samples, |s| s.fds),
        slope(samples, |s| s.threads),
        slope(samples, |s| s.tasks),
    );
}

/// Descriptors, threads and tasks are counts that must not drift: the last sample may exceed the
/// first sample after the warm-up only by what in-flight work holds at one moment.
fn assert_counts_level(samples: &[Sample]) {
    let warm = samples[samples.len() / 4];
    let last = samples[samples.len() - 1];
    assert!(
        last.fds <= warm.fds + 8,
        "descriptors grew: {warm:?} -> {last:?}"
    );
    assert!(
        last.threads <= warm.threads + 8,
        "threads grew: {warm:?} -> {last:?}"
    );
    assert!(
        last.tasks <= warm.tasks + 16,
        "tasks grew: {warm:?} -> {last:?}"
    );
}

fn iterations() -> usize {
    std::env::var("CATALY_SOAK_ITER")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000)
}

/// Whether `CATALY_SOAK_SKIP` leaves this part out.
fn skip(part: &str) -> bool {
    std::env::var("CATALY_SOAK_SKIP").is_ok_and(|v| v.split(',').any(|p| p.trim() == part))
}

/// The hub with the fake OMP (turns and the ask form) as lead and lanes, the owner's web inbox with
/// its ops room, and every job kind: owner jobs on the fake `gh` and OMP, a probe and a cron job.
fn soak_hub() -> TestHub {
    let mut hub = TestHub::new("");
    for (key, value) in std::env::vars_os() {
        let key = key.to_string_lossy().into_owned();
        if key.starts_with("MALLOC_") || key == "GLIBC_TUNABLES" || key == "LD_PRELOAD" {
            hub.env.push((key, PathBuf::from(value)));
        }
    }
    let omp = hub.install_fake("omp");
    let gh = hub.install_fake("gh");
    for f in ["rpc", "turns", "ask"] {
        hub.fixture("omp", f, Some(""));
    }
    hub.fixture("gh", "pr-list.json", Some("[]"));
    let work = hub.root.join("work");
    let tree = hub.root.join("tree");
    for dir in [&work, &tree] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&tree)
        .env("HOME", &hub.root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(git.success());
    let watched = hub.private_file("watched", "x");
    let probe = support::probe(
        "ping",
        r#"["printf", "pong"]"#,
        "destinations = [\"cataly-ops\"]\n",
    );
    hub.write_config(&format!(
        "[omp]\npath = \"{omp}\"\n[lead]\nmodel = \"fake/primary\"\ncwd = \"{work}\"\n\
         [web]\nform_default_after = \"2s\"\n\
         [lanes]\nmodel = \"fake/primary\"\ncwd = \"{work}\"\nobjection = \"2s\"\n\
         [destinations.cataly-ops]\nkind = \"web\"\nroom = \"{OPS}\"\n\n{probe}\
         [jobs.tick]\nkind = \"cron\"\ncron = \"* * * * *\"\nzone = \"UTC\"\nargv = [\"true\"]\ncwd = \"/\"\n\
         [jobs.gh]\nkind = \"github\"\ngh = \"{gh}\"\nnotifications = false\nlogin = \"me\"\n\
         repos = [{{ repo = \"o/r\", authors = [\"me\"] }}]\n\
         [jobs.pr]\nkind = \"pr\"\ngh = \"{gh}\"\nlogin = \"me\"\n\
         [jobs.q]\nkind = \"quota\"\n\
         [jobs.bk]\nkind = \"backup\"\ndir = \"{tree}\"\nname = \"Backup\"\nemail = \"b@example.org\"\n\
         [jobs.h]\nkind = \"health\"\nfiles = [{{ path = \"{watched}\", max_age = \"1h\" }}]\n\
         [jobs.mail]\nkind = \"items\"\nargv = [\"echo\", \"one\"]\n\
         [jobs.host]\nkind = \"pressure\"\n",
        omp = omp.display(),
        work = work.display(),
        gh = gh.display(),
        tree = tree.display(),
        watched = watched.display(),
    ));
    hub
}

fn ready(hub: &TestHub) {
    let web = Web::new(hub);
    hub.until(WAIT, || {
        let lead = hub.json(&["lead", "status", "--json"]);
        (web.status()["state"] == "connected" && lead["phase"] == "live").then_some(())
    });
}

/// Waits for the hub's answer to the owner's message; returns its text.
fn reply(web: &Web<'_>, sent: &Sent) -> String {
    web.answer_to(HOME, sent, WAIT)["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The lead's open form dialog (the fake OMP's `ASK` form); returns its ID.
fn open_form(hub: &TestHub, web: &Web<'_>) -> String {
    hub.until(WAIT, || {
        web.dialogs().into_iter().find_map(|d| {
            (d["owner"] == "lead" && d["dialog"]["kind"] == "form")
                .then(|| d["dialog"]["id"].as_str().unwrap().to_string())
        })
    })
}

fn lane(hub: &TestHub, op: &str, params: &Value) -> Value {
    let out = hub.cli(&["lane", op, "--json", "--params", &params.to_string()]);
    assert!(out.status.success(), "lane {op}: {out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn record(hub: &TestHub, key: &str) -> Value {
    lane(hub, "list", &json!({ "all": true }))
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["key"] == key)
        .cloned()
        .unwrap_or(Value::Null)
}

/// Lanes on the fake OMP, no relays.
fn lane_hub() -> TestHub {
    let hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    for f in ["rpc", "turns"] {
        hub.fixture("omp", f, Some(""));
    }
    let work = hub.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    hub.write_config(&format!(
        "[omp]\npath = \"{}\"\n[lanes]\nmodel = \"fake/primary\"\ncwd = \"{}\"\nobjection = \"2s\"\n",
        omp.display(),
        work.display()
    ));
    hub
}

/// Closed lanes leave no per-lane state in the hub: no spend reader, no turn lock; their bridge
/// links stay within the bound.
#[test]
fn closed_lanes_leave_no_per_lane_state() {
    let mut hub = lane_hub();
    hub.start();
    hub.until(WAIT, || {
        hub.json(&["status", "--json"])["omp"]
            .is_object()
            .then_some(())
    });
    for n in 0..3 {
        lane_cycle(&hub, &format!("c-{n}"));
    }
    let retained = hub.json(&["stats", "--json"])["retained"].clone();
    assert_eq!(retained["lane_spend"], 0, "{retained}");
    assert!(retained["lane_turns"].as_u64().unwrap() <= 1, "{retained}");
    assert!(
        retained["bridge_links"].as_u64().unwrap() <= 3,
        "{retained}"
    );
    assert!(hub.stop().success());
}

fn omp_data(hub: &TestHub) -> PathBuf {
    hub.root.join("bin/omp-data")
}

/// The reconnect key the fake OMP's bridge of this session got (its own hello used the token).
fn bridge_key(hub: &TestHub, session: &str) -> String {
    let file = omp_data(hub).join(format!("bridge-{session}"));
    hub.until(WAIT, || std::fs::read_to_string(&file).ok())
}

/// A lane opened, its bridge connected and disconnected, the lane closed.
fn lane_cycle(hub: &TestHub, key: &str) {
    let opened = lane(
        hub,
        "open",
        &json!({ "key": key, "title": format!("Soak {key}"), "brief": "Do the work.",
                 "checks": [{ "kind": "command", "argv": ["true"] }] }),
    );
    assert_eq!(opened["outcome"], "started", "{opened}");
    let session = record(hub, key)["session_id"].as_str().unwrap().to_string();
    let stream = UnixStream::connect(hub.socket()).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let hello = json!({ "v": 1, "id": 1, "method": "bridge.hello",
        "params": { "ext": 1, "key": bridge_key(hub, &session), "session": session, "agent": "main" } });
    (&stream)
        .write_all(format!("{hello}\n").as_bytes())
        .unwrap();
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).unwrap();
    assert!(answer.contains("\"ok\""), "{answer}");
    drop(stream);
    let closed = lane(hub, "close", &json!({ "key": key, "note": "done" }));
    assert!(!closed.is_null());
    hub.until(WAIT, || {
        (record(hub, key)["state"] == "closed").then_some(())
    });
}

/// Owner messages and replies in the web inbox, form dialogs answered and defaulted, lead restarts,
/// lane cycles with bridge connections, job ticks of every kind and ops notices.
#[test]
#[ignore = "soak; run with --release --ignored --nocapture"]
fn hub_soak() {
    let total = iterations();
    let every = (total / 40).max(1);
    let mut hub = soak_hub();
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let began = Instant::now();
    let mut samples = vec![sample(&hub, 0)];
    let (mut asked, mut expired, mut restarts, mut lanes, mut ticks) = (0, 0, 0, 0, 0);
    let mut owner = 0;
    for i in 0..total {
        // Every fifth iteration is an owner message in the web inbox, each with its request ID
        // (the lead's receipts no longer refuse the 513th within a week, decision 20); the others
        // are `cataly lead send` (no request ID), each a full turn of the lead.
        let on_web = !skip("web");
        if on_web && i % 100 == 50 {
            let sent = web.send(HOME, &format!("ASK {i}"));
            let dialog = open_form(&hub, &web);
            if i % 200 == 50 {
                web.answer_lead(&dialog, &json!({ "data": { "color": "Red" } }))
                    .unwrap();
                assert_eq!(reply(&web, &sent), "picked Red");
                asked += 1;
            } else {
                // Unanswered, the form takes its checked choice after `form_default_after`.
                assert_eq!(reply(&web, &sent), "picked Blue");
                expired += 1;
            }
            owner += 1;
        } else if on_web && i % 5 == 0 {
            let sent = web.send(HOME, &format!("message {i}"));
            assert_eq!(reply(&web, &sent), "ok");
            owner += 1;
        } else if !skip("send") {
            let out = hub.cli(&["lead", "send", &format!("note {i}"), "--quiet"]);
            assert!(out.status.success(), "{out:?}");
        }
        if !skip("restarts") && i % 100 == 60 {
            assert!(hub.cli(&["lead", "stop"]).status.success());
            assert!(hub.cli(&["lead", "start"]).status.success());
            ready(&hub);
            restarts += 1;
        }
        if !skip("lanes") && i % 50 == 40 {
            lane_cycle(&hub, &format!("s-{i}"));
            lanes += 1;
        }
        if !skip("jobs") && i % 20 == 15 {
            for job in ["ping", "tick", "gh", "pr", "q", "bk", "h", "mail", "host"] {
                // A live tick of the same job (the cron job runs every minute) refuses a dry one.
                let out = hub.cli(&["job", "run", job, "--json"]);
                let busy = String::from_utf8_lossy(&out.stderr).contains("is running");
                assert!(out.status.success() || busy, "{out:?}");
                ticks += usize::from(out.status.success());
            }
        }
        if (i + 1) % every == 0 {
            samples.push(sample(&hub, i + 1));
        }
    }
    let notices = web.posts(Some(OPS)).len();
    println!(
        "SOAK hub_soak: {total} iterations in {:.0} s: {owner} owner messages in the web inbox \
         and {} by `lead send`; {asked} forms answered, {expired} forms defaulted, \
         {restarts} lead restarts, {lanes} lane cycles with a bridge connection, {ticks} job \
         ticks, {notices} ops notices",
        began.elapsed().as_secs_f64(),
        total - owner
    );
    report("hub_soak", &samples);
    println!(
        "SOAK hub_soak: retained {}",
        hub.json(&["stats", "--json"])["retained"]
    );
    assert_counts_level(&samples);
    assert!(hub.stop().success());
}
