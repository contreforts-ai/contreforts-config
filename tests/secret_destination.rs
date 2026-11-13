//! contreforts/contreforts-config#28: a stored secret must not follow a changed destination.
//!
//! A patch that changes a field a secret is bound to (`contreforts:sendsTo`, digested into
//! `contreforts_declaration::SecretBinding`s and passed in the way `VariantRule`s are) while
//! leaving out a stored, non-empty bound secret would keep that secret, and the next connection
//! would send it to the new host. `set_declared_connector` refuses it with
//! `ConfigGraphError::SecretDestinationChanged` before anything is written. Re-sending the
//! secret, or clearing it with `None`, is allowed.
//!
//! `ConfigGraph::new`, no validator: the check must not lean on SHACL, and clearing a required
//! destination is only reachable without one.

use std::collections::BTreeMap;

use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigGraphError, ConfigStore, all_connector_kinds,
};
use contreforts_declaration::{ConnectorDeclarations, ConnectorValidator, SecretBinding};

const TTL: &str = r#"
    @prefix sh:      <http://www.w3.org/ns/shacl#> .
    @prefix xsd:     <http://www.w3.org/2001/XMLSchema#> .
    @prefix forgejo: <https://contreforts.ds-labs.org/ontologies/forgejo#> .
    @prefix erpnext: <https://contreforts.ds-labs.org/ontologies/erpnext#> .

    forgejo:ForgejoConnectorShape a sh:NodeShape ;
        sh:targetClass forgejo:ForgejoConnector ;
        sh:property [ sh:path forgejo:label ;       sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path forgejo:instanceUrl ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path forgejo:token ;       sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] .

    erpnext:ErpNextConnectorShape a sh:NodeShape ;
        sh:targetClass erpnext:ErpNextConnector ;
        sh:property [ sh:path erpnext:label ;       sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:companyName ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:instanceUrl ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:apiKey ;      sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:apiSecret ;   sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] .
"#;

fn binding(secret: &str, sends_to: &[&str]) -> SecretBinding {
    SecretBinding {
        secret: secret.to_string(),
        sends_to: sends_to.iter().map(|s| s.to_string()).collect(),
    }
}

fn forgejo_bindings() -> Vec<SecretBinding> {
    vec![binding("token", &["instanceUrl"])]
}

fn erpnext_bindings() -> Vec<SecretBinding> {
    vec![
        binding("apiKey", &["instanceUrl"]),
        binding("apiSecret", &["instanceUrl"]),
    ]
}

fn patch(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.map(str::to_string)))
        .collect()
}

/// A store with company `acme`, and the declarations for `ConfigGraph::new`.
struct Fixture {
    _dir: tempfile::TempDir,
    store: ConfigStore,
    validator: ConnectorValidator,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::open(dir.path().join("config_store")).expect("store opens");
        ConfigGraph::new(&store, ConnectorDeclarations::none())
            .add_company(&CompanyConfig {
                slug: "acme".into(),
                name: "Acme".into(),
            })
            .expect("company registers");
        let validator =
            ConnectorValidator::new(TTL, &all_connector_kinds()).expect("fixture parses");
        Self {
            _dir: dir,
            store,
            validator,
        }
    }

    fn graph(&self) -> ConfigGraph<'_> {
        ConfigGraph::new(&self.store, self.validator.declarations())
    }

    fn forgejo(&self, entries: &[(&str, Option<&str>)]) -> Result<(), ConfigGraphError> {
        self.graph().set_declared_connector(
            "acme",
            "forgejo",
            Some("main"),
            &patch(entries),
            &[],
            &forgejo_bindings(),
        )
    }

    fn erpnext(&self, entries: &[(&str, Option<&str>)]) -> Result<(), ConfigGraphError> {
        self.graph().set_declared_connector(
            "acme",
            "erpnext",
            Some("main"),
            &patch(entries),
            &[],
            &erpnext_bindings(),
        )
    }

    fn stored(&self, kind: &str, label: Option<&str>) -> BTreeMap<String, String> {
        self.graph()
            .get_declared_connector("acme", kind, label)
            .expect("read")
            .expect("configured")
    }
}

fn saved_forgejo() -> Fixture {
    let fx = Fixture::new();
    fx.forgejo(&[
        ("instanceUrl", Some("https://git.example.org")),
        ("token", Some("s3cret")),
    ])
    .expect("create");
    fx
}

fn saved_erpnext() -> Fixture {
    let fx = Fixture::new();
    fx.erpnext(&[
        ("companyName", Some("Acme")),
        ("instanceUrl", Some("https://erp.example.org")),
        ("apiKey", Some("key")),
        ("apiSecret", Some("secret")),
    ])
    .expect("create");
    fx
}

fn refusal(result: Result<(), ConfigGraphError>) -> (Vec<String>, Vec<String>) {
    match result {
        Err(ConfigGraphError::SecretDestinationChanged { changed, missing }) => (changed, missing),
        other => panic!("expected SecretDestinationChanged, got {other:?}"),
    }
}

