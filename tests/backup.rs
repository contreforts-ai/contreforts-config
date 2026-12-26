//! Copies of the configuration, which replace the five earlier versions of each Turtle file.

use std::path::Path;

use contreforts_config::{CompanyConfig, ConfigGraph, ConfigStore, ForgejoConnectorConfig};
use contreforts_declaration::ConnectorDeclarations;

fn with_acme(dir: &std::path::Path) -> ConfigStore {
    let store = ConfigStore::open(dir).unwrap();
    ConfigGraph::new(&store, ConnectorDeclarations::none())
        .add_company(&CompanyConfig {
            slug: "acme".into(),
            name: "Acme".into(),
        })
        .unwrap();
    store
}

fn companies(store: &ConfigStore) -> usize {
    let cg = ConfigGraph::new(store, ConnectorDeclarations::none());
    cg.list_companies().unwrap().len()
}

#[test]
fn a_backup_of_an_open_store_is_a_datadir() {
    let dir = tempfile::tempdir().unwrap();
    let store = with_acme(&dir.path().join("live"));
    let copy = dir.path().join("copy");
    store.backup(&copy).unwrap();
    assert_eq!(companies(&ConfigStore::open(&copy).unwrap()), 1);
    assert!(
        store.backup(&copy).is_err(),
        "a backup is never overwritten"
    );
    assert_eq!(companies(&store), 1);
}

/// To read, compare or keep in Git; and a datadir of it is a datadir again.
#[test]
fn an_export_is_turtle_that_can_be_imported() {
    let dir = tempfile::tempdir().unwrap();
    let store = with_acme(&dir.path().join("live"));
    let mut ttl = Vec::new();
    store.export_turtle(&mut ttl).unwrap();
    let copy = dir.path().join("copy");
    std::fs::create_dir(&copy).unwrap();
    std::fs::write(copy.join("config_graph.ttl"), ttl).unwrap();
    assert_eq!(companies(&ConfigStore::open(&copy).unwrap()), 1);
}

const REPLACED: &str = "q7Zk2VxPw9LrT4bNc8Hy1Mf6Js3Gd5Ae";
const CURRENT: &str = "Xe5Rt9Uo2Pa7Sd4Fg1Hj8Kl3Zx6Cv0Bn";

fn save_token(store: &ConfigStore, token: &str) {
    ConfigGraph::new(store, ConnectorDeclarations::none())
        .set_forgejo_connector(
            "acme",
            &ForgejoConnectorConfig {
                label: "main".into(),
                url: "https://git.example.org".into(),
                token: token.into(),
            },
        )
        .unwrap();
}

/// Whether any file under `dir` holds `token`. Its middle is searched for: a compressed file can
/// store the first or last bytes as a reference to the same bytes elsewhere.
fn on_disk(dir: &Path, token: &str) -> bool {
    let needle = &token[6..26];
    std::fs::read_dir(dir).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            on_disk(&path, token)
        } else {
            let bytes = std::fs::read(path).unwrap();
            bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
        }
    })
}

#[test]
fn a_backup_holds_no_replaced_secret() {
    let dir = tempfile::tempdir().unwrap();
    let store = with_acme(&dir.path().join("live"));
    save_token(&store, REPLACED);
    save_token(&store, CURRENT);
    let copy = dir.path().join("copy");
    store.backup(&copy).unwrap();
    assert!(on_disk(&copy, CURRENT), "the search finds what is there");
    assert!(!on_disk(&copy, REPLACED));
}

/// How the README says to get rid of old secrets.
#[test]
fn a_backup_put_in_place_of_the_store_drops_the_old_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    let store = with_acme(&live);
    save_token(&store, REPLACED);
    save_token(&store, CURRENT);
    let copy = dir.path().join("copy");
    store.backup(&copy).unwrap();
    drop(store);
    assert!(on_disk(&live, REPLACED), "the live store keeps it");
    std::fs::remove_dir_all(live.join("store")).unwrap();
    std::fs::rename(copy.join("store"), live.join("store")).unwrap();
    assert!(!on_disk(&live, REPLACED));
    let store = ConfigStore::open(&live).unwrap();
    assert_eq!(companies(&store), 1);
    assert!(on_disk(&live, CURRENT));
}
