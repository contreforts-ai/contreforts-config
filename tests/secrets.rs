//! The connectors' secrets, encrypted beside the store.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigGraphError, ConfigStore, ConfigStoreError,
    ForgejoConnectorConfig, Scope, all_connector_kinds, register_connector_kind,
};
use contreforts_declaration::{ConnectorDeclarations, ConnectorValidator};
use oxigraph::model::{Literal, NamedNode, Term};

const SHAPES: &str = r#"
@prefix xsd:         <http://www.w3.org/2001/XMLSchema#> .
@prefix sh:          <http://www.w3.org/ns/shacl#> .
@prefix contreforts: <https://contreforts.ds-labs.org/ontologies/declaration#> .
@prefix widget:      <https://example.org/ontologies/widget#> .

widget:WidgetConnectorShape a sh:NodeShape ;
    sh:targetClass widget:WidgetConnector ;
    sh:property [ sh:path widget:label ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
    sh:property [ sh:path widget:url ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
    sh:property [ sh:path widget:apiKey ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ;
                  contreforts:secret true ] .
"#;

const CONFIG_GRAPH: &str = "https://contreforts.ds-labs.org/data/graph/config";
const CORE: &str = "https://contreforts.ds-labs.org/ontologies/core#";
const CONNECTOR: &str = "https://contreforts.ds-labs.org/data/connector/";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

const OLD: &str = "q7Zk2VxPw9LrT4bNc8Hy1Mf6Js3Gd5Ae";
const NEW: &str = "Xe5Rt9Uo2Pa7Sd4Fg1Hj8Kl3Zx6Cv0Bn";

struct Place {
    dir: tempfile::TempDir,
    key: PathBuf,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("key");
        write_key(&key, &[7; 32], 0o600);
        Self { dir, key }
    }
    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }
    fn at(&self, path: &Path) -> Result<ConfigStore, ConfigStoreError> {
        ConfigStore::open_with_secrets(path, &self.key, SHAPES)
    }
    fn open(&self) -> ConfigStore {
        self.at(&self.data()).unwrap()
    }
}

fn write_key(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn graph(store: &ConfigStore) -> ConfigGraph<'_> {
    ConfigGraph::new(store, ConnectorDeclarations::none())
}

fn save(store: &ConfigStore, token: &str) {
    let cg = graph(store);
    cg.add_company(&CompanyConfig {
        slug: "acme".into(),
        name: "Acme".into(),
    })
    .unwrap();
    let config = ForgejoConnectorConfig {
        label: "main".into(),
        url: "https://git.example.org".into(),
        token: token.into(),
    };
    cg.set_forgejo_connector("acme", &config).unwrap();
}

fn token(store: &ConfigStore) -> String {
    let found = graph(store).get_forgejo_connector("acme", "main");
    found.unwrap().unwrap().token
}

/// Whether any file under `dir` holds `secret`. Its middle is searched for: a compressed file can
/// store the first or last bytes as a reference to the same bytes elsewhere.
fn on_disk(dir: &Path, secret: &str) -> bool {
    let needle = &secret.as_bytes()[6..26];
    std::fs::read_dir(dir).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            return on_disk(&path, secret);
        }
        let bytes = std::fs::read(path).unwrap();
        bytes.windows(needle.len()).any(|w| w == needle)
    })
}

fn node(iri: &str) -> NamedNode {
    NamedNode::new(iri).unwrap()
}

