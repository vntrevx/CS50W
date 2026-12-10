use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

use serde_json::{Value, json};

use super::*;
use crate::sys::fs::tests::{Scratch, scratch};

const NATIVE: &str = "01234567-0000-4000-8000-000000000001";
const HOSTED: &str = "01234567-0000-4000-8000-000000000002";
const FOREIGN: &str = "01234567-0000-4000-8000-000000000003";
const CHILD: &str = "01234567-0000-4000-8000-000000000004";
const SYMLINK: &str = "01234567-0000-4000-8000-000000000005";
const DUPLICATE: &str = "01234567-0000-4000-8000-000000000006";
const GROUP_ROOT: u32 = 0o775;

struct Fixture {
    _temp: Scratch,
    catalog: Catalog,
    cwd: PathBuf,
    native: PathBuf,
    hosted: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = scratch("omp-catalog");
        let home = fs::canonicalize(&temp).unwrap();
        let cwd = home.join("project");
        private(&cwd);
        let state = home.join("state");
        let hosted = state.join("sessions/lead");
        private(&hosted);
        let profile = roots::Profile::with_env(
            |key| match key {
                "HOME" => Some(home.clone().into_os_string()),
                "OMP_PROFILE" => Some("chosen".into()),
                "PI_PROFILE" => Some("legacy".into()),
                "PI_CODING_AGENT_DIR" => Some(home.join("unused").into_os_string()),
                _ => None,
            },
            home.join("tmp"),
        );
        let native = home.join(".omp/profiles/chosen/agent/sessions/-project");
        private(&native);
        let catalog = Catalog { state, lead: home, profile };
        Self { _temp: temp, catalog, cwd, native, hosted }
    }
}

fn private(dir: &Path) {
    crate::sys::fs::ensure_private_dir(dir).unwrap();
}

fn filename(id: &str) -> String {
    format!("2026-01-01T00-00-00-000Z_{id}.jsonl")
}

fn journal(dir: &Path, id: &str, cwd: &Path, entries: &[Value]) -> PathBuf {
    let path = dir.join(filename(id));
    let mut file = File::create(&path).unwrap();
    writeln!(file, "{}", json!({"type":"title","title":"Project conversation", "v":1})).unwrap();
    writeln!(file, "{}", json!({"type":"session","version":3,"id":id,"cwd":cwd})).unwrap();
    for entry in entries {
        writeln!(file, "{entry}").unwrap();
    }
    path
}

#[tokio::test]
async fn discovers_cross_project_owner_journals_but_not_other_profiles_children_or_aliases() {
    let f = Fixture::new();
    fs::set_permissions(&f.cwd, fs::Permissions::from_mode(GROUP_ROOT)).unwrap();
    let native = journal(&f.native, NATIVE, &f.cwd, &[]);
    fs::set_permissions(f.native.parent().unwrap(), fs::Permissions::from_mode(GROUP_ROOT)).unwrap();
    journal(&f.hosted, HOSTED, &f.cwd, &[]);
    let other_profile = f.catalog.lead.join(".omp/profiles/legacy/agent/sessions/-project");
    private(&other_profile);
    journal(&other_profile, FOREIGN, &f.cwd, &[]);
    let artifact = native.with_extension("");
    private(&artifact);
    journal(&artifact, CHILD, &f.cwd, &[]);
    symlink(&native, f.native.join(filename(SYMLINK))).unwrap();
    journal(&f.native, DUPLICATE, &f.cwd, &[]);
    journal(&f.hosted, DUPLICATE, &f.cwd, &[]);
    let lane_dir = f.catalog.state.join("sessions/lane-job");
    private(&lane_dir);
    journal(&lane_dir, FOREIGN, &f.cwd, &[]);
    let foreign = f.catalog.lead.join("different-project");
    private(&foreign);
    journal(&f.native, FOREIGN, &foreign, &[]);

    let page = f.catalog.list(None).await.unwrap();
    let actual: Vec<_> = page.sessions.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(actual, [HOSTED, NATIVE]);
    assert_eq!(page.sessions.last().unwrap().title, "Project conversation");
    let target = f.catalog.resolve(NATIVE).await.unwrap();
    assert_eq!(target.path, native);
    assert_eq!(target.cwd, f.cwd);
    assert!(!target.is_hosted());
    for unsafely_named in [DUPLICATE, SYMLINK, CHILD, FOREIGN, "../state", "2026-01-01.jsonl"] {
        assert_eq!(f.catalog.resolve(unsafely_named).await.unwrap_err(), CatalogError::NotFound);
    }

    fs::set_permissions(&f.cwd, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(f.catalog.resolve(NATIVE).await.unwrap_err(), CatalogError::WorkingDirectory);
    assert!(!f.catalog.history(NATIVE).await.unwrap().truncated);
    check_cold_shared_state_refusal().await;
}

#[tokio::test]
async fn a_linked_agent_sessions_folder_lists_its_journals_only_under_a_private_parent() {
    let f = Fixture::new();
    let native = journal(&f.native, NATIVE, &f.cwd, &[]);
    let linked = f.catalog.lead.join("linked-agent");
    private(&linked);
    let sessions = f.native.parent().unwrap();
    symlink(sessions, linked.join("sessions")).unwrap();
    let mut catalog = f.catalog.clone();
    catalog.profile.data = Some(linked);
    let page = catalog.list(None).await.unwrap();
    let actual: Vec<_> = page.sessions.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(actual, [NATIVE]);
    assert_eq!(catalog.resolve(NATIVE).await.unwrap().path, native);

    let parent = sessions.parent().unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(GROUP_ROOT)).unwrap();
    assert!(catalog.list(None).await.unwrap().sessions.is_empty());
    assert_eq!(catalog.resolve(NATIVE).await.unwrap_err(), CatalogError::NotFound);
}