#[test]
fn a_changed_destination_without_its_secret_is_refused_and_nothing_is_written() {
    let fx = saved_forgejo();
    let before = fx.stored("forgejo", Some("main"));

    let (changed, missing) =
        refusal(fx.forgejo(&[("instanceUrl", Some("https://attacker.example"))]));
    assert_eq!(changed, ["instanceUrl"]);
    assert_eq!(missing, ["token"]);
    assert_eq!(
        fx.stored("forgejo", Some("main")),
        before,
        "nothing was written"
    );

    let rendered = fx
        .forgejo(&[("instanceUrl", Some("https://attacker.example"))])
        .unwrap_err()
        .to_string();
    assert!(
        rendered.contains("instanceUrl") && rendered.contains("token"),
        "{rendered}"
    );
}

#[test]
fn a_changed_destination_with_its_secret_is_stored() {
    let fx = saved_forgejo();
    fx.forgejo(&[
        ("instanceUrl", Some("https://git2.example.org")),
        ("token", Some("n3w")),
    ])
    .expect("re-sending the secret is allowed");
    let stored = fx.stored("forgejo", Some("main"));
    assert_eq!(stored["instanceUrl"], "https://git2.example.org");
    assert_eq!(stored["token"], "n3w");
}

#[test]
fn clearing_the_secret_with_the_destination_change_is_allowed() {
    let fx = saved_forgejo();
    fx.forgejo(&[
        ("instanceUrl", Some("https://git2.example.org")),
        ("token", None),
    ])
    .expect("clearing the secret is allowed: there is nothing left to follow");
    assert!(!fx.stored("forgejo", Some("main")).contains_key("token"));
}

#[test]
fn a_field_that_is_not_bound_may_change() {
    let fx = saved_erpnext();
    fx.erpnext(&[("companyName", Some("Acme Ltd"))])
        .expect("companyName is not a destination");
    assert_eq!(
        fx.stored("erpnext", Some("main"))["companyName"],
        "Acme Ltd"
    );
}

#[test]
fn clearing_a_destination_is_a_change_and_a_later_new_one_still_needs_the_secret() {
    let fx = saved_forgejo();
    // The clear itself moves the secret (for a field with a default, to the default).
    let (changed, missing) = refusal(fx.forgejo(&[("instanceUrl", None)]));
    assert_eq!(
        (changed, missing),
        (vec!["instanceUrl".into()], vec!["token".into()])
    );

    // Cleared together with a re-sent secret, the destination is now unset...
    fx.forgejo(&[("instanceUrl", None), ("token", Some("s3cret"))])
        .expect("cleared with the secret re-sent");
    assert!(
        !fx.stored("forgejo", Some("main"))
            .contains_key("instanceUrl")
    );

    // ...and setting a new one without the secret is still a change from "unset".
    let (changed, missing) =
        refusal(fx.forgejo(&[("instanceUrl", Some("https://attacker.example"))]));
    assert_eq!(
        (changed, missing),
        (vec!["instanceUrl".into()], vec!["token".into()])
    );
}

#[test]
fn every_stored_secret_bound_to_a_changed_destination_must_be_re_sent() {
    let fx = saved_erpnext();
    let (changed, missing) =
        refusal(fx.erpnext(&[("instanceUrl", Some("https://attacker.example"))]));
    assert_eq!(changed, ["instanceUrl"]);
    assert_eq!(missing, ["apiKey", "apiSecret"]);

    let (_, missing) = refusal(fx.erpnext(&[
        ("instanceUrl", Some("https://attacker.example")),
        ("apiKey", Some("key2")),
    ]));
    assert_eq!(
        missing,
        ["apiSecret"],
        "one re-sent secret does not cover the other"
    );

    fx.erpnext(&[
        ("instanceUrl", Some("https://erp2.example.org")),
        ("apiKey", Some("key2")),
        ("apiSecret", None),
    ])
    .expect("one re-sent, the other cleared");
}

#[test]
fn no_stored_secret_or_an_empty_one_lets_the_destination_change() {
    let fx = Fixture::new();
    fx.forgejo(&[("instanceUrl", Some("https://git.example.org"))])
        .expect("create without a token");
    fx.forgejo(&[("instanceUrl", Some("https://git2.example.org"))])
        .expect("no stored secret: nothing can follow");

    fx.forgejo(&[("token", Some(""))]).expect("an empty token");
    fx.forgejo(&[("instanceUrl", Some("https://git3.example.org"))])
        .expect("an empty stored secret: nothing can follow");
    assert_eq!(
        fx.stored("forgejo", Some("main"))["instanceUrl"],
        "https://git3.example.org"
    );
}

#[test]
fn the_same_destination_with_different_whitespace_is_not_a_change() {
    let fx = saved_forgejo();
    fx.forgejo(&[("instanceUrl", Some("  https://git.example.org\n"))])
        .expect("surrounding whitespace is not a new destination");
    fx.forgejo(&[("instanceUrl", Some("https://git.example.org"))])
        .expect("and back, from a padded stored value");
    // Unchanged destination, so no secret was needed; the token is still there.
    assert_eq!(fx.stored("forgejo", Some("main"))["token"], "s3cret");
}

#[test]
fn creating_a_connector_needs_no_check() {
    let fx = Fixture::new();
    fx.forgejo(&[("instanceUrl", Some("https://git.example.org"))])
        .expect("nothing is stored, so nothing can follow");
}

#[test]
fn no_bindings_supplied_means_no_check() {
    let fx = saved_forgejo();
    fx.graph()
        .set_declared_connector(
            "acme",
            "forgejo",
            Some("main"),
            &patch(&[("instanceUrl", Some("https://git2.example.org"))]),
            &[],
            &[],
        )
        .expect("with no bindings there is nothing to enforce, as with variants");
}