/// What the graph itself holds for the token of the connector `main`.
fn pointer(store: &ConfigStore) -> NamedNode {
    let quads = store.inner().quads_for_pattern(
        Some((&node(&format!("{CONNECTOR}forgejo/acme/main"))).into()),
        Some((&node(&format!("{CORE}token"))).into()),
        None,
        None,
    );
    let mut objects: Vec<Term> = quads.map(|q| q.unwrap().object).collect();
    assert_eq!(objects.len(), 1);
    match objects.remove(0) {
        Term::NamedNode(n) => n,
        other => panic!("the graph holds {other}"),
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

#[test]
fn a_secret_is_read_back_and_never_on_disk() {
    let place = Place::new();
    let store = place.open();
    save(&store, NEW);
    assert_eq!(token(&store), NEW);
    let mut ttl = Vec::new();
    store.export_turtle(&mut ttl).unwrap();
    assert!(!String::from_utf8(ttl).unwrap().contains(NEW));
    drop(store);
    assert!(!on_disk(&place.data(), NEW));
    assert_eq!(token(&place.open()), NEW);
}

#[test]
fn the_secrets_of_a_declared_kind_are_encrypted() {
    register_connector_kind("widget", "WidgetConnector", false).unwrap();
    let place = Place::new();
    let validator = ConnectorValidator::new(SHAPES, &all_connector_kinds()).unwrap();
    let values: BTreeMap<_, _> = [
        ("label", "one"),
        ("url", "https://w.example"),
        ("apiKey", NEW),
    ]
    .map(|(k, v)| (k.to_string(), Some(v.to_string())))
    .into();
    let store = place.open();
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
    cg.set_declared_connector(
        Scope::Installation,
        "widget",
        Some("one"),
        &values,
        &[],
        &[],
    )
    .unwrap();
    // One field changes, the secret is left out: it stays.
    let url = [("url".to_string(), Some("https://v.example".to_string()))].into();
    cg.set_declared_connector(Scope::Installation, "widget", Some("one"), &url, &[], &[])
        .unwrap();
    cg.validate_startup().unwrap();
    drop(store);
    assert!(!on_disk(&place.data(), NEW));
    let store = place.open();
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
    let read = cg
        .get_declared_connector(Scope::Installation, "widget", Some("one"))
        .unwrap()
        .unwrap();
    assert_eq!(read["apiKey"], NEW);
    assert_eq!(read["url"], "https://v.example");
    drop(store);

    // Without its declaration it isn't known which of its fields are secret.
    let store = ConfigStore::open_with_secrets(place.data(), &place.key, "").unwrap();
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
    let refused = cg.set_declared_connector(
        Scope::Installation,
        "widget",
        Some("one"),
        &values,
        &[],
        &[],
    );
    assert!(matches!(
        refused,
        Err(ConfigGraphError::ConnectorValidation(why)) if why.contains("open_with_secrets")
    ));
}

#[test]
fn a_bad_key_file_is_refused_before_anything_is_created() {
    let place = Place::new();
    let refused = |bytes: &[u8], mode| {
        write_key(&place.key, bytes, mode);
        let error = place.at(&place.data()).err().unwrap();
        assert!(matches!(error, ConfigStoreError::SecretsKey { .. }));
        assert!(!place.data().exists());
    };
    refused(&[7; 31], 0o600);
    refused(&[7; 33], 0o600);
    refused(&[7; 32], 0o604);
    std::fs::remove_file(&place.key).unwrap();
    assert!(place.at(&place.data()).is_err());
    assert!(!place.data().exists());
    write_key(&place.key, &[7; 32], 0o440);
    place.open();
}

#[test]
fn encrypted_secrets_need_their_key() {
    let place = Place::new();
    let without = || ConfigStore::open(place.data()).err().unwrap();
    // Before there is any secret too: else the first ones would be stored in clear.
    place.open();
    assert!(matches!(
        without(),
        ConfigStoreError::SecretsKeyRequired { .. }
    ));
    save(&place.open(), NEW);
    assert!(matches!(
        without(),
        ConfigStoreError::SecretsKeyRequired { .. }
    ));
    write_key(&place.key, &[8; 32], 0o600);
    assert!(matches!(
        place.at(&place.data()),
        Err(ConfigStoreError::Secrets { .. })
    ));
    write_key(&place.key, &[7; 32], 0o600);
    assert_eq!(token(&place.open()), NEW);
    std::fs::remove_dir_all(place.data().join("secrets")).unwrap();
    assert!(matches!(
        without(),
        ConfigStoreError::SecretsKeyRequired { .. }
    ));
}

#[test]
fn secrets_stored_in_clear_are_encrypted_at_the_next_start() {
    let place = Place::new();
    save(&ConfigStore::open(place.data()).unwrap(), NEW);
    assert!(
        on_disk(&place.data(), NEW),
        "the search finds what is there"
    );
    let store = place.open();
    assert_eq!(token(&store), NEW);
    pointer(&store);
    // The old files keep it until a backup takes their place, as the README says.
    let copy = place.dir.path().join("copy");
    store.backup(&copy).unwrap();
    drop(store);
    for part in ["store", "secrets"] {
        std::fs::remove_dir_all(place.data().join(part)).unwrap();
        std::fs::rename(copy.join(part), place.data().join(part)).unwrap();
    }
    assert!(!on_disk(&place.data(), NEW));
    assert_eq!(token(&place.open()), NEW);
}

/// Imported secrets, and those of an ERPNext instance that gets a label on the way.
#[test]
fn an_import_never_writes_a_secret_in_clear() {
    let place = Place::new();
    let source = place.dir.path().join("source");
    let store = ConfigStore::open(&source).unwrap();
    save(&store, NEW);
    let erpnext = node(&format!("{CONNECTOR}erpnext/acme"));
    for (predicate, object) in [
        (
            RDF_TYPE.to_string(),
            Term::from(node(&format!("{CORE}ErpNextConnector"))),
        ),
        (format!("{CORE}companyName"), Literal::from("Acme").into()),
        (
            format!("{CORE}instanceUrl"),
            Literal::from("https://erp.example").into(),
        ),
        (format!("{CORE}apiKey"), Literal::from("key").into()),
        (format!("{CORE}apiSecret"), Literal::from(OLD).into()),
    ] {
        store
            .insert_quad(&erpnext, &node(&predicate), &object, &node(CONFIG_GRAPH))
            .unwrap();
    }
    let mut ttl = Vec::new();
    store.export_turtle(&mut ttl).unwrap();
    std::fs::create_dir(place.data()).unwrap();
    let file = place.data().join("config_graph.ttl");
    std::fs::write(&file, ttl).unwrap();

    let store = place.open();
    assert_eq!(token(&store), NEW);
    let moved = graph(&store).get_erpnext_connector("acme", "default");
    assert_eq!(moved.unwrap().unwrap().api_secret, OLD);
    drop(store);
    std::fs::remove_file(file).unwrap();
    assert!(!on_disk(&place.data(), NEW));
    assert!(!on_disk(&place.data(), OLD));
}

/// An ERPNext instance whose secrets are encrypted already takes them along to its label.
#[test]
fn a_renamed_subject_keeps_its_secrets() {
    let place = Place::new();
    let store = place.open();
    save(&store, NEW);
    let erpnext = node(&format!("{CONNECTOR}erpnext/acme"));
    for (field, value) in [
        ("companyName", "Acme"),
        ("instanceUrl", "https://e.example"),
        ("apiKey", "key"),
        ("apiSecret", OLD),
    ] {
        let field = node(&format!("{CORE}{field}"));
        store
            .insert_quad(
                &erpnext,
                &field,
                &Literal::from(value).into(),
                &node(CONFIG_GRAPH),
            )
            .unwrap();
    }
    let class = node(&format!("{CORE}ErpNextConnector")).into();
    store
        .insert_quad(&erpnext, &node(RDF_TYPE), &class, &node(CONFIG_GRAPH))
        .unwrap();
    drop(store);
    for _ in 0..2 {
        let store = place.open();
        let moved = graph(&store).get_erpnext_connector("acme", "default");
        assert_eq!(moved.unwrap().unwrap().api_secret, OLD);
    }
}

/// What the graph pointed at is gone: putting the old pointer back finds nothing.
#[test]
fn replaced_and_removed_secrets_are_deleted() {
    let place = Place::new();
    let store = place.open();
    save(&store, OLD);
    let old = pointer(&store);
    save(&store, NEW);
    let new = pointer(&store);
    graph(&store)
        .remove_connector("acme", "forgejo", Some("main"))
        .unwrap();
    let subject = node(&format!("{CONNECTOR}forgejo/acme/main"));
    for gone in [old, new] {
        let put_back = store.insert_quad(
            &subject,
            &node(&format!("{CORE}token")),
            &gone.into(),
            &node(CONFIG_GRAPH),
        );
        assert!(matches!(
            put_back,
            Err(ConfigStoreError::MissingSecret { .. })
        ));
    }
}

/// Else who can write the graph's files reads a secret through a field that is shown.
#[test]
fn a_secret_belongs_to_its_field() {
    let place = Place::new();
    let store = place.open();
    save(&store, NEW);
    let secret = pointer(&store);
    let (main, url) = (
        node(&format!("{CONNECTOR}forgejo/acme/main")),
        node(&format!("{CORE}instanceUrl")),
    );
    let config = node(CONFIG_GRAPH);
    let refused = store.insert_quad(&main, &url, &secret.clone().into(), &config);
    assert!(matches!(
        refused,
        Err(ConfigStoreError::MissingSecret { .. })
    ));
    store
        .inner()
        .update(&format!(
            "DELETE WHERE {{ GRAPH <{CONFIG_GRAPH}> {{ <{0}> <{1}> ?old }} }} ;
         INSERT DATA {{ GRAPH <{CONFIG_GRAPH}> {{ <{0}> <{1}> <{2}> }} }}",
            main.as_str(),
            url.as_str(),
            secret.as_str()
        ))
        .unwrap();
    assert!(graph(&store).get_forgejo_connector("acme", "main").is_err());
    store.inner().flush().unwrap();
    drop(store);
    assert!(matches!(
        place.at(&place.data()),
        Err(ConfigStoreError::MissingSecret { .. })
    ));
}

#[test]
fn a_value_that_looks_like_a_pointer_is_refused() {
    let place = Place::new();
    let store = place.open();
    save(&store, NEW);
    let url = store.insert_quad(
        &node(&format!("{CONNECTOR}forgejo/acme/main")),
        &node(&format!("{CORE}instanceUrl")),
        &Literal::from("urn:contreforts:secret:x").into(),
        &node(CONFIG_GRAPH),
    );
    assert!(matches!(url, Err(ConfigStoreError::ReservedValue)));
    // As a secret it is a value like another.
    save(&store, "urn:contreforts:secret:x");
    assert_eq!(token(&store), "urn:contreforts:secret:x");
}

#[test]
fn a_store_that_does_not_match_never_deletes_secrets() {
    let place = Place::new();
    let store = place.open();
    save(&store, OLD);
    drop(store);
    let (live, kept) = (place.data().join("store"), place.dir.path().join("kept"));
    let old = place.dir.path().join("old");
    copy_dir(&live, &old);
    save(&place.open(), NEW);

    std::fs::rename(&live, &kept).unwrap();
    assert!(matches!(
        place.at(&place.data()),
        Err(ConfigStoreError::SecretsWithoutConfiguration { .. })
    ));
    std::fs::remove_dir_all(&live).unwrap();
    std::fs::rename(&old, &live).unwrap();
    assert!(matches!(
        place.at(&place.data()),
        Err(ConfigStoreError::MissingSecret { .. })
    ));
    std::fs::remove_dir_all(&live).unwrap();
    std::fs::rename(&kept, &live).unwrap();
    assert_eq!(token(&place.open()), NEW);
}

/// As when the program stopped between writing a secret and pointing at it.
#[test]
fn a_secret_that_nothing_points_at_is_deleted_at_the_next_start() {
    let place = Place::new();
    save(&place.open(), OLD);
    let (live, before) = (place.data().join("store"), place.dir.path().join("before"));
    copy_dir(&live, &before);
    let store = place.open();
    let (subject, field) = (
        node(&format!("{CONNECTOR}forgejo/acme/other")),
        node(&format!("{CORE}token")),
    );
    let insert = |store: &ConfigStore, value: Term| {
        store.insert_quad(&subject, &field, &value, &node(CONFIG_GRAPH))
    };
    insert(&store, Literal::from(NEW).into()).unwrap();
    let quads = store
        .inner()
        .quads_for_pattern(Some((&subject).into()), None, None, None);
    let pointer = quads.last().unwrap().unwrap().object;
    drop(store);
    std::fs::remove_dir_all(&live).unwrap();
    std::fs::rename(&before, &live).unwrap();
    let store = place.open();
    assert_eq!(token(&store), OLD);
    assert!(matches!(
        insert(&store, pointer),
        Err(ConfigStoreError::MissingSecret { .. })
    ));
}

#[test]
fn a_backup_opens_with_the_same_key() {
    let place = Place::new();
    let store = place.open();
    save(&store, OLD);
    save(&store, NEW);
    let copy = place.dir.path().join("copy");
    store.backup(&copy).unwrap();
    assert!(
        store.backup(&copy).is_err(),
        "a backup is never overwritten"
    );
    assert!(!on_disk(&copy, NEW));
    assert!(ConfigStore::open(&copy).is_err());
    assert_eq!(token(&place.at(&copy).unwrap()), NEW);
    assert_eq!(token(&store), NEW);
}

/// By the value it was given, as without encryption.
#[test]
fn a_secret_is_removed_by_its_value() {
    let place = Place::new();
    let store = place.open();
    save(&store, NEW);
    let remove = |value: &str| {
        store.remove_quad(
            &node(&format!("{CONNECTOR}forgejo/acme/main")),
            &node(&format!("{CORE}token")),
            &Literal::from(value).into(),
            &node(CONFIG_GRAPH),
        )
    };
    remove(OLD).unwrap();
    assert_eq!(token(&store), NEW);
    remove(NEW).unwrap();
    let left = store.select(&format!(
        "SELECT ?t WHERE {{ GRAPH ?g {{ ?s <{CORE}token> ?t }} }}"
    ));
    assert!(left.unwrap().is_empty());
}

#[test]
fn a_secret_can_be_read_while_it_is_replaced() {
    let place = Place::new();
    let store = place.open();
    save(&store, OLD);
    let written = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..40 {
                save(&store, if i % 2 == 0 { NEW } else { OLD });
            }
            written.store(true, Ordering::Relaxed);
        });
        // More readers than processors, so that some stop between two steps of a read.
        for _ in 0..2 * std::thread::available_parallelism().unwrap().get() {
            scope.spawn(|| {
                while !written.load(Ordering::Relaxed) {
                    assert!([OLD, NEW].contains(&token(&store).as_str()));
                }
            });
        }
    });
}