#[tokio::test]
async fn projects_only_masked_human_and_assistant_text_from_the_replayed_active_branch() {
    let f = Fixture::new();
    let receipt = "0123456789abcdef";
    let delivery = crate::host::inbox::batch_text(receipt, &[
        ("cataly", 0, "quiet admin metadata"),
        ("owner", 120_000, "[web omp-session/1] request from the owner (authenticated), room omp-session\n[data] hidden attachment\nline of private data\nThe owner wrote:\n> please answer"),
        ("lane other", 180_000, "private lane traffic"),
    ]);
    journal(&f.native, NATIVE, &f.cwd, &[
        json!({"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"repeat"}}),
        json!({"type":"message","id":"discard","parentId":"u1","message":{"role":"assistant","content":"off branch"}}),
        json!({"type":"message","id":"u2","parentId":"u1","message":{"role":"user","content":"repeat"}}),
        json!({"type":"custom_message","id":"wrapped","parentId":"u2","customType":"cataly-delivery","display":true,"details":{"delivery":receipt},"content":delivery}),
        json!({"type":"message","id":"tool","parentId":"wrapped","message":{"role":"toolResult","content":"tool secret"}}),
        json!({"type":"message","id":"agent","parentId":"tool","message":{"role":"user","attribution":"agent","content":"system payload"}}),
        json!({"type":"message","id":"active","parentId":"agent","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"reasoning"},
            {"type":"toolCall","arguments":{"private":"details"}},
            {"type":"text","phase":"commentary","text":"internal commentary"},
            {"type":"text","text":"<script> <T> password=example-secret </script>"}
        ]}}),
        json!({"type":"model_usage","id":"late","parentId":"discard","activeLeafId":"active"}),
    ]);
    let actual = serde_json::to_value(f.catalog.history(NATIVE).await.unwrap()).unwrap();
    assert_eq!(actual, json!({"truncated":false,"messages":[
        {"role":"user","text":"repeat"},
        {"role":"user","text":"repeat"},
        {"role":"user","text":"please answer"},
        {"role":"assistant","text":"<script> <T> password=[masked] </script>"}
    ]}));
}

#[tokio::test]
async fn an_entry_too_long_to_buffer_keeps_the_branch_and_the_turns_around_it() {
    let f = Fixture::new();
    let output = "x".repeat(5 * 1024 * 1024);
    journal(&f.native, NATIVE, &f.cwd, &[
        json!({"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"run it"}}),
        json!({"type":"message","id":"big","parentId":"u1","message":{"role":"toolResult","content":output}}),
        json!({"type":"message","id":"a1","parentId":"big","message":{"role":"assistant","content":"done"}}),
    ]);
    let actual = serde_json::to_value(f.catalog.history(NATIVE).await.unwrap()).unwrap();
    assert_eq!(actual, json!({"truncated":false,"messages":[
        {"role":"user","text":"run it"},
        {"role":"assistant","text":"done"}
    ]}));

    // A turn too long to buffer is not shown, and the history says it is incomplete.
    journal(&f.native, NATIVE, &f.cwd, &[
        json!({"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"run it"}}),
        json!({"type":"message","id":"long","parentId":"u1","message":{"role":"assistant","content":output}}),
        json!({"type":"message","id":"u2","parentId":"long","message":{"role":"user","content":"again"}}),
    ]);
    let history = f.catalog.history(NATIVE).await.unwrap();
    assert!(history.truncated);
    let texts: Vec<_> = history.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["run it", "again"]);
}

#[tokio::test]
async fn a_large_journal_shows_the_selected_branch_and_never_shows_a_departed_one() {
    let f = Fixture::new();
    let path = journal(&f.native, NATIVE, &f.cwd, &[
        json!({"type":"message","id":"first","parentId":null,"message":{"role":"user","content":"old question"}}),
    ]);
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    let output = "x".repeat(1024 * 1024);
    let mut parent = "first".to_owned();
    for i in 0..33 {
        let id = format!("tool-{i}");
        writeln!(file, "{{\"type\":\"message\",\"id\":\"{id}\",\"parentId\":\"{parent}\",\"message\":{{\"role\":\"toolResult\",\"content\":\"{output}\"}}}}").unwrap();
        parent = id;
    }
    for entry in [
        json!({"type":"message","id":"chosen","parentId":parent,"message":{"role":"assistant","content":"selected answer"}}),
        json!({"type":"message","id":"rejected","parentId":parent,"message":{"role":"assistant","content":"different answer"}}),
        json!({"type":"model_usage","id":"tail","parentId":"rejected","activeLeafId":"chosen"}),
    ] {
        writeln!(file, "{entry}").unwrap();
    }
    let actual = serde_json::to_value(f.catalog.history(NATIVE).await.unwrap()).unwrap();
    assert_eq!(actual, json!({"truncated":false,"messages":[
        {"role":"user","text":"old question"},
        {"role":"assistant","text":"selected answer"}
    ]}));

    writeln!(file, "{}", json!({
        "type":"custom_message","id":"moved","parentId":"chosen",
        "customType":"session-transfer","details":{"kind":"departed"}
    })).unwrap();
    assert_eq!(f.catalog.history(NATIVE).await.unwrap_err(), CatalogError::Unsafe);
}

#[tokio::test]
async fn a_cursor_returns_all_rows_without_duplicates_and_history_reveals_its_cap() {
    let f = Fixture::new();
    let ids: Vec<_> = (1..=43).map(|i| format!("11111111-0000-4000-8000-{i:012x}")).collect();
    for id in &ids {
        journal(&f.hosted, id, &f.cwd, &[]);
    }
    let first = f.catalog.list(None).await.unwrap();
    let second = f.catalog.list(first.next.as_deref()).await.unwrap();
    assert_eq!(first.sessions.len(), 40);
    assert!(second.next.is_none());
    let entered: Vec<_> = first.sessions.into_iter().chain(second.sessions).map(|row| row.id).collect();
    assert_eq!(entered, ids.into_iter().rev().collect::<Vec<_>>());

    let text = "é".repeat(6000);
    let path = journal(&f.native, NATIVE, &f.cwd, &[
        json!({"type":"message","id":"a","parentId":null,"message":{"role":"assistant","content":text}}),
    ]);
    // A stopped append cannot hide the last complete active turn or make the result look complete.
    write!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{{\"type\":").unwrap();
    let history = f.catalog.history(NATIVE).await.unwrap();
    assert!(history.truncated);
    assert_eq!(history.messages.first().unwrap().text, "é".repeat(4096));
}

#[tokio::test]
async fn hide_survives_catalog_reconstruction_and_confirmed_delete_preserves_every_other_inode() {
    let f = Fixture::new();
    let path = journal(&f.hosted, HOSTED, &f.cwd, &[]);
    let artifact = path.with_extension("");
    private(&artifact);
    let retained = artifact.join("artifact.txt");
    fs::write(&retained, b"keep").unwrap();
    let other = journal(&f.hosted, NATIVE, &f.cwd, &[]);

    assert_eq!(f.catalog.delete_target(HOSTED, NATIVE).await.unwrap_err(), CatalogError::Confirmation);
    f.catalog.hide(HOSTED).await.unwrap();
    let rebuilt = Catalog {
        state: f.catalog.state.clone(),
        lead: f.catalog.lead.clone(),
        profile: f.catalog.profile.clone(),
    };
    assert_eq!(rebuilt.history(HOSTED).await.unwrap_err(), CatalogError::NotFound);
    assert!(path.is_file());
    let seed = fs::read(&path).unwrap();
    let metadata = fs::metadata(&path).unwrap();
    let identity = (metadata.dev(), metadata.ino());
    let seed_ticket = rebuilt.delete_target(HOSTED, HOSTED).await.unwrap();
    assert!(seed_ticket.matches_seed(&path, identity, &seed));
    writeln!(
        fs::OpenOptions::new().append(true).open(&path).unwrap(),
        "{}",
        json!({"type":"message","id":"persisted","parentId":null,"message":{"role":"user","content":"retain me"}}),
    ).unwrap();
    let changed_seed_ticket = rebuilt.delete_target(HOSTED, HOSTED).await.unwrap();
    assert!(!changed_seed_ticket.matches_seed(&path, identity, &seed));
    assert!(path.is_file());
    let ticket = rebuilt.delete_target(HOSTED, HOSTED).await.unwrap();
    let original = f.hosted.join("saved-original");
    fs::rename(&path, &original).unwrap();
    let replacement = journal(&f.hosted, HOSTED, &f.cwd, &[]);
    assert_eq!(rebuilt.delete(ticket).await.unwrap_err(), CatalogError::Changed);
    assert!(replacement.is_file());
    assert!(original.is_file());
    fs::remove_file(&replacement).unwrap();
    fs::rename(&original, &path).unwrap();
    let ticket = rebuilt.delete_target(HOSTED, HOSTED).await.unwrap();
    rebuilt.delete(ticket).await.unwrap();
    assert!(!path.exists());
    assert!(other.is_file());
    assert_eq!(fs::read(&retained).unwrap(), b"keep");
}

#[test]
fn xdg_profile_activation_does_not_read_legacy_default_data() {
    let tmp = scratch("catalog-xdg");
    let home = fs::canonicalize(&tmp).unwrap();
    let xdg = home.join("xdg");
    let xdg_chosen = xdg.join("omp/profiles/chosen");
    private(&xdg_chosen);
    let lookup = |key: &str| -> Option<OsString> {
        match key {
            "HOME" => Some(home.clone().into_os_string()),
            "OMP_PROFILE" => Some("chosen".into()),
            "XDG_DATA_HOME" | "XDG_STATE_HOME" => Some(xdg.clone().into_os_string()),
            _ => None,
        }
    };
    let profile = roots::Profile::with_env(lookup, home.join("tmp"));
    assert_eq!(profile.data.as_deref(), Some(xdg_chosen.as_path()));
    assert_eq!(profile.owners.as_deref(), Some(xdg.join("omp/run/session-owners").as_path()));
    assert_eq!(profile.legacy_owners.as_deref(), Some(home.join(".omp/run/session-owners").as_path()));
}

async fn check_cold_shared_state_refusal() {
    let f = Fixture::new();
    let other_home = f.catalog.lead.join("other-home");
    let cwd = other_home.join("project");
    private(&cwd);
    let other_state = f.catalog.lead.join("other-state");
    private(&other_state);
    let shared_agent = f.native.parent().unwrap().parent().unwrap();
    let profile = roots::Profile::with_env(
        |key| match key {
            "HOME" => Some(other_home.clone().into_os_string()),
            "PI_CODING_AGENT_DIR" => Some(shared_agent.as_os_str().to_owned()),
            "XDG_STATE_HOME" => Some(other_state.clone().into_os_string()),
            _ => None,
        },
        other_home.join("tmp"),
    );
    let catalog = Catalog { state: f.catalog.state.clone(), lead: cwd.clone(), profile };
    let journal = journal(&f.native, NATIVE, &cwd, &[]);
    assert!(catalog.list(None).await.unwrap().sessions.iter().any(|s| s.id == NATIVE));
    assert_eq!(catalog.delete_target(NATIVE, NATIVE).await.unwrap_err(), CatalogError::LeaseScope);
    assert!(journal.is_file());
}
